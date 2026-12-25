//! Uniswap v3 and v4 pools as the node holds them: where a pool's words lie, what they say -- its price, tick,
//! liquidity in range, fee counters and fees -- its initialized ticks found through its bitmap, and its depth.
//!
//! * **v3**: each pool its own contract. Slot 0 holds the price, the tick, the oracle's place and `feeProtocol`; 1 and
//!   2 the fee counters (fees earned per unit of liquidity, token0's and token1's, Q128.128); 3 the protocol's fees; 4
//!   the liquidity in range; 5 the ticks; 6 the bitmap of the ticks in use. Its tokens, fee and tick spacing are
//!   immutables in its code: the tokens' addresses are looked for there, so a pool's tokens are what its proved code
//!   says, not what its name says.
//! * **PancakeSwap's v3**: Uniswap's, with other words for the protocol's share of the fees: it stands in slot 1, and all that
//!   comes after it one slot later (the fee counters in 2 and 3, .. the bitmap in 7).
//! * **v4**: every pool inside the PoolManager, `pools[id]` (slot 6): its first word (price, tick, the protocol's fee,
//!   the pool's fee), the two fee counters, the liquidity, the ticks, the bitmap, the positions. A pool's id is the
//!   hash of its key: where the key is known (no hooks contract) the tokens are proved by hashing it again.
//!
//! The watch list names pools `v3-A-B-FEE`, `pancake3-A-B-FEE`, `v4-A-B-FEE-SPACING` (found on the grid of keys without hooks) and
//! `v4-A-B-FEE-kXXXXXXXX` (from their ids: a hooks contract, or a fee off the grid); A is token0, B token1.

use crate::hex::hex;
use crate::pools::{after, map_slot, v4_id, v4_state};
use shard_base::keccak::keccak256;
use shard_base::rec::shard as rec;
use shard_state::bal::word;
use shard_state::Contract;
use std::collections::HashMap;
use std::sync::OnceLock;

/// The highest tick there is (and its negative the lowest): 1.0001^887272 is about 2^128.
pub const MAX_TICK: i32 = 887_272;

#[derive(Clone)]
pub struct Token {
    pub symbol: String,
    pub address: [u8; 20],
    pub decimals: u8,
    /// What it is worth one of: USD, EUR, ETH, BTC, ...
    pub peg: String,
}

#[derive(Clone, Default)]
pub struct Tokens {
    pub list: Vec<Token>,
    by_symbol: HashMap<String, Vec<usize>>,
    by_address: HashMap<[u8; 20], usize>,
}

impl Tokens {
    /// A file of `symbol address decimals peg` lines (`#` begins a remark).
    pub fn read(path: &str) -> Result<Tokens, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        Tokens::read_text(&text).map_err(|e| format!("{path}:{e}"))
    }

    pub fn read_text(text: &str) -> Result<Tokens, String> {
        let path = "";
        let mut t = Tokens::default();
        for (n, l) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty() && !l.trim_start().starts_with('#')) {
            let f: Vec<&str> = l.split_whitespace().collect();
            let bad = || format!("{path}{}: not `symbol address decimals peg`", n + 1);
            if f.len() < 4 {
                return Err(bad());
            }
            let address: [u8; 20] = crate::hex::unhex(f[1]).ok_or_else(bad)?;
            let decimals: u8 = f[2].parse().ok().filter(|d| *d <= 36).ok_or_else(bad)?;
            if t.by_address.contains_key(&address) {
                continue;
            }
            t.by_symbol.entry(f[0].to_string()).or_default().push(t.list.len());
            t.by_address.insert(address, t.list.len());
            t.list.push(Token { symbol: f[0].to_string(), address, decimals, peg: f[3].to_string() });
        }
        Ok(t)
    }

    pub fn of(&self, address: &[u8; 20]) -> Option<&Token> {
        self.by_address.get(address).map(|i| &self.list[*i])
    }

    fn named(&self, symbol: &str) -> Vec<[u8; 20]> {
        self.by_symbol.get(symbol).map_or(Vec::new(), |v| v.iter().map(|i| self.list[*i].address).collect())
    }
}

/// A watched pool: where its words lie and what it trades.
#[derive(Clone)]
pub struct Def {
    pub name: String,
    pub v4: bool,
    /// PancakeSwap's v3 (`v4` false).
    pub pancake: bool,
    /// The contract that holds its words: the pool (v3), the PoolManager (v4).
    pub holder: [u8; 20],
    /// v4: the pool's id; v3: zero.
    pub id: [u8; 32],
    /// v3: the pool's fee; v4: its key's (0x800000: its hooks set it). Hundredths of a basis point.
    pub fee: u32,
    /// Its tokens, as its code or its id proves them -- or, for a v4 pool with hooks (whose key is not known), as its
    /// name says them where each symbol is one token's alone (`proved` false). None: neither.
    pub token0: Option<[u8; 20]>,
    pub token1: Option<[u8; 20]>,
    pub proved: bool,
    /// The first word, the two fee counters, the liquidity: their slots, and their keys as the chain keys them.
    pub words: [[u8; 32]; 4],
    pub keys: [[u8; 32]; 4],
    ticks: [u8; 32],
    bitmap: [u8; 32],
    /// The tick spacing: from the name (v4 on the grid), the fee (v3), else found from the bitmap when first needed
    /// (kept once found: an empty pool is looked at again).
    spacing: OnceLock<i32>,
}

/// The widest tick spacing a v4 pool may have.
pub const MAX_SPACING: i32 = 32_767;

/// The flags of [`Def::words`] in order, as a POOL record says them.
pub const WORD_FLAGS: [u32; 4] = [rec::POOL_PRICE, rec::POOL_FEES0, rec::POOL_FEES1, rec::POOL_LIQUIDITY];

/// A pool's own words as they stand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub sqrt_price: [u8; 20],
    pub tick: i32,
    pub liquidity: u128,
    pub fee_growth0: [u8; 32],
    pub fee_growth1: [u8; 32],
    pub lp_fee: u32,
    /// As the pool has it: v3's byte (a fraction 1/n of the fee for each token, token0's in the low four bits); v4's 24 bits
    /// (hundredths of a basis point of the amount, twelve bits each); PancakeSwap's 32 (ten thousandths of the fee, sixteen each).
    pub protocol_fee: u32,
}

pub(crate) fn int_word(n: i64) -> [u8; 32] {
    let mut w = if n < 0 { [0xff; 32] } else { [0; 32] };
    w[24..].copy_from_slice(&n.to_be_bytes());
    w
}

fn u24(b: &[u8]) -> u32 {
    u32::from_be_bytes([0, b[0], b[1], b[2]])
}

/// Three bytes as a signed number.
pub(crate) fn i24(b: &[u8]) -> i32 {
    (i32::from_be_bytes([b[0], b[1], b[2], 0])) >> 8
}

/// The tick spacing a v3 pool of that fee has (the factory's table as deployed; PancakeSwap's has 2500 for 3000).
fn v3_spacing(fee: u32, pancake: bool) -> Option<i32> {
    match fee {
        100 => Some(1),
        500 => Some(10),
        2500 if pancake => Some(50),
        3000 if !pancake => Some(60),
        10_000 => Some(200),
        _ => None,
    }
}

/// Whether `code` holds `w` (an immutable is a word its code pushes).
fn holds(code: &[u8], w: &[u8; 32]) -> bool {
    code.windows(32).any(|x| x == w)
}

impl Def {
    /// A watch list's line (`0xADDRESS=v3-A-B-FEE` or `pancake3-..`, `v4:ID=v4-A-B-FEE-SPACING`, `v4:ID=v4-A-B-FEE-kXXXX`), with its
    /// tokens proved where they can be: by the pool's code (v3, `code`), by the pool's id (v4 on the grid). None: not
    /// a pool's line.
    pub fn of_line(line: &str, manager: &[u8; 20], tokens: &Tokens, code: &dyn Fn(&[u8; 20]) -> Option<Vec<u8>>) -> Option<Def> {
        let (what, name) = line.trim().split_once('=')?;
        let parts: Vec<&str> = name.split('-').collect();
        if parts.len() < 4 {
            return None;
        }
        let fee: u32 = parts[3].parse().ok()?;
        let (a, b) = (tokens.named(parts[1]), tokens.named(parts[2]));
        let pairs = || a.iter().flat_map(|x| b.iter().map(move |y| (*x, *y))).filter(|(x, y)| x < y);
        if let Some(id) = what.strip_prefix("v4:") {
            if parts[0] != "v4" {
                return None;
            }
            let id: [u8; 32] = crate::hex::unhex(id)?;
            let base = v4_state(&id, 6);
            let words = [base, after(&base, 1), after(&base, 2), after(&base, 3)];
            let spacing: Option<i32> = parts.get(4).and_then(|s| s.parse().ok()).filter(|s| (1..=MAX_SPACING).contains(s));
            let (token0, token1, proved) = match spacing {
                // on the grid: no hooks; the key hashed again is the id
                Some(s) => pairs().find(|(x, y)| v4_id(x, y, fee, s as u32, &[0u8; 20]) == id).map_or((None, None, false), |(x, y)| (Some(x), Some(y), true)),
                // with hooks: the name, where it names one token each
                None if a.len() == 1 && b.len() == 1 && a[0] < b[0] => (Some(a[0]), Some(b[0]), false),
                None => (None, None, false),
            };
            let cell = OnceLock::new();
            if let (Some(s), true) = (spacing, proved) {
                let _ = cell.set(s);
            }
            return Some(Def { name: name.to_string(), v4: true, pancake: false, holder: *manager, id, fee, token0, token1, proved, keys: words.map(|w| keccak256(&w)), words, ticks: after(&base, 4), bitmap: after(&base, 5), spacing: cell });
        }
        let pancake = parts[0] == "pancake3";
        if parts[0] != "v3" && !pancake {
            return None;
        }
        let holder: [u8; 20] = crate::hex::unhex(what)?;
        let at = |n| v3_word(n, pancake);
        let words = [word(&[0]), at(1), at(2), at(4)];
        let code = code(&holder).unwrap_or_default();
        // (v3 trades no native coin: the address of all zeros would be found in any code)
        let found: Vec<([u8; 20], [u8; 20])> = pairs().filter(|(x, y)| *x != [0u8; 20] && holds(&code, &word(x)) && holds(&code, &word(y))).collect();
        let (token0, token1) = if found.len() == 1 { (Some(found[0].0), Some(found[0].1)) } else { (None, None) };
        let cell = OnceLock::new();
        if let Some(s) = v3_spacing(fee, pancake) {
            let _ = cell.set(s);
        }
        Some(Def { name: name.to_string(), v4: false, pancake, holder, id: [0; 32], fee, token0, token1, proved: token1.is_some(), keys: words.map(|w| keccak256(&w)), words, ticks: at(5), bitmap: at(6), spacing: cell })
    }

    /// The pool's key as a reader names it: the v3 pool's address, the v4 pool's id.
    pub fn key(&self) -> String {
        if self.v4 {
            format!("0x{}", hex(&self.id))
        } else {
            format!("0x{}", hex(&self.holder))
        }
    }

    /// The slots that [`Def::state`] reads: its words, and where PancakeSwap's have the protocol's share.
    pub fn stated(&self) -> Vec<[u8; 32]> {
        self.words.into_iter().chain(self.pancake.then(|| word(&[1]))).collect()
    }

    pub fn state(&self, c: &Contract) -> State {
        let w = c.slot(&self.words[0]);
        let (lp_fee, protocol_fee) = match self.v4 {
            true => (u24(&w[3..6]), u24(&w[6..9])),
            false if self.pancake => (self.fee, u32::from_be_bytes(c.slot(&word(&[1]))[28..].try_into().unwrap())),
            false => (self.fee, w[2] as u32),
        };
        let l = c.slot(&self.words[3]);
        State {
            sqrt_price: w[12..].try_into().unwrap(),
            tick: i24(&w[9..12]),
            liquidity: u128::from_be_bytes(l[16..].try_into().unwrap()),
            fee_growth0: c.slot(&self.words[1]),
            fee_growth1: c.slot(&self.words[2]),
            lp_fee,
            protocol_fee,
        }
    }

    /// A tick's liquidity: gross (what positions put there) and net (what crossing it upward adds in range).
    pub fn tick(&self, c: &Contract, t: i32) -> (u128, i128) {
        let w = c.slot(&map_slot(&int_word(t as i64), &self.ticks));
        (u128::from_be_bytes(w[16..].try_into().unwrap()), i128::from_be_bytes(w[..16].try_into().unwrap()))
    }

    fn bitmap(&self, c: &Contract, position: i32) -> [u8; 32] {
        c.slot(&map_slot(&int_word(position as i64), &self.bitmap))
    }

    /// The tick spacing: known, or found from the bitmap -- the spacing that makes every tick it marks one that holds
    /// liquidity. None: no tick in use (an empty pool: looked at again when next asked), or no spacing fits.
    pub fn spacing(&self, c: &Contract) -> Option<i32> {
        if let Some(s) = self.spacing.get() {
            return Some(*s);
        }
        let mut marked = Vec::new();
        for position in -(MAX_TICK >> 8) - 1..=(MAX_TICK >> 8) + 1 {
            let w = self.bitmap(c, position);
            marked.extend(set_bits(&w).into_iter().map(|bit| position * 256 + bit as i32));
        }
        if marked.is_empty() {
            return None;
        }
        // (a wrong spacing fails at its first marks: the search is cheap however far it goes; the one taken is held
        // to every mark)
        let fits = |s: i32| marked.iter().all(|m| m.checked_mul(s).is_some_and(|t| t.abs() <= MAX_TICK && self.tick(c, t).0 != 0));
        let found = [1, 10, 60, 200, 2, 5, 20, 50, 100].into_iter().chain(1..=MAX_SPACING).find(|s| fits(*s));
        if let Some(s) = found {
            let _ = self.spacing.set(s);
        }
        found
    }

    /// The ticks in use between `lo` and `hi` (ticks, both included), in order, each with its net liquidity.
    pub fn ticks_between(&self, c: &Contract, lo: i32, hi: i32) -> Vec<(i32, i128)> {
        let Some(s) = self.spacing(c).filter(|s| *s >= 1) else { return Vec::new() };
        let (lo, hi) = (lo.max(-MAX_TICK), hi.min(MAX_TICK));
        let (clo, chi) = (lo.div_euclid(s), hi.div_euclid(s));
        let mut out = Vec::new();
        for position in (clo >> 8)..=(chi >> 8) {
            let w = self.bitmap(c, position);
            for bit in set_bits(&w) {
                let compressed = position * 256 + bit as i32;
                if compressed < clo || compressed > chi {
                    continue;
                }
                let t = compressed * s;
                if (lo..=hi).contains(&t) {
                    out.push((t, self.tick(c, t).1));
                }
            }
        }
        out
    }
}

/// The word of a v3 pool's that Uniswap's has in slot `n`, after the first: PancakeSwap's stand one later.
fn v3_word(n: u16, pancake: bool) -> [u8; 32] {
    word(&(n + pancake as u16).to_be_bytes())
}

/// What the protocol has earned in a v3 pool; and where its oracle's observations are (a fixed array: observation i at slot 8 + i).
const V3_EARNED: u16 = 3;
const V3_POSITIONS: u16 = 7;
const V3_OBSERVATIONS: u16 = 8;
/// Of them the newest, and those the next swaps will write: held, so many in all.
const V3_AHEAD: u64 = 5;

impl Def {
    /// The slots a holder of slots keeps of the pool: its own words, and `width` ticks either side of the price -- the
    /// bitmap's words there and every word of the ticks they mark (v3: with the protocol's fees and the oracle's place,
    /// which a swap writes). `get` says what is held. The price moves, ticks come and go: asked again after every block.
    pub fn window(&self, get: &dyn Fn(&[u8; 32]) -> Option<[u8; 32]>, width: i32) -> Vec<[u8; 32]> {
        let mut need = self.stated();
        if !self.v4 {
            need.push(v3_word(V3_EARNED, self.pancake));
        }
        if let (Some(w), Some(s)) = (get(&self.words[0]), self.spacing.get().copied().filter(|_| get(&self.words[0]).is_some_and(|w| w != [0; 32]))) {
            if !self.v4 {
                // (index, how many there are: 16 bits each above the tick)
                let (index, many) = (u16::from_be_bytes([w[7], w[8]]) as u64, u16::from_be_bytes([w[5], w[6]]).max(1) as u64);
                // (a pool writes one a second at the most, where blocks come faster than that)
                need.extend((index..index + V3_AHEAD).map(|i| self.observation((i % many) as u16)));
            }
            let tick = i24(&w[9..12]);
            let (lo, hi) = ((tick - width).max(-MAX_TICK).div_euclid(s), (tick + width).min(MAX_TICK).div_euclid(s));
            for position in (lo >> 8)..=(hi >> 8) {
                let at = map_slot(&int_word(position as i64), &self.bitmap);
                need.push(at);
                for bit in get(&at).map(|m| set_bits(&m)).unwrap_or_default() {
                    let c = position * 256 + bit as i32;
                    if (lo..=hi).contains(&c) {
                        need.extend(self.tick_words(c * s));
                    }
                }
            }
        }
        need
    }

    /// The words of a tick. (v3 has one more: what its oracle saw there.)
    pub fn tick_words(&self, t: i32) -> impl Iterator<Item = [u8; 32]> {
        let at = map_slot(&int_word(t as i64), &self.ticks);
        (0..if self.v4 { 3 } else { 4 }).map(move |i| after(&at, i))
    }

    /// The bitmap's word where a tick is marked if it is in use, and which of its bits that is. None: the spacing is not known.
    pub fn mark_of(&self, t: i32) -> Option<([u8; 32], u8)> {
        let c = t.div_euclid(self.known_spacing()?);
        Some((map_slot(&int_word((c >> 8) as i64), &self.bitmap), (c & 255) as u8))
    }

    /// The words of what `owner` has between two ticks of a v3 pool.
    pub fn position_words(&self, owner: &[u8; 20], lower: i32, upper: i32) -> impl Iterator<Item = [u8; 32]> {
        let key = keccak256(&[&owner[..], &lower.to_be_bytes()[1..], &upper.to_be_bytes()[1..]].concat());
        let at = map_slot(&key, &v3_word(V3_POSITIONS, self.pancake));
        (0..4).map(move |i| after(&at, i))
    }

    /// Where a v3 pool keeps what its protocol has earned; and PancakeSwap's the protocol's share.
    pub fn earned_word(&self) -> [u8; 32] {
        v3_word(V3_EARNED, self.pancake)
    }

    /// The slots that a v3 pool's oracle writes the next `most` times, by the pool's first word as it stands.
    pub fn observations(&self, first: &[u8; 32], most: u64) -> impl Iterator<Item = [u8; 32]> + '_ {
        let n = |i: usize| u16::from_be_bytes([first[i], first[i + 1]]) as u64;
        // (as many as there are to be, from when the last of those there are was written)
        let (index, many) = (n(7), n(5).max(n(3)).max(1));
        (1..=most.min(many)).map(move |i| self.observation(((index + i) % many) as u16))
    }

    /// Every slot of a v3 pool that its layout names, as far as `get` knows the pool: its words, all of the bitmap, the ticks that it marks
    /// ([`Def::window`] of every tick), and all of the oracle's observations. What is left are the positions: whose each is, is in its slot's number.
    pub fn layout(&self, get: &dyn Fn(&[u8; 32]) -> Option<[u8; 32]>) -> Vec<[u8; 32]> {
        let mut all = self.window(get, 2 * MAX_TICK);
        if let (false, Some(w)) = (self.v4, get(&self.words[0])) {
            // (one that is still to be written is no longer zero: whoever paid for it wrote a one)
            let many = u16::from_be_bytes([w[3], w[4]]).max(u16::from_be_bytes([w[5], w[6]]));
            all.extend((0..many).map(|i| self.observation(i)));
        }
        all
    }

    /// The slot of a v3 pool's `i`th observation. (There are no more than 65,535.)
    fn observation(&self, i: u16) -> [u8; 32] {
        word(&(i as u64 + (V3_OBSERVATIONS + self.pancake as u16) as u64).to_be_bytes())
    }

    /// The words that a swap in the pool writes, by their keys: its own, what the protocol has earned if it has a share, and where
    /// its oracle writes next.
    pub fn swapped(&self, c: &Contract) -> Vec<[u8; 32]> {
        let mut all = self.keys.to_vec();
        if !self.v4 && self.state(c).protocol_fee != 0 {
            all.push(keccak256(&v3_word(V3_EARNED, self.pancake)));
        }
        all.extend(self.next_observation(c));
        all
    }

    /// Where a v3 pool's oracle writes next: the slot of the observation after the newest, as the chain keys it.
    pub fn next_observation(&self, c: &Contract) -> Option<[u8; 32]> {
        let w = c.slot(&self.words[0]);
        // the newest one's place, how many there are, and how many there are to be once they are all written: 16 bits each
        let n = |i: usize| u16::from_be_bytes([w[i], w[i + 1]]) as u64;
        let (index, many, soon) = (n(7), n(5), n(3));
        if self.v4 || many == 0 {
            return None;
        }
        let many = if soon > many && index == many - 1 { soon } else { many };
        Some(keccak256(&self.observation(((index + 1) % many) as u16)))
    }

    /// Its tick spacing said by whoever knows it (a v3 pool of a fee outside the first deployment's table).
    pub fn set_spacing(&self, s: i32) {
        let _ = self.spacing.set(s);
    }

    /// The same by its name, where that says it after the fee (`v3-A-B-FEE-SPACING`) and nothing better does: whoever wrote the list is taken at his word.
    pub fn by_name(&self) {
        let said = self.name.split('-').nth(4).and_then(|s| s.parse().ok());
        if let Some(s) = said.filter(|s| (1..=MAX_SPACING).contains(s)) {
            self.set_spacing(s);
        }
    }

    /// The spacing if it is known: it is not looked for (that takes the whole of the pool's ticks).
    pub fn known_spacing(&self) -> Option<i32> {
        self.spacing.get().copied()
    }
}

/// The bits set in a word (as a number: bit 0 the lowest), lowest first.
fn set_bits(w: &[u8; 32]) -> Vec<u32> {
    let mut out = Vec::new();
    for (i, byte) in w.iter().enumerate().rev() {
        for b in 0..8 {
            if byte >> b & 1 == 1 {
                out.push((31 - i as u32) * 8 + b);
            }
        }
    }
    out
}

/// The watched pools, and how a block's changed words lead to them.
#[derive(Default)]
pub struct Pools {
    pub defs: Vec<Def>,
    /// v3: a pool contract's address -> the pool.
    pub v3: HashMap<[u8; 20], usize>,
    /// v4: a word's key in the PoolManager -> the pool, and which word.
    pub v4: HashMap<[u8; 32], (usize, u32)>,
    pub manager: [u8; 20],
}

impl Pools {
    /// The pools of a watch list's text (lines that are no pool's are passed over), their tokens proved against the
    /// held code (`code`).
    pub fn of_list(text: &str, manager: [u8; 20], tokens: &Tokens, code: &dyn Fn(&[u8; 20]) -> Option<Vec<u8>>) -> Pools {
        let mut p = Pools { manager, ..Default::default() };
        let mut seen = std::collections::HashSet::new();
        for l in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let Some(d) = Def::of_line(l, &manager, tokens, code) else { continue };
            if !seen.insert((d.holder, d.id)) {
                continue;
            }
            let i = p.defs.len();
            if d.v4 {
                for (k, f) in d.keys.iter().zip(WORD_FLAGS) {
                    p.v4.insert(*k, (i, f));
                }
            } else {
                p.v3.insert(d.holder, i);
            }
            p.defs.push(d);
        }
        p
    }

    /// The pools a contract's changed slots (their keys as the chain keys them) change, each with the words' flags.
    pub fn touched(&self, address: &[u8; 20], keys: &mut dyn Iterator<Item = [u8; 32]>, out: &mut HashMap<usize, u32>) {
        if *address == self.manager {
            for k in keys {
                if let Some((i, f)) = self.v4.get(&k) {
                    *out.entry(*i).or_default() |= f;
                }
            }
        } else if let Some(i) = self.v3.get(address) {
            let d = &self.defs[*i];
            // (the protocol's share, set anew: v3 has it in the first word)
            let share = d.pancake.then(|| keccak256(&word(&[1])));
            for k in keys {
                let which = d.keys.iter().position(|x| *x == k).map(|n| WORD_FLAGS[n]);
                if let Some(f) = which.or((share == Some(k)).then_some(rec::POOL_PRICE)) {
                    *out.entry(*i).or_default() |= f;
                }
            }
        }
    }

    /// How many pools of each kind, and how their tokens are known.
    pub fn said(&self) -> String {
        let n = |f: &dyn Fn(&Def) -> bool| self.defs.iter().filter(|d| f(d)).count();
        format!(
            "{} pools ({} v3, {} v4): tokens proved for {} (by the pool's code or id), named for {} (v4 with hooks: by their symbols), not known for {}",
            self.defs.len(),
            n(&|d| !d.v4),
            n(&|d| d.v4),
            n(&|d| d.proved),
            n(&|d| d.token1.is_some() && !d.proved),
            n(&|d| d.token1.is_none())
        )
    }

    /// A pool by its key (a v3 pool's address, a v4 pool's id), or by its name where one pool alone has it.
    pub fn find(&self, key: &str) -> Option<&Def> {
        let k = format!("0x{}", key.trim().to_ascii_lowercase().trim_start_matches("0x"));
        if let Some(d) = self.defs.iter().find(|d| d.key() == k) {
            return Some(d);
        }
        let mut named = self.defs.iter().filter(|d| d.name == key.trim());
        match (named.next(), named.next()) {
            (Some(d), None) => Some(d),
            _ => None,
        }
    }
}

/// A word of 256 bits less another, wrapping (fee counters wrap by design).
pub fn sub(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut borrow = 0i16;
    for i in (0..32).rev() {
        let mut d = a[i] as i16 - b[i] as i16 - borrow;
        borrow = if d < 0 { 1 } else { 0 };
        if d < 0 {
            d += 256;
        }
        out[i] = d as u8;
    }
    out
}

/// A Q128.128 number as a float.
pub fn x128(w: &[u8; 32]) -> f64 {
    w.iter().fold(0f64, |v, b| v * 256.0 + *b as f64) / 2f64.powi(128)
}

/// The square root of a pool's price (raw units of token1 a raw unit of token0) from its Q64.96 word.
pub fn root_price(sqrt_price: &[u8; 20]) -> f64 {
    sqrt_price.iter().fold(0f64, |v, b| v * 256.0 + *b as f64) / 2f64.powi(96)
}

/// `w * l >> 128`, exactly (a fee counter's growth times a liquidity: the fees it stands for, in a token's units).
pub fn times(w: &[u8; 32], l: u128) -> [u8; 32] {
    // little-endian limbs of 64 bits
    let a: [u64; 4] = std::array::from_fn(|i| u64::from_be_bytes(w[24 - 8 * i..32 - 8 * i].try_into().unwrap()));
    let b = [l as u64, (l >> 64) as u64];
    let mut p = [0u64; 6];
    for (i, x) in a.iter().enumerate() {
        let mut carry = 0u128;
        for (j, y) in b.iter().enumerate() {
            let t = p[i + j] as u128 + (*x as u128) * (*y as u128) + carry;
            p[i + j] = t as u64;
            carry = t >> 64;
        }
        let mut k = i + 2;
        while carry > 0 && k < 6 {
            let t = p[k] as u128 + carry;
            p[k] = t as u64;
            carry = t >> 64;
            k += 1;
        }
    }
    let mut out = [0u8; 32];
    for i in 0..4 {
        out[24 - 8 * i..32 - 8 * i].copy_from_slice(&p[i + 2].to_be_bytes());
    }
    out
}

/// A word as a number, where it fits 128 bits.
pub fn small(w: &[u8; 32]) -> Option<u128> {
    w[..16].iter().all(|b| *b == 0).then(|| u128::from_be_bytes(w[16..].try_into().unwrap()))
}

/// The square root of the price at a tick: 1.0001^(t/2).
pub fn root_at(t: i32) -> f64 {
    (t as f64 * 1.0001f64.ln() / 2.0).exp()
}

/// A tick's root, taken as the price's own where they differ by no more than a float's error of them (a price
/// exactly at a tick is at it, not a hair to either side).
fn snap(tick_root: f64, root: f64) -> f64 {
    if (tick_root - root).abs() <= root * 1e-12 {
        root
    } else {
        tick_root
    }
}

/// What moving a pool's price by `bp` basis points takes: up, the token1 paid in; down, the token0 paid in (raw
/// units), the price walked across the ticks in use (`ticks`: in order, with their net liquidity) as a swap would.
pub fn depth(root: f64, tick: i32, liquidity: u128, ticks: &[(i32, i128)], bp: f64, up: bool) -> f64 {
    // the liquidity in whole units (a float would lose a small remainder beside a large change); each segment only
    // goes the way asked (a tick's root as a float may lie a hair past the pool's own price)
    let mut l = liquidity.min(i128::MAX as u128) as i128;
    let (mut at, mut paid) = (root, 0f64);
    if up {
        let target = root * (1.0 + bp / 1e4).sqrt();
        for (t, net) in ticks.iter().filter(|(t, _)| *t > tick) {
            let next = snap(root_at(*t), at).max(at);
            if next >= target {
                break;
            }
            paid += l as f64 * (next - at);
            at = next;
            l = l.saturating_add(*net).max(0);
        }
        paid + l as f64 * (target - at).max(0.0)
    } else {
        let target = root * (1.0 - bp / 1e4).max(0.0).sqrt();
        for (t, net) in ticks.iter().rev().filter(|(t, _)| *t <= tick) {
            let next = snap(root_at(*t), at).min(at);
            if next <= target {
                break;
            }
            if next > 0.0 && at > 0.0 {
                paid += l as f64 * (1.0 / next - 1.0 / at);
            }
            at = next;
            l = l.saturating_sub(*net).max(0);
        }
        paid + if target > 0.0 && at > 0.0 { l as f64 * (1.0 / target - 1.0 / at).max(0.0) } else if l == 0 { 0.0 } else { f64::INFINITY }
    }
}

/// `evm-shard pool-state --snapshot FILE --contracts FILE [--tokens FILE] [--pool KEY] [--width TICKS]`: the pools of
/// a snapshot as the node's door would say them, every one (or `--pool`: one, with its ticks and depth) -- what the
/// decoding is checked by against what the chain is known to say.
pub fn snapshot(a: &crate::args::Args) {
    let path = a.get("--snapshot").unwrap_or_else(|| crate::die("--snapshot FILE"));
    let list = a.get("--contracts").unwrap_or_else(|| crate::die("--contracts FILE: the watch list"));
    let l = crate::store::load(path, a.num("--network", 1)).unwrap_or_else(|e| crate::die(&format!("{path}: {e}")));
    let tokens = a.get("--tokens").map(|f| Tokens::read(f).unwrap_or_else(|e| crate::die(&e))).unwrap_or_default();
    let text = std::fs::read_to_string(list).unwrap_or_else(|e| crate::die(&format!("{list}: {e}")));
    let held: HashMap<[u8; 20], Contract> = l.contracts.into_iter().map(|c| (c.address, c)).collect();
    let manager: [u8; 20] = crate::hex::unhex(crate::pools::V4_POOL_MANAGER).unwrap();
    let t0 = std::time::Instant::now();
    let pools = Pools::of_list(&text, manager, &tokens, &|x| held.get(x).map(|c| c.code.clone()));
    println!("block {}: {} [{:.0} ms]", l.number, pools.said(), t0.elapsed().as_secs_f64() * 1e3);
    let sym = |t: Option<[u8; 20]>| t.and_then(|x| tokens.of(&x)).map_or("?".to_string(), |x| x.symbol.clone());
    let dec = |t: Option<[u8; 20]>| t.and_then(|x| tokens.of(&x)).map(|x| x.decimals as i32);
    let one = a.get("--pool");
    let t1 = std::time::Instant::now();
    for d in pools.defs.iter().filter(|d| one.is_none_or(|k| pools.find(k).is_some_and(|f| std::ptr::eq(f, *d)))) {
        let Some(c) = held.get(&d.holder) else { continue };
        let s = d.state(c);
        let root = root_price(&s.sqrt_price);
        let price = match (dec(d.token0), dec(d.token1)) {
            (Some(d0), Some(d1)) => format!("{:.6e}", root * root * 10f64.powi(d0 - d1)),
            _ => "?".to_string(),
        };
        println!(
            "{:<34} {}/{} price {price} tick {} liquidity {} fee {} protocol {:#x} spacing {:?} growth {:.3e} {:.3e}",
            d.name,
            sym(d.token0),
            sym(d.token1),
            s.tick,
            s.liquidity,
            s.lp_fee,
            s.protocol_fee,
            d.spacing(c),
            x128(&s.fee_growth0),
            x128(&s.fee_growth1)
        );
        if one.is_some() {
            let width = a.num("--width", 2000).min(2 * MAX_TICK as u64) as i32;
            let reach = width.max(110 + d.spacing(c).unwrap_or(1).min(MAX_SPACING));
            let ticks = d.ticks_between(c, s.tick.saturating_sub(reach), s.tick.saturating_add(reach));
            let shown: Vec<&(i32, i128)> = ticks.iter().filter(|(t, _)| t.abs_diff(s.tick) <= width as u32).collect();
            let gross: Vec<String> = shown.iter().take(40).map(|(t, net)| format!("{t}:{net}")).collect();
            println!("  {} ticks in use within {width} ticks: {}{}", shown.len(), gross.join(" "), if shown.len() > 40 { " .." } else { "" });
            for bp in [1.0, 5.0, 25.0, 100.0] {
                let (up, down) = (depth(root, s.tick, s.liquidity, &ticks, bp, true), depth(root, s.tick, s.liquidity, &ticks, bp, false));
                let whole = |raw: f64, d: Option<i32>| d.map_or(format!("{raw:.3e} raw"), |d| format!("{:.2}", raw / 10f64.powi(d)));
                println!("  {bp:>5} bp: up {} {}, down {} {}", whole(up, dec(d.token1)), sym(d.token1), whole(down, dec(d.token0)), sym(d.token0));
            }
        }
    }
    println!("decoded in {:.0} ms (tick spacings found from the bitmaps where not known)", t1.elapsed().as_secs_f64() * 1e3);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens() -> Tokens {
        let mut t = Tokens::default();
        for (s, a, d) in [("USDC", [0xa0u8; 20], 6u8), ("WETH", [0xc0; 20], 18), ("GUSD", [0x05; 20], 2), ("GUSD", [0xaf; 20], 6), ("ETH", [0; 20], 18)] {
            t.by_symbol.entry(s.to_string()).or_default().push(t.list.len());
            t.by_address.insert(a, t.list.len());
            t.list.push(Token { symbol: s.into(), address: a, decimals: d, peg: "USD".into() });
        }
        t
    }

    #[test]
    fn a_pools_words_are_read_as_its_contract_packs_them() {
        let pool = [0x88u8; 20];
        let mut c = Contract::new(pool);
        // slot 0: price 2^96 (1.0), tick -3 (three bytes), feeProtocol 0x44 (byte 2), unlocked (byte 1)
        let mut w = [0u8; 32];
        w[19] = 1; // 2^96: bit 96 from the low end is byte 31 - 12
        w[9..12].copy_from_slice(&[0xff, 0xff, 0xfd]);
        w[2] = 0x44;
        w[1] = 1;
        c.set_slot(&word(&[0]), &w);
        c.set_slot(&word(&[1]), &[0x01, 0, 0]);
        c.set_slot(&word(&[4]), &1_000_000u128.to_be_bytes());
        // its code pushes both tokens (as immutables)
        let mut code = vec![0x7f];
        code.extend_from_slice(&word(&[0xa0; 20]));
        code.push(0x7f);
        code.extend_from_slice(&word(&[0xc0; 20]));
        let code_of = |a: &[u8; 20]| (*a == pool).then(|| code.clone());
        let d = Def::of_line(&format!("0x{}=v3-USDC-WETH-500", hex(&pool)), &[0x44; 20], &tokens(), &code_of).unwrap();
        assert_eq!((d.v4, d.fee, d.token0, d.token1, d.spacing(&c)), (false, 500, Some([0xa0; 20]), Some([0xc0; 20]), Some(10)));
        let s = d.state(&c);
        assert_eq!((s.tick, s.liquidity, s.lp_fee, s.protocol_fee), (-3, 1_000_000, 500, 0x44));
        assert_eq!((root_price(&s.sqrt_price), x128(&s.fee_growth0) * 2f64.powi(128)), (1.0, 65536.0));
        // a pool whose code does not push the named tokens is not taken at its name's word
        let d = Def::of_line(&format!("0x{}=v3-USDC-WETH-500", hex(&[1u8; 20])), &[0x44; 20], &tokens(), &code_of).unwrap();
        assert_eq!((d.token0, d.token1), (None, None));
        // a name of two tokens of one symbol: the one the code pushes
        let mut code2 = vec![0x7f];
        code2.extend_from_slice(&word(&[0x05; 20]));
        code2.push(0x7f);
        code2.extend_from_slice(&word(&[0xa0; 20]));
        let d = Def::of_line(&format!("0x{}=v3-GUSD-USDC-100", hex(&[2u8; 20])), &[0x44; 20], &tokens(), &|_| Some(code2.clone())).unwrap();
        assert_eq!((d.token0, d.token1), (Some([0x05; 20]), Some([0xa0; 20])));
    }

    #[test]
    fn a_pancakeswap_pools_words_are_read_as_that_contract_says_them_itself() {
        // the USDT-WBNB pool of 0.05 % on BNB Smart Chain at block 141,234,907: slots 0 to 5, a word of the bitmap, a tick and the
        // newest observation, beside what slot0(), liquidity(), protocolFees(), tickBitmap(), ticks() and observations() answer there
        let h = |s: &str| crate::hex::unhex::<32>(&format!("{s:0>64}")).unwrap();
        let (pool, usdt, wbnb) = ([0x36; 20], [0x55; 20], [0xbb; 20]);
        let mut c = Contract::new(pool);
        let own = [
            "83408340721ff103e00000000000000000be62be951ec908c00c3f45c",
            "10d480d48",
            "237c6d4b65f5172a199f6e0ffa47dabed",
            "e9a32ffe29c55565e6e6e2a0410bf7",
            "6e007d5a62dc0aa000000000000000e8ccda3b31b8123ef",
            "eb98a02c73d00d402832",
        ];
        for (i, w) in own.iter().enumerate() {
            c.set_slot(&word(&[i as u8]), &h(w));
        }
        c.set_slot(&map_slot(&int_word(-24), &word(&[7])), &h("3ffbfcf1936f3f6a6fffe7ffffffffffffffffffff7f8f347f13b97fdaddfdff"));
        c.set_slot(&map_slot(&int_word(-61_380), &word(&[6])), &h("ec4c25e77344957f0cc0000000000000ec549912f9efaf1976c"));
        let mut t = Tokens::default();
        for (symbol, address) in [("USDT", usdt), ("WBNB", wbnb)] {
            t.by_symbol.insert(symbol.into(), vec![t.list.len()]);
            t.list.push(Token { symbol: symbol.into(), address, decimals: 18, peg: "USD".into() });
        }
        let code = [&[0x7f][..], &word(&usdt), &[0x7f], &word(&wbnb)].concat();
        let list = format!("0x{}=pancake3-USDT-WBNB-500\n0x{}=v3-USDT-WBNB-500", hex(&pool), hex(&[1; 20]));
        let p = Pools::of_list(&list, [4; 20], &t, &|_| Some(code.clone()));
        let d = &p.defs[0];
        assert_eq!((d.v4, d.pancake, d.token0, d.token1, d.proved, d.spacing(&c), p.defs[1].pancake), (false, true, Some(usdt), Some(wbnb), true, Some(10), false));
        let s = d.state(&c);
        assert_eq!((s.tick, s.liquidity, s.lp_fee, s.protocol_fee), (-61_378, 1_112_571_570_300_852_933_503_026, 500, 0x0d48_0d48));
        assert_eq!((&s.sqrt_price[..], s.fee_growth0, s.fee_growth1), (&h("be62be951ec908c00c3f45c")[12..], h("237c6d4b65f5172a199f6e0ffa47dabed"), h("e9a32ffe29c55565e6e6e2a0410bf7")));
        assert_eq!(d.tick(&c, -61_380), (0xec549912f9efaf1976c, 0xec4c25e77344957f0cc));
        assert_eq!(d.ticks_between(&c, -61_400, -61_350).iter().map(|t| t.0).collect::<Vec<_>>(), [-61_400, -61_390, -61_380, -61_370, -61_360]);
        // a swap writes its four words, what the protocol has earned (it takes 34 % here), and the 1,827th observation
        let key = |n: u16| keccak256(&word(&n.to_be_bytes()));
        assert_eq!(d.swapped(&c), [key(0), key(2), key(3), key(5), key(4), key(9 + 1826)]);
        let mut out = HashMap::new();
        p.touched(&pool, &mut [key(3), key(4)].into_iter(), &mut out);
        p.touched(&[1; 20], &mut [key(1), key(3)].into_iter(), &mut out);
        assert_eq!(out, HashMap::from([(0, rec::POOL_FEES1), (1, rec::POOL_FEES0)]));
        p.touched(&pool, &mut [key(1)].into_iter(), &mut out);
        assert_eq!(out[&0], rec::POOL_FEES1 | rec::POOL_PRICE, "the protocol's share");
        // what a holder of slots needs of it is the same, one later
        let need = d.window(&|k| Some(c.slot(k)), 20);
        assert!([0, 1, 2, 3, 4, 5, 9 + 1825, 9 + 1826].iter().all(|n: &u16| need.contains(&word(&n.to_be_bytes()))) && need.contains(&map_slot(&int_word(-24), &word(&[7]))));
        assert_eq!((v3_spacing(2500, true), v3_spacing(3000, true), v3_spacing(2500, false), v3_spacing(3000, false)), (Some(50), None, None, Some(60)));
    }

    #[test]
    fn a_v4_pools_tokens_are_proved_by_its_id_and_its_words_lie_inside_the_manager() {
        let manager = [0x44u8; 20];
        let id = v4_id(&[0; 20], &[0xa0; 20], 500, 10, &[0; 20]);
        let d = Def::of_line(&format!("v4:{}=v4-ETH-USDC-500-10", hex(&id)), &manager, &tokens(), &|_| None).unwrap();
        assert_eq!((d.v4, d.holder, d.token0, d.token1), (true, manager, Some([0; 20]), Some([0xa0; 20])));
        assert_eq!(d.words[0], v4_state(&id, 6));
        assert_eq!(d.words[3], after(&v4_state(&id, 6), 3));
        // a name whose tokens do not hash to the id proves nothing
        let d = Def::of_line(&format!("v4:{}=v4-ETH-USDC-3000-60", hex(&id)), &manager, &tokens(), &|_| None).unwrap();
        assert_eq!(d.token0, None);
        // the first word: lp fee (bytes 3..6), protocol fee (6..9), tick, price
        let mut c = Contract::new(manager);
        let mut w = [0u8; 32];
        w[3..6].copy_from_slice(&[0, 0x01, 0xf4]);
        w[6..9].copy_from_slice(&[0, 0x10, 0x20]);
        w[9..12].copy_from_slice(&[0x00, 0x01, 0x00]);
        w[31] = 1;
        c.set_slot(&d.words[0], &w);
        let s = d.state(&c);
        assert_eq!((s.lp_fee, s.protocol_fee, s.tick, s.sqrt_price[19]), (500, 0x1020, 256, 1));
        // the pools a block's slots touch
        let p = Pools::of_list(&format!("v4:{}=v4-ETH-USDC-500-10\n0x{}=v3-USDC-WETH-500\n", hex(&id), hex(&[0x88; 20])), manager, &tokens(), &|_| None);
        let mut out = HashMap::new();
        p.touched(&manager, &mut [keccak256(&d.words[3]), [9; 32]].into_iter(), &mut out);
        p.touched(&[0x88; 20], &mut [keccak256(&word(&[1])), keccak256(&word(&[7]))].into_iter(), &mut out);
        p.touched(&[0x99; 20], &mut [keccak256(&word(&[0]))].into_iter(), &mut out);
        assert_eq!(out, HashMap::from([(0, rec::POOL_LIQUIDITY), (1, rec::POOL_FEES0)]));
        assert_eq!(p.find(&format!("0X{}", hex(&id).to_uppercase())).map(|d| d.v4), Some(true));
        assert_eq!(p.find("v3-USDC-WETH-500").map(|d| d.v4), Some(false));
    }

    #[test]
    fn ticks_are_found_through_the_bitmap_and_the_spacing_from_them() {
        let manager = [0x44u8; 20];
        let id = [0x77u8; 32];
        let d = Def::of_line(&format!("v4:{}=v4-ETH-USDC-500-k77777777", hex(&id)), &manager, &tokens(), &|_| None).unwrap();
        assert_eq!((d.token0, d.token1), (Some([0; 20]), Some([0xa0; 20])));
        let mut c = Contract::new(manager);
        // spacing 60: ticks -120, 60, 15360 (compressed -2, 1, 256) in use
        for (t, gross, net) in [(-120i32, 5u128, 5i128), (60, 3, -2), (15_360, 3, -3)] {
            let comp = t / 60;
            let (position, bit) = (comp >> 8, (comp & 255) as usize);
            let at = map_slot(&int_word(position as i64), &d.bitmap);
            let mut w = c.slot(&at);
            w[31 - bit / 8] |= 1 << (bit % 8);
            c.set_slot(&at, &w);
            let mut info = [0u8; 32];
            info[..16].copy_from_slice(&net.to_be_bytes());
            info[16..].copy_from_slice(&gross.to_be_bytes());
            c.set_slot(&map_slot(&int_word(t as i64), &d.ticks), &info);
        }
        assert_eq!(d.spacing(&c), Some(60));
        assert_eq!(d.ticks_between(&c, -1000, 1000), vec![(-120, 5), (60, -2)]);
        // a name whose spacing is no spacing is not taken at its word
        let zero = Def::of_line(&format!("v4:{}=v4-ETH-USDC-500-0", hex(&id)), &manager, &tokens(), &|_| None).unwrap();
        assert_eq!(zero.spacing.get(), None);
        assert_eq!(d.ticks_between(&c, -MAX_TICK, MAX_TICK), vec![(-120, 5), (60, -2), (15_360, -3)]);
        assert_eq!(d.ticks_between(&c, 61, 15_359), vec![]);
        assert_eq!(d.tick(&c, 60), (3, -2));
    }

    #[test]
    fn a_spacing_is_found_from_every_tick_marked_and_an_empty_pool_is_looked_at_again() {
        // spacing 10, ticks -800..-100 by 100 and -80..-10 by 10 in use: spacing 1 fits the first eight marks, not all
        let manager = [0x44u8; 20];
        let d = Def::of_line(&format!("v4:{}=v4-ETH-USDC-500-k55555555", hex(&[0x55u8; 32])), &manager, &tokens(), &|_| None).unwrap();
        let mut c = Contract::new(manager);
        assert_eq!(d.spacing(&c), None);
        let ticks: Vec<i32> = (1..=8).map(|k| -100 * k).chain((1..=8).map(|k| -10 * k)).collect();
        for t in &ticks {
            let comp = t / 10;
            let (position, bit) = (comp >> 8, (comp & 255) as usize);
            let at = map_slot(&int_word(position as i64), &d.bitmap);
            let mut w = c.slot(&at);
            w[31 - bit / 8] |= 1 << (bit % 8);
            c.set_slot(&at, &w);
            let mut info = [0u8; 32];
            info[31] = 1;
            c.set_slot(&map_slot(&int_word(*t as i64), &d.ticks), &info);
        }
        assert_eq!(d.spacing(&c), Some(10));
        // spacing 10 with ticks m and 10m in use for 512 m's: spacing 1 fits the first 512 marks, not all of them
        let e = Def::of_line(&format!("v4:{}=v4-ETH-USDC-500-k66666666", hex(&[0x66u8; 32])), &manager, &tokens(), &|_| None).unwrap();
        let mut c2 = Contract::new(manager);
        for i in 0..512i32 {
            for t in [-6000 + 10 * i, 10 * (-6000 + 10 * i)] {
                let comp = t / 10;
                let (position, bit) = (comp >> 8, (comp & 255) as usize);
                let at = map_slot(&int_word(position as i64), &e.bitmap);
                let mut w = c2.slot(&at);
                w[31 - bit / 8] |= 1 << (bit % 8);
                c2.set_slot(&at, &w);
                let mut info = [0u8; 32];
                info[31] = 1;
                c2.set_slot(&map_slot(&int_word(t as i64), &e.ticks), &info);
            }
        }
        assert_eq!(e.spacing(&c2), Some(10));
        // a pool by a name two pools have is not found by it
        let p = Pools::of_list(&format!("v4:{}=v4-ETH-USDC-500-kaaaa\nv4:{}=v4-ETH-USDC-500-kaaaa\n", hex(&[1u8; 32]), hex(&[2u8; 32])), manager, &tokens(), &|_| None);
        assert_eq!(p.defs.len(), 2);
        assert!(p.find("v4-ETH-USDC-500-kaaaa").is_none() && p.find(&hex(&[1u8; 32])).is_some());
    }

    #[test]
    fn depth_at_a_ticks_edge_is_never_less_than_nothing_and_keeps_a_small_remainder() {
        // the price exactly at tick -10000 with all its liquidity starting there: nothing more to sell into below
        let l = 1_000_000_000_000_000_000u128;
        let below = depth(root_at(-10_000) * (1.0 - 1e-15), -10_000, l, &[(-10_000, l as i128)], 25.0, false);
        let above = depth(root_at(-10_000) * (1.0 + 1e-15), -10_000, l, &[(-10_000, l as i128)], 25.0, false);
        assert!(below == 0.0 && (0.0..1e4).contains(&above), "{below} {above}");
        // a remainder of 10^12 beside 2^100: kept across the tick
        let big = (1u128 << 100) + 1_000_000_000_000;
        let d = depth(1.0, 0, big, &[(0, 1i128 << 100)], 100.0, false);
        let want = 1e12 * (1.0 / 0.99f64.sqrt() - 1.0);
        assert!((d - want).abs() / want < 1e-6, "{d} {want}");
    }

    #[test]
    fn counters_wrap_and_their_fees_are_exact() {
        let (one, two) = (word(&[1]), word(&[2]));
        assert_eq!(sub(&two, &one), one);
        assert_eq!(sub(&one, &two), [0xff; 32]);
        let mut big = [0u8; 32];
        big[15] = 1; // 2^128
        assert_eq!(x128(&big), 1.0);
        // (2^128 * 3) * 5 >> 128 = 15; a counter of 2^200 times 2^100 >> 128 = 2^172
        let mut w = [0u8; 32];
        w[15] = 3;
        assert_eq!(small(&times(&w, 5)), Some(15));
        let mut w = [0u8; 32];
        w[31 - 25] = 1; // 2^200
        let mut want = [0u8; 32];
        want[31 - 21] = 0x10; // 2^172 = byte 21 from the low end, bit 4
        assert_eq!(times(&w, 1u128 << 100), want);
        assert_eq!(small(&want), None);
    }

    #[test]
    fn depth_walks_the_ticks_as_a_swap_would() {
        // one range everywhere: moving the price up by p takes L * (sqrt(1+p) - 1) * sqrt(P)
        let l = 1_000_000u128;
        let up = depth(1.0, 0, l, &[], 100.0, true);
        assert!((up - 1e6 * (1.01f64.sqrt() - 1.0)).abs() < 1e-6);
        let down = depth(1.0, 0, l, &[], 100.0, false);
        assert!((down - 1e6 * (1.0 / 0.99f64.sqrt() - 1.0)).abs() < 1e-6);
        // liquidity ending at tick 50 (net -L there): past it nothing more is paid going up
        let ends = depth(1.0, 0, l, &[(50, -(l as i128))], 100.0, true);
        assert!((ends - 1e6 * (root_at(50) - 1.0)).abs() < 1e-6);
        // and going down past a tick below that adds liquidity upward (net +L at -50): it leaves the range
        let below = depth(1.0, 0, l, &[(-50, l as i128)], 100.0, false);
        assert!((below - 1e6 * (1.0 / root_at(-50) - 1.0)).abs() < 1e-6);
    }
}
