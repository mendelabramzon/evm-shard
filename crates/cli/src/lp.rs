//! `evm-shard lp`: where providing liquidity paid. Every watched pool's fees per unit of liquidity, read exactly from
//! its fee counters block after block, against what arbitrage took from liquidity there (loss-versus-rebalancing,
//! from the pool's own price block after block), for positions of several widths -- kept an hour a row, ranked on a
//! board.
//!
//! * **Fees, exactly.** A pool's fee counters (`feeGrowthGlobal`) grow by each swap's fee over the liquidity in range:
//!   what a unit of liquidity that stood in range earned. Their growth between two blocks is what such a position
//!   earned between them -- whoever else came and went (liquidity added just before a swap and taken just after
//!   included). Read from the node's POOL records, so from storage proved against each block's state root. Growth is
//!   taken as it comes, with its sign: where the chain took a block back, the counters' fall takes back what it had
//!   added, and every sum stays the counters' own difference across it.
//! * **What arbitrage took.** A position in range loses to arbitrage, as the price moves, a quarter of the root of
//!   the price times the square of the move of its logarithm per unit of liquidity (Milionis et al.), taken block by
//!   block from the pool's own price. Fees less that is what liquidity there kept.
//! * **Positions.** For each half-width (1, 5, 10, 25, 50, 100, 500 basis points, and the whole range) a position
//!   that stands centred on the price and is moved -- centred again -- the first block the price leaves it: the fees
//!   it took and the loss it bore while in range, over what a unit of liquidity there is worth (at its centre; the
//!   whole range at the price of each block), how often it had to be moved, and the gas the moves took at their own
//!   blocks' base fees. A width narrower than the pool's tick spacing allows is not weighed. A move: 450,000 gas at
//!   the block's base fee and 0.1 gwei more, and half the position swapped back at the pool's own fee (out of range
//!   a position is all one token). Dollars: the pools' own prices (USDC is a dollar; every other token is priced
//!   through its deepest pool with a token already priced).
//! * **What was followed.** Every stretch between two blocks followed one after the other is time covered, in the
//!   hour it fell in; a day's figures are the window's sums over the time it covered. Where the ring did not say
//!   every block in between (the reader started, the ring ran over, the node's state is not where the reader's is),
//!   the pools' words are asked of the node's door: under ten minutes, what they grew by meanwhile is taken; longer,
//!   the words are begun from (the stretch is not covered, and what it earned is not counted).
//! * **Hours.** A pool's hour is a row of `OUT/hours/DAY.tsv` (the time each hour covered: `DAY.cover.tsv`). The day's
//!   files are written whole, again, at each hour's end, from the last 26 hours the reader keeps in `OUT/state.tsv`
//!   with each pool's last words: a restart goes on where the checkpoint stood.
//! * **The board**, `--board` (`OUT/board.json`), every `--board-every` seconds (60): every pool that changed in the
//!   last 24 hours, best first by what its best position kept a day at `--size-usd` (1,000) less its moves' gas, over
//!   the last 24 hours and the last one -- the day before is what held best a day later on cochain's perps board.
//!
//! `evm-shard lp --ring PATH --rpc ADDR --out DIR [--board FILE] [--status FILE] [--size-usd N] [--board-every S]`

use crate::args::Args;
use crate::hex::{hex, unhex};
use crate::pools::{after, v4_state};
use crate::rpc::{call, elements, member};
use crate::swaps::{Feed, PoolBlock, Said, Swap};
use crate::uni::{root_price, sub, x128};
use shard_base::rec::shard as rec;
use shard_base::ring::{Poll, Reader};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

/// The half-widths of the positions weighed, in basis points (0: the whole range).
const BANDS: [f64; 8] = [1.0, 5.0, 10.0, 25.0, 50.0, 100.0, 500.0, 0.0];
/// How long a block waits for its receipts (cochain has them a second or two after the node has the block).
const RECEIPTS_WAIT: Duration = Duration::from_secs(30);
const NB: usize = BANDS.len();
/// Gas a position's move takes (its liquidity taken out, its fees collected, put in again elsewhere): an estimate.
const GAS_PER_MOVE: f64 = 450_000.0;
/// What a move pays a unit of gas over the base fee (wei).
const TIP_WEI: f64 = 1e8;
/// Longer than this between two states read, what the counters grew by across it is not credited to any hour.
const LONG_GAP_S: u64 = 600;
/// The hours kept (the board's day, and the hour before it).
const KEEP_HOURS: u64 = 26;
/// The dollar: what every other token is priced from; and ether, what gas is paid in (wrapped, and the coin itself).
const USDC: &str = "a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
const WETH: &str = "c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";

#[derive(Clone, Debug)]
pub(crate) struct Tok {
    pub(crate) symbol: String,
    pub(crate) address: [u8; 20],
    pub(crate) decimals: i32,
    /// What it is worth one of (USD, EUR, ETH, BTC, ...): the pools' prices are held against it.
    pub(crate) peg: String,
}

/// What a pool is (from the node's door).
#[derive(Clone, Debug)]
pub(crate) struct Info {
    pub(crate) key: String,
    pub(crate) name: String,
    pub(crate) v4: bool,
    pub(crate) holder: [u8; 20],
    pub(crate) id: [u8; 32],
    pub(crate) fee: u32,
    pub(crate) spacing: Option<i32>,
    pub(crate) t0: Option<Tok>,
    pub(crate) t1: Option<Tok>,
    /// Its tokens proved (by its code or its id), not only named: only then are they priced in dollars.
    pub(crate) proved: bool,
}

/// A pool's words as last read.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Last {
    pub(crate) block: u64,
    pub(crate) time: u64,
    pub(crate) sqrt: [u8; 20],
    pub(crate) tick: i32,
    pub(crate) liquidity: u128,
    pub(crate) fg0: [u8; 32],
    pub(crate) fg1: [u8; 32],
    pub(crate) lp_fee: u32,
    pub(crate) protocol_fee: u32,
}

impl Last {
    fn root(&self) -> f64 {
        root_price(&self.sqrt)
    }

    /// The same price, liquidity and counters (what a listing of every pool says again of one that did not move).
    fn same(&self, o: &Last) -> bool {
        (self.sqrt, self.liquidity, self.fg0, self.fg1) == (o.sqrt, o.liquidity, o.fg0, o.fg1)
    }

    /// The rate a swap paying in token0 (`zero_for_one`) or token1 is charged in all, protocol included, as a
    /// fraction: v3's protocol part is taken out of its fee, v4's is charged with it (`p + l - p*l`, in millionths).
    fn swap_rate(&self, v4: bool, zero_for_one: bool) -> f64 {
        let l = self.lp_fee as u64;
        if !v4 {
            return l as f64 / 1e6;
        }
        let p = (if zero_for_one { self.protocol_fee & 0xfff } else { self.protocol_fee >> 12 }) as u64;
        (p + l - p * l / 1_000_000) as f64 / 1e6
    }
}

/// A position of one width in one hour: the fees it took and the loss it bore, each over the value of a unit of its
/// liquidity; the records it was in range at; its moves, and the ether their gas cost at their blocks' base fees.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Band {
    fee: f64,
    lvr: f64,
    inside: u32,
    moves: u32,
    gas_eth: f64,
    /// What the moves' swaps (half the position back into the other token, at the pool's fee then) cost, as a share
    /// of the position.
    swap: f64,
}

/// A pool's hour.
#[derive(Clone, Debug, Default, PartialEq)]
struct Hour {
    start: u64,
    records: u32,
    first_block: u64,
    last_block: u64,
    /// The fee counters' growth (raw token units a unit of liquidity), and both in token1 at each block's price.
    fee0: f64,
    fee1: f64,
    fee_value1: f64,
    /// Loss-versus-rebalancing a unit of liquidity in range (token1 raw), and the summed squares of the moves of the
    /// price's logarithm.
    lvr1: f64,
    var: f64,
    root_open: f64,
    root_close: f64,
    root_high: f64,
    root_low: f64,
    l_last: u128,
    l_sum: f64,
    /// The fees themselves (the growth times the liquidity in range before the block) and the volume they stand for
    /// (over the fee its liquidity is paid, the protocol's part taken out), raw units of the token paid in.
    fees0: f64,
    fees1: f64,
    vol0: f64,
    vol1: f64,
    lp_fee: u32,
    protocol_fee: u32,
    /// The counters when the hour began (as last read before it, at `block_open`) and as it ended.
    block_open: u64,
    fg0_open: [u8; 32],
    fg1_open: [u8; 32],
    block_close: u64,
    fg0_close: [u8; 32],
    fg1_close: [u8; 32],
    bands: [Band; NB],
}

pub(crate) fn w32(s: &str) -> Option<[u8; 32]> {
    let h = s.trim_start_matches("0x");
    (h.len() <= 64).then(|| unhex(&format!("{h:0>64}")))?
}

/// A word as this reader writes one: 64 hex digits, no fewer (a field cut short is no zero).
fn word(s: &str) -> Option<[u8; 32]> {
    (s.len() == 64).then(|| unhex(s))?
}

/// A counter's growth from `a` to `b`, with its sign (a counter that fell: the chain took a block back), in units.
fn growth(b: &[u8; 32], a: &[u8; 32]) -> f64 {
    let d = sub(b, a);
    if d[0] & 0x80 != 0 {
        -x128(&sub(a, b))
    } else {
        x128(&d)
    }
}

/// The part of a token paid in that its liquidity keeps, as a fraction of the amount (the protocol's part out): v3's
/// `feeProtocol` takes 1/n of the fee (a nibble each way), v4's protocol fee is its own rate (12 bits each way).
fn kept_rate(lp_fee: u32, protocol_fee: u32, v4: bool, zero_for_one: bool) -> f64 {
    let fee = lp_fee as f64 / 1e6;
    if v4 {
        // the swap's fee is p + l - p*l/10^6 millionths, the protocol's part p of the amount: the liquidity keeps
        // l - p*l/10^6
        let (p, l) = ((if zero_for_one { protocol_fee & 0xfff } else { protocol_fee >> 12 }) as u64, lp_fee as u64);
        (l - p * l / 1_000_000) as f64 / 1e6
    } else {
        let n = if zero_for_one { protocol_fee % 16 } else { protocol_fee >> 4 };
        if n == 0 {
            fee
        } else {
            fee * (1.0 - 1.0 / n as f64)
        }
    }
}

/// What a pool's liquidity keeps of a swap's gross amount in, and the swap's whole fee, both as fractions: v4 -- of a
/// swap whose whole fee was `total` (its event's, the protocol's part in it; none: the pool's static fee) -- the whole
/// less the protocol's p; v3 its fee less the protocol's 1/n.
fn kept_of(total: Option<u32>, lp_fee: u32, protocol_fee: u32, v4: bool, zero_for_one: bool) -> (f64, f64) {
    if v4 {
        let p = (if zero_for_one { protocol_fee & 0xfff } else { protocol_fee >> 12 }) as u64;
        let l = lp_fee as u64;
        let total = total.map_or(p + l - p * l / 1_000_000, |t| t as u64);
        (total.saturating_sub(p) as f64 / 1e6, total as f64 / 1e6)
    } else {
        (kept_rate(lp_fee, protocol_fee, false, zero_for_one), lp_fee as f64 / 1e6)
    }
}

/// Whether `s` is one JSON value whose brackets and strings close (what another program wrote is not trusted to be
/// whole: a board with a broken part is no board).
pub(crate) fn json_whole(s: &str) -> bool {
    let (mut depth, mut in_str, mut esc) = (0i64, false, false);
    for ch in s.chars() {
        if in_str {
            match (esc, ch) {
                (true, _) => esc = false,
                (false, '\\') => esc = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' | '[' => depth += 1,
            '}' | ']' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0 && !in_str && s.trim_start().starts_with('{') && s.trim_end().ends_with('}')
}

/// The pools' real positions' record (`--realized FILE`): each pool's object by its key; none if the file does not
/// read whole.
fn read_realized(path: &str) -> Option<HashMap<String, String>> {
    let text = std::fs::read_to_string(path).ok()?;
    if !json_whole(&text) {
        return None;
    }
    let pools = member(&text, "pools")?;
    let mut out = HashMap::new();
    for p in elements(pools) {
        let key = member(p, "key")?.trim_matches('"').to_ascii_lowercase();
        if json_whole(p) {
            out.insert(key, p.to_string());
        }
    }
    Some(out)
}

/// A key's hash, folded: what tells one set of pools from another.
pub(crate) fn fingerprint(key: &str) -> u64 {
    let h = shard_base::keccak::keccak256(key.as_bytes());
    u64::from_le_bytes(h[..8].try_into().unwrap())
}

/// A move of the price's root within a block (one swap's, or the block's first price to its last), with what a unit
/// of liquidity in its way keeps of its net amount in.
struct Leg {
    from: f64,
    to: f64,
    keep: f64,
}

/// What a unit of liquidity in [lo, hi] (roots of the price) was paid along `legs`: token0 and token1 raw, and the
/// token0 valued in token1 at the price it was paid at. Within a band the liquidity is constant, and a move of the root
/// from a to b takes L*(b-a) of token1 in (up) or L*(1/b-1/a) of token0 (down), which at the leg's own price (a*b) is
/// L*(a-b) of token1. Only the part of each move inside the band counts.
fn paid_by(legs: &[Leg], lo: f64, hi: f64) -> (f64, f64, f64) {
    let (mut t0, mut t1, mut v0) = (0.0, 0.0, 0.0);
    for l in legs {
        let (a, b) = (l.from.clamp(lo, hi), l.to.clamp(lo, hi));
        if b > a {
            t1 += (b - a) * l.keep;
        } else if a > b && b > 0.0 {
            t0 += (1.0 / b - 1.0 / a) * l.keep;
            v0 += (a - b) * l.keep;
        }
    }
    (t0, t1, v0)
}

impl Hour {
    fn open(start: u64, last: &Last) -> Hour {
        let r = last.root();
        Hour { start, root_open: r, root_close: r, root_high: r, root_low: r, block_open: last.block, fg0_open: last.fg0, fg1_open: last.fg1, ..Default::default() }
    }

    const HEAD: &'static str = "hour\tkey\trecords\tfirst_block\tlast_block\tfee0\tfee1\tfee_value1\tlvr1\tvar\troot_open\troot_close\troot_high\troot_low\tl_last\tl_sum\tfees0\tfees1\tvol0\tvol1\tlp_fee\tprotocol_fee\tblock_open\tfg0_open\tfg1_open\tblock_close\tfg0_close\tfg1_close";
    const FIXED: usize = 28;

    fn head() -> String {
        let mut h = Hour::HEAD.to_string();
        for b in BANDS {
            let w = if b == 0.0 { "full".to_string() } else { format!("{b}") };
            let _ = write!(h, "\tfee_{w}\tlvr_{w}\tinside_{w}\tmoves_{w}\tgas_eth_{w}\tswap_{w}");
        }
        h
    }

    fn row(&self, key: &str) -> String {
        let mut o = format!(
            "{}\t{key}\t{}\t{}\t{}\t{:e}\t{:e}\t{:e}\t{:e}\t{:e}\t{:e}\t{:e}\t{:e}\t{:e}\t{}\t{:e}\t{:e}\t{:e}\t{:e}\t{:e}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            self.start,
            self.records,
            self.first_block,
            self.last_block,
            self.fee0,
            self.fee1,
            self.fee_value1,
            self.lvr1,
            self.var,
            self.root_open,
            self.root_close,
            self.root_high,
            self.root_low,
            self.l_last,
            self.l_sum,
            self.fees0,
            self.fees1,
            self.vol0,
            self.vol1,
            self.lp_fee,
            self.protocol_fee,
            self.block_open,
            hex(&self.fg0_open),
            hex(&self.fg1_open),
            self.block_close,
            hex(&self.fg0_close),
            hex(&self.fg1_close)
        );
        for b in &self.bands {
            let _ = write!(o, "\t{:e}\t{:e}\t{}\t{}\t{:e}\t{:e}", b.fee, b.lvr, b.inside, b.moves, b.gas_eth, b.swap);
        }
        o
    }

    /// A row read back: the hour and its pool's key.
    fn read(line: &str) -> Option<(String, Hour)> {
        let f: Vec<&str> = line.split('\t').collect();
        // six columns a width (five before the swaps' cost was kept: none)
        let per = match f.len() {
            n if n == Hour::FIXED + 6 * NB => 6,
            n if n == Hour::FIXED + 5 * NB => 5,
            _ => return None,
        };
        let x = |i: usize| f[i].parse::<f64>().ok();
        let n = |i: usize| f[i].parse::<u64>().ok();
        let mut h = Hour {
            start: n(0)?,
            records: f[2].parse().ok()?,
            first_block: n(3)?,
            last_block: n(4)?,
            fee0: x(5)?,
            fee1: x(6)?,
            fee_value1: x(7)?,
            lvr1: x(8)?,
            var: x(9)?,
            root_open: x(10)?,
            root_close: x(11)?,
            root_high: x(12)?,
            root_low: x(13)?,
            l_last: f[14].parse().ok()?,
            l_sum: x(15)?,
            fees0: x(16)?,
            fees1: x(17)?,
            vol0: x(18)?,
            vol1: x(19)?,
            lp_fee: f[20].parse().ok()?,
            protocol_fee: f[21].parse().ok()?,
            block_open: n(22)?,
            fg0_open: word(f[23])?,
            fg1_open: word(f[24])?,
            block_close: n(25)?,
            fg0_close: word(f[26])?,
            fg1_close: word(f[27])?,
            bands: [Band::default(); NB],
        };
        for (i, b) in h.bands.iter_mut().enumerate() {
            let at = Hour::FIXED + per * i;
            *b = Band { fee: x(at)?, lvr: x(at + 1)?, inside: f[at + 2].parse().ok()?, moves: f[at + 3].parse().ok()?, gas_eth: x(at + 4)?, swap: if per == 6 { x(at + 5)? } else { 0.0 } };
        }
        let finite = [h.fee0, h.fee1, h.fee_value1, h.lvr1, h.var, h.root_open, h.root_close, h.root_high, h.root_low, h.l_sum, h.fees0, h.fees1, h.vol0, h.vol1].iter().all(|v| v.is_finite()) && h.bands.iter().all(|b| [b.fee, b.lvr, b.gas_eth, b.swap].iter().all(|v| v.is_finite()));
        if !finite || h.start % 3600 != 0 {
            return None;
        }
        Some((f[1].to_string(), h))
    }
}

/// What a unit of liquidity of a position of half-width `bp` (0: the whole range) centred at `root` is worth, in
/// token1 (raw).
fn worth(root: f64, bp: f64) -> f64 {
    if bp == 0.0 {
        2.0 * root
    } else {
        2.0 * root * (1.0 - 1.0 / (1.0 + bp / 1e4).sqrt())
    }
}

/// Whether a price (its root) lies in a position of half-width `bp` centred at `center` (a root).
fn within(root: f64, center: f64, bp: f64) -> bool {
    if bp == 0.0 {
        return true;
    }
    let r = (1.0 + bp / 1e4).sqrt();
    root >= center / r && root <= center * r
}

/// Whether a position of that half-width can be made in a pool of that tick spacing (a tick is about a basis point:
/// the narrowest position is one spacing wide). A spacing not known: the whole range only.
fn feasible(bp: f64, spacing: Option<i32>) -> bool {
    bp == 0.0 || spacing.is_some_and(|s| 2.0 * bp >= s as f64)
}

fn hour_of(t: u64) -> u64 {
    t - t % 3600
}

/// Everything the reader keeps.
#[derive(Default)]
struct Book {
    /// Pool-blocks credited by their swaps (cochain's receipts), and by the block's first and last price alone (the
    /// receipts not had): since this reader began.
    by_swaps: u64,
    without_swaps: u64,
    /// Whether this reader reads the receipts (`--receipts`): fees by swaps.
    receipts: bool,
    /// What real positions made, by pool (`--realized FILE`, tools/lp-realized.py): each pool's object as written.
    realized: HashMap<String, String>,
    infos: HashMap<String, Info>,
    last: HashMap<String, Last>,
    /// Each position's centre (a root), by pool.
    centers: HashMap<String, [f64; NB]>,
    open: HashMap<String, Hour>,
    /// Hours ended, the last `KEEP_HOURS`, by pool.
    closed: HashMap<String, VecDeque<Hour>>,
    /// Seconds of the chain's time followed block after block, by hour.
    cover: BTreeMap<u64, f64>,
    /// The hour kept open.
    hour: u64,
    /// The state the reader's words are at: its block's number, hash and time; the last base fee read (0: none yet).
    block: u64,
    hash: [u8; 32],
    time: u64,
    base_fee: u64,
    /// When the first state was read (its block's time): the board says nothing of before.
    since: u64,
    /// Days whose file is to be written again (an hour of theirs ended, or a write failed).
    dirty: BTreeSet<String>,
    /// When each pool's words were first taken (its time is covered from then on), and when they were last begun
    /// again (its counters' difference across that is not all credited).
    born: HashMap<String, u64>,
    rebased: HashMap<String, u64>,
    /// Why the reader is to be brought to the door's state (asked again until the door answers).
    owed: Option<String>,
    chain: u64,
    records: u64,
    begun_again: u64,
    resyncs: u64,
}

pub(crate) fn key_of(holder: &[u8; 20], id: &[u8; 32]) -> String {
    if *id == [0; 32] {
        format!("0x{}", hex(holder))
    } else {
        format!("0x{}", hex(id))
    }
}

impl Book {
    /// A pool's words after a block (or as the door says them now): what it earned since its last, and what its
    /// positions did, into the hour kept open -- or, not `credit`ed, begun from. Words older than those held are
    /// passed over (a pool begun from the door's newer words while older blocks are still read).
    fn take(&mut self, key: &str, new: Last, credit: bool, base_fee: u64, swaps: Option<(&[Swap], (bool, bool))>) {
        let Some(last) = self.last.get(key).cloned() else {
            self.born.entry(key.to_string()).or_insert(new.time);
            self.centers.insert(key.to_string(), [new.root(); NB]);
            self.last.insert(key.to_string(), new);
            return;
        };
        if new.block < last.block {
            return;
        }
        if new.same(&last) {
            // (its fees' settings alone may have changed: said in its hour, no move made of it)
            if let Some(h) = self.open.get_mut(key) {
                (h.lp_fee, h.protocol_fee) = (new.lp_fee, new.protocol_fee);
            }
            self.last.insert(key.to_string(), new);
            return;
        }
        let (r0, r1) = (last.root(), new.root());
        if !credit || r0 <= 0.0 || r1 <= 0.0 {
            self.begun_again += 1;
            self.rebased.insert(key.to_string(), new.time);
            self.centers.insert(key.to_string(), [r1; NB]);
            self.last.insert(key.to_string(), new);
            return;
        }
        self.records += 1;
        let info = self.infos.get(key);
        let (spacing, v4) = (info.and_then(|i| i.spacing), info.is_some_and(|i| i.v4));
        let hour = self.hour;
        let h = self.open.entry(key.to_string()).or_insert_with(|| Hour::open(hour, &last));
        let (f0, f1) = (growth(&new.fg0, &last.fg0), growth(&new.fg1, &last.fg1));
        let mid = (r0 * r1).sqrt();
        let value1 = f1 + f0 * r0 * r1;
        let dln = 2.0 * (r1 / r0).ln();
        let lvr1 = mid * dln * dln / 4.0;
        // the block's path: each swap's move, from where the last one left the price, with what a unit of liquidity in
        // its way keeps of its net amount in (its own fee; its direction by what went in) -- or, the swaps not had, the
        // block's first price to its last (what is sure to have been paid: less than was, where the price went to and
        // fro). A swap with nothing in moved the price through liquidity nobody had: it paid nobody.
        // A counter that fell (a block taken back): what it had been credited is not known here, so the block that
        // replaced it is not credited either (the two about even); its loss and moves, by its prices, still count
        let fell = f0 < 0.0 || f1 < 0.0;
        // (receipts that name no swap of a pool whose price moved are not the block's: as if not had)
        let swaps = swaps.filter(|(sw, _)| !sw.is_empty() || r0 == r1);
        let mut legs: Vec<Leg> = Vec::new();
        let (mut sw_fee0, mut sw_fee1, mut sw_vol0, mut sw_vol1) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        let by_swaps = swaps.is_some() && !fell;
        let mut paid = (false, false);
        // a fee its hooks set swap by swap: without the swaps, what was paid where is not known at all
        let dynamic = v4 && info.is_some_and(|i| i.fee & 0x80_0000 != 0);
        match swaps {
            Some((sw, p)) if !fell => {
                paid = p;
                let mut s = r0;
                for x in sw {
                    let s1 = root_price(&x.sqrt);
                    if s1 <= 0.0 {
                        continue;
                    }
                    let (i0, i1) = x.amounts_in(v4);
                    if let Some(zfo) = x.zero_for_one(v4) {
                        let (kept, total) = kept_of(x.fee, last.lp_fee, last.protocol_fee, v4, zfo);
                        if total < 1.0 {
                            legs.push(Leg { from: s, to: s1, keep: kept / (1.0 - total) });
                        }
                        (sw_fee0, sw_fee1, sw_vol0, sw_vol1) = (sw_fee0 + i0 * kept, sw_fee1 + i1 * kept, sw_vol0 + i0, sw_vol1 + i1);
                    }
                    s = s1;
                }
            }
            _ if !fell && !dynamic => {
                let zfo = r1 < r0;
                let (kept, total) = kept_of(None, last.lp_fee, last.protocol_fee, v4, zfo);
                if total < 1.0 && r0 != r1 {
                    legs.push(Leg { from: r0, to: r1, keep: kept / (1.0 - total) });
                }
            }
            _ => {}
        }
        // what the counters grew by that no swap paid -- a flash loan's fee, a donation (said by the receipts) -- is
        // paid to the liquidity at the price: to a position holding it at the block's end. Each token apart, raw
        let (all0, all1, _) = paid_by(&legs, 0.0, f64::INFINITY);
        let unpaid = if by_swaps { (if paid.0 { (f0 - all0).max(0.0) } else { 0.0 }, if paid.1 { (f1 - all1).max(0.0) } else { 0.0 }) } else { (0.0, 0.0) };
        if by_swaps {
            self.by_swaps += 1;
        } else if !fell {
            self.without_swaps += 1;
        }
        if h.records == 0 {
            h.first_block = new.block;
        }
        h.records += 1;
        h.last_block = new.block;
        h.fee0 += f0;
        h.fee1 += f1;
        h.fee_value1 += value1;
        h.lvr1 += lvr1;
        h.var += dln * dln;
        h.root_close = r1;
        h.root_high = h.root_high.max(r1);
        h.root_low = h.root_low.min(r1);
        h.l_last = new.liquidity;
        h.l_sum += new.liquidity as f64;
        if by_swaps {
            // the pool's own: each swap's amount in, and its liquidity's part of it
            (h.fees0, h.fees1, h.vol0, h.vol1) = (h.fees0 + sw_fee0, h.fees1 + sw_fee1, h.vol0 + sw_vol0, h.vol1 + sw_vol1);
        } else if !fell {
            let l = last.liquidity as f64;
            h.fees0 += f0 * l;
            h.fees1 += f1 * l;
            let (k0, k1) = (kept_rate(last.lp_fee, last.protocol_fee, v4, true), kept_rate(last.lp_fee, last.protocol_fee, v4, false));
            if k0 > 0.0 {
                h.vol0 += f0 * l / k0;
            }
            if k1 > 0.0 {
                h.vol1 += f1 * l / k1;
            }
        }
        h.lp_fee = new.lp_fee;
        h.protocol_fee = new.protocol_fee;
        (h.block_close, h.fg0_close, h.fg1_close) = (new.block, new.fg0, new.fg1);
        // each position: in range across the block, it took the fees and bore the loss; out of it, moved to the price
        // (its gas at this block's base fee, its swap -- half of it, the token it was left holding paid in -- at the
        // pool's fee before the block)
        let centers = self.centers.entry(key.to_string()).or_insert([r0; NB]);
        let gas_eth = GAS_PER_MOVE * (base_fee as f64 + TIP_WEI) / 1e18;
        for (i, bp) in BANDS.iter().enumerate() {
            if !feasible(*bp, spacing) {
                continue;
            }
            let b = &mut h.bands[i];
            if *bp == 0.0 {
                // the whole range: always in, worth two roots of the price
                b.fee += value1 / worth(mid, 0.0);
                b.lvr += lvr1 / worth(mid, 0.0);
                b.inside += 1;
                continue;
            }
            if centers[i] <= 0.0 {
                centers[i] = r0;
            }
            let c = centers[i];
            let v = worth(c, *bp);
            // what it earned in the block: each leg's part inside it, each token never more than its counter grew by
            // (what any unit of liquidity anywhere was paid), and what no swap paid if it held the price at the end
            let earned = if fell {
                0.0
            } else {
                let r = (1.0 + bp / 1e4).sqrt();
                // (token0 valued in token1 at each leg's own price; what no swap paid, at the block's last)
                let (mut t0, mut t1, mut v0) = paid_by(&legs, c / r, c * r);
                if within(r1, c, *bp) {
                    (t0, t1, v0) = (t0 + unpaid.0, t1 + unpaid.1, v0 + unpaid.0 * r1 * r1);
                }
                let cap = |t: f64, f: f64| if t > 0.0 { (f.max(0.0) * (1.0 + 1e-6) / t).min(1.0) } else { 1.0 };
                t1 * cap(t1, f1) + v0 * cap(t0, f0)
            };
            b.fee += earned / v;
            if within(r0, c, *bp) && within(r1, c, *bp) {
                b.lvr += lvr1 / v;
                b.inside += 1;
            } else {
                // left above: all token1, paid in (one for zero); below: all token0
                let up = r1 > c;
                // the part of the move inside it before it left: its loss counted (its fees there are in `earned`)
                if within(r0, c, *bp) {
                    let r = (1.0 + bp / 1e4).sqrt();
                    let edge = if up { c * r } else { c / r };
                    let d = 2.0 * (edge / r0).ln();
                    b.lvr += (r0 * edge).sqrt() * d * d / 4.0 / worth(c, *bp);
                }
                b.moves += 1;
                b.gas_eth += gas_eth;
                b.swap += 0.5 * last.swap_rate(v4, !up);
                centers[i] = r1;
            }
        }
        self.last.insert(key.to_string(), new);
    }

    /// Seconds of the chain's time followed, in the hour kept open (what was earned across them is credited to it).
    fn covered(&mut self, seconds: u64) {
        if seconds > 0 {
            *self.cover.entry(self.hour).or_default() += seconds as f64;
        }
        while self.cover.len() as u64 > KEEP_HOURS + 1 {
            self.cover.pop_first();
        }
    }

    /// Every position centred on its pool's price now (after a stretch not followed: where they would have stood is
    /// not known).
    fn recenter(&mut self) {
        for (k, l) in &self.last {
            self.centers.insert(k.clone(), [l.root(); NB]);
        }
    }

    /// A pool let go (its writer no longer holds it): its words and positions forgotten, its hours kept.
    fn retire(&mut self, key: &str) {
        self.last.remove(key);
        self.centers.remove(key);
        self.born.remove(key);
        self.rebased.remove(key);
        self.infos.remove(key);
    }

    /// The hour every state from now on is of has begun: the hours before it end, and their days' files are due.
    fn ended(&mut self, start: u64) {
        if self.hour != 0 {
            self.dirty.insert(day_of(self.hour));
        }
        for (key, h) in self.open.drain() {
            self.dirty.insert(day_of(h.start));
            let q = self.closed.entry(key).or_default();
            q.retain(|x| x.start != h.start);
            q.push_back(h);
        }
        // (an hour of a day whose file is still to be written is kept until it is)
        let oldest = start.saturating_sub(KEEP_HOURS * 3600);
        let dirty = &self.dirty;
        for q in self.closed.values_mut() {
            q.retain(|h| h.start >= oldest || dirty.contains(&day_of(h.start)));
        }
        self.closed.retain(|_, q| !q.is_empty());
        self.hour = start;
    }

    /// The days' files due, written whole: the rows already in them (and lines they hold that this reader does not
    /// read) kept, the hours kept here put over them -- a day's file never loses a row.
    fn write_days(&mut self, out: &Path) {
        let dir = out.join("hours");
        let _ = std::fs::create_dir_all(&dir);
        for day in std::mem::take(&mut self.dirty) {
            let path = dir.join(format!("{day}.tsv"));
            let mut rows: BTreeMap<(u64, String), String> = BTreeMap::new();
            let mut foreign: Vec<String> = Vec::new();
            if let Ok(text) = std::fs::read_to_string(&path) {
                for l in text.lines().skip(1) {
                    match Hour::read(l) {
                        Some((k, h)) => {
                            rows.insert((h.start, k), l.to_string());
                        }
                        None if !l.trim().is_empty() => foreign.push(l.to_string()),
                        None => {}
                    }
                }
            }
            for (k, q) in &self.closed {
                for h in q.iter().filter(|h| day_of(h.start) == day) {
                    rows.insert((h.start, k.clone()), h.row(k));
                }
            }
            let mut text = Hour::head() + "\n";
            for l in rows.values().chain(foreign.iter()) {
                text.push_str(l);
                text.push('\n');
            }
            let cover_path = dir.join(format!("{day}.cover.tsv"));
            let mut cover: BTreeMap<u64, f64> = BTreeMap::new();
            if let Ok(t) = std::fs::read_to_string(&cover_path) {
                for l in t.lines().skip(1) {
                    if let Some((h, s)) = l.split_once('\t') {
                        if let (Ok(h), Ok(s)) = (h.parse::<u64>(), s.parse::<f64>()) {
                            cover.insert(h, s);
                        }
                    }
                }
            }
            for (h, s) in self.cover.iter().filter(|(h, _)| day_of(**h) == day && **h < self.hour) {
                cover.insert(*h, *s);
            }
            let mut ctext = String::from("hour\tseconds\n");
            for (h, s) in &cover {
                let _ = writeln!(ctext, "{h}\t{s}");
            }
            if let Err(e) = put(&path, &text).and_then(|_| put(&cover_path, &ctext)) {
                eprintln!("lp: the hours of {day}: {e}: written again at the next hour's end");
                self.dirty.insert(day);
            }
        }
    }

    /// The seconds of a window (from `from`) that a pool was followed for: the time covered since it came in.
    fn followed(&self, key: &str, from: u64) -> f64 {
        let born = self.born.get(key).copied().unwrap_or(0) as f64;
        self.cover
            .range(from..)
            .map(|(h, s)| {
                // an hour's cover is taken as one stretch running to its end -- the hour going on, to now -- as a start
                // or a pool's first sight makes it: only the part before the pool was first seen is not its own (a
                // reader begun at 10:38 covered 22 minutes of the hour, all of them its pools')
                let end = if *h == self.hour { self.time.max(*h) } else { h + 3600 } as f64;
                let first = (end - s).max(*h as f64);
                if born <= first {
                    *s
                } else if born < end {
                    s * (end - born) / (end - first).max(1.0)
                } else {
                    0.0
                }
            })
            .sum::<f64>()
    }
}

/// A file written whole or not at all.
fn put(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, path))
}

/// A day as `YYYY-MM-DD` (UTC).
fn day_of(t: u64) -> String {
    let days = (t / 86_400) as i64;
    // civil from days (Howard Hinnant's)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

/// A JSON string's text (its escapes undone, a surrogate pair made one character).
pub(crate) fn text_of(v: &str) -> String {
    let s = v.trim();
    let s = s.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(s);
    let (mut o, mut it) = (String::with_capacity(s.len()), s.chars().peekable());
    let hex4 = |it: &mut std::iter::Peekable<std::str::Chars>| -> Option<u32> { u32::from_str_radix(&it.by_ref().take(4).collect::<String>(), 16).ok() };
    while let Some(c) = it.next() {
        if c != '\\' {
            o.push(c);
            continue;
        }
        match it.next() {
            Some('n') => o.push('\n'),
            Some('t') => o.push('\t'),
            Some('r') => o.push('\r'),
            Some('b') => o.push('\u{8}'),
            Some('f') => o.push('\u{c}'),
            Some('u') => {
                let hi = hex4(&mut it);
                let c = match hi {
                    Some(h @ 0xd800..=0xdbff) => {
                        let mut look = it.clone();
                        if look.next() == Some('\\') && look.next() == Some('u') {
                            match hex4(&mut look) {
                                Some(lo @ 0xdc00..=0xdfff) => {
                                    it = look;
                                    char::from_u32(0x10000 + ((h - 0xd800) << 10) + (lo - 0xdc00))
                                }
                                _ => None,
                            }
                        } else {
                            None
                        }
                    }
                    Some(h) => char::from_u32(h),
                    None => None,
                };
                o.push(c.unwrap_or('\u{fffd}'));
            }
            Some(c) => o.push(c),
            None => {}
        }
    }
    o
}

/// The pools as the door says them: its block (number, hash, time), what each pool is, and its words there.
pub(crate) fn ask_pools(door: &str) -> Result<(u64, [u8; 32], u64, Vec<(Info, Last)>), String> {
    let r = call(door, "shard_pools", &[])?;
    let block: u64 = member(&r, "block").and_then(|b| b.parse().ok()).ok_or("no block")?;
    let hash: [u8; 32] = member(&r, "hash").and_then(|h| unhex(h.trim_matches('"'))).ok_or("no hash")?;
    let time: u64 = member(&r, "time").and_then(|b| b.parse().ok()).ok_or("no time")?;
    let s = |v: Option<&str>| v.map(text_of);
    let token = |v: Option<&str>| -> Option<Tok> {
        let v = v.filter(|v| v.starts_with('{'))?;
        Some(Tok { symbol: s(member(v, "symbol"))?, address: unhex(member(v, "address")?.trim_matches('"'))?, decimals: member(v, "decimals")?.parse().ok().filter(|d| (0..=36).contains(d))?, peg: s(member(v, "peg")).unwrap_or_default() })
    };
    let mut out = Vec::new();
    for p in elements(member(&r, "pools").ok_or("no pools")?) {
        let Some(key) = s(member(p, "key")) else { continue };
        // (the protocol's share of its fees is written down otherwise: what is reckoned from it here would be wrong)
        if member(p, "pancake") == Some("true") {
            return Err(format!("{key} is a PancakeSwap pool: fees are not reckoned for those"));
        }
        let v4 = member(p, "v4") == Some("true");
        let Some(holder) = member(p, "holder").and_then(|h| unhex::<20>(h.trim_matches('"'))) else { continue };
        let id = if v4 { w32(&key).unwrap_or([0; 32]) } else { [0; 32] };
        let info = Info {
            key: key.clone(),
            name: s(member(p, "name")).unwrap_or_else(|| key.clone()),
            v4,
            holder,
            id,
            fee: member(p, "fee").and_then(|f| f.parse().ok()).unwrap_or(0),
            spacing: member(p, "spacing").and_then(|f| f.parse().ok()).filter(|s| *s >= 1),
            t0: token(member(p, "token0")),
            t1: token(member(p, "token1")),
            proved: member(p, "tokens_proved") == Some("true"),
        };
        let (Some(sqrt), Some(fg0), Some(fg1)) = (member(p, "sqrtPriceX96").and_then(|x| unhex(x.trim_matches('"'))), s(member(p, "feeGrowthGlobal0X128")).and_then(|x| w32(&x)), s(member(p, "feeGrowthGlobal1X128")).and_then(|x| w32(&x))) else { continue };
        let last = Last {
            block,
            time,
            sqrt,
            tick: member(p, "tick").and_then(|x| x.parse().ok()).unwrap_or(0),
            liquidity: s(member(p, "liquidity")).and_then(|x| x.parse().ok()).unwrap_or(0),
            fg0,
            fg1,
            lp_fee: member(p, "lpFee").and_then(|x| x.parse().ok()).unwrap_or(0),
            protocol_fee: member(p, "protocolFee").and_then(|x| x.parse().ok()).unwrap_or(0),
        };
        out.push((info, last));
    }
    Ok((block, hash, time, out))
}

/// What the door says each pool is, taken (a pool new to the reader begun from its words there); none let go -- the
/// ring's own listings say which pools its writer holds as the reader goes through them.
fn describe_pools(b: &mut Book, pools: Vec<(Info, Last)>) {
    for (info, last) in pools {
        if !b.last.contains_key(&info.key) {
            b.take(&info.key, last, false, 0, None);
        }
        b.infos.insert(info.key.clone(), info);
    }
}

/// The pools of the door now, the reader brought to them: kept as the door names them (one it no longer names is let
/// go).
fn name_pools(b: &mut Book, pools: &[(Info, Last)]) {
    let named: std::collections::HashSet<&String> = pools.iter().map(|(i, _)| &i.key).collect();
    let gone: Vec<String> = b.last.keys().chain(b.infos.keys()).filter(|k| !named.contains(k)).cloned().collect();
    for k in gone {
        b.retire(&k);
    }
}

/// The reader brought to the door's state: every pool's words as the door says them now -- what each grew by since
/// the reader's state taken, where that was under ten minutes before. False: the door did not answer.
fn resync(b: &mut Book, door: &str, why: &str) -> bool {
    let (block, hash, time, pools) = match ask_pools(door) {
        Ok(x) if !x.3.is_empty() => x,
        Ok(_) => return false,
        Err(e) => {
            eprintln!("lp: {why}: the door did not say the pools ({e}): asked again");
            return false;
        }
    };
    if b.block != 0 && (block < b.block || time < b.time) {
        return true; // the door is not past the reader: nothing to bring
    }
    let short = b.time != 0 && time - b.time < LONG_GAP_S;
    println!("lp: {why}: brought to the door's block {block} ({}), the words since block {} {}", crate::hex::short(&hash), b.block, if short { "taken" } else { "begun from (too long ago to tell when they were earned)" });
    if b.hour == 0 {
        b.hour = hour_of(time);
    }
    if hour_of(time) > b.hour {
        b.ended(hour_of(time));
    }
    if short {
        b.covered(time - b.time);
    }
    if b.since == 0 {
        b.since = time;
    }
    name_pools(b, &pools);
    let base_fee = b.base_fee;
    for (info, last) in pools {
        let key = info.key.clone();
        b.infos.insert(key.clone(), info);
        b.take(&key, last, short, base_fee, None);
    }
    if !short {
        b.recenter();
    }
    (b.block, b.hash, b.time) = (block, hash, time);
    b.resyncs += 1;
    b.owed = None;
    true
}

/// The checkpoint: the reader's state, each pool's last words, positions' centres and times, the time covered, the
/// hours going on and the hours kept, the days to be written; its last line says it is whole.
fn save(b: &Book, out: &Path) {
    let mut o = format!("B\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n", b.block, hex(&b.hash), b.time, b.since, b.hour, b.base_fee, b.chain);
    for (k, l) in &b.last {
        let _ = writeln!(o, "S\t{k}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}", l.block, l.time, hex(&l.sqrt), l.tick, l.liquidity, hex(&l.fg0), hex(&l.fg1), l.lp_fee, l.protocol_fee);
    }
    for (k, c) in &b.centers {
        let _ = writeln!(o, "C\t{k}\t{}", c.iter().map(|x| format!("{x:e}")).collect::<Vec<_>>().join("\t"));
    }
    for (k, t) in &b.born {
        let _ = writeln!(o, "P\t{k}\t{t}");
    }
    for (k, t) in &b.rebased {
        let _ = writeln!(o, "X\t{k}\t{t}");
    }
    for (h, s) in &b.cover {
        let _ = writeln!(o, "V\t{h}\t{s:e}");
    }
    for (k, h) in &b.open {
        let _ = writeln!(o, "H\t{}", h.row(k));
    }
    for (k, q) in &b.closed {
        for h in q {
            let _ = writeln!(o, "R\t{}", h.row(k));
        }
    }
    for d in &b.dirty {
        let _ = writeln!(o, "D\t{d}");
    }
    o.push_str("E\n");
    let path = out.join("state.tsv");
    if let Err(e) = put(&path, &o) {
        eprintln!("lp: {}: {e}", path.display());
    }
}

/// The checkpoint read back (of `chain`): None if there is none, it is not whole (one `E` line, its last), or a line of
/// it does not read.
fn load(out: &Path, chain: u64) -> Option<Book> {
    let text = std::fs::read_to_string(out.join("state.tsv")).ok()?;
    if !text.ends_with("\nE\n") || text.matches("\nE\n").count() != 1 {
        eprintln!("lp: {}: not whole (one end line, its last): not taken", out.join("state.tsv").display());
        return None;
    }
    let mut b = Book::default();
    let mut had = false;
    for l in text.lines() {
        let (tag, rest) = l.split_once('\t').unwrap_or((l, ""));
        let f: Vec<&str> = rest.split('\t').collect();
        match tag {
            // (a checkpoint of seven fields says its chain; one of six was Ethereum's)
            "B" if f.len() == 6 || f.len() == 7 => {
                let (Some(block), Some(hash), Some(time), Some(since), Some(hour), Some(fee)) = (f[0].parse().ok(), word(f[1]), f[2].parse().ok(), f[3].parse().ok(), f[4].parse().ok(), f[5].parse().ok()) else { return None };
                let of = if f.len() == 7 { f[6].parse().ok()? } else { 1 };
                if of != chain {
                    eprintln!("lp: the checkpoint is of chain {of}, not {chain}: not taken");
                    return None;
                }
                (b.block, b.hash, b.time, b.since, b.hour, b.base_fee, b.chain) = (block, hash, time, since, hour, fee, of);
                had = block > 0 && hour % 3600 == 0;
            }
            "S" if f.len() == 10 => {
                let last = (|| {
                    Some(Last {
                        block: f[1].parse().ok()?,
                        time: f[2].parse().ok()?,
                        sqrt: (f[3].len() == 40).then(|| unhex(f[3]))??,
                        tick: f[4].parse().ok()?,
                        liquidity: f[5].parse().ok()?,
                        fg0: word(f[6])?,
                        fg1: word(f[7])?,
                        lp_fee: f[8].parse().ok()?,
                        protocol_fee: f[9].parse().ok()?,
                    })
                })()?;
                if b.last.insert(f[0].to_string(), last).is_some() {
                    return None;
                }
            }
            "C" if f.len() == 1 + NB => {
                let c: Vec<f64> = f[1..].iter().filter_map(|x| x.parse().ok()).filter(|x: &f64| x.is_finite()).collect();
                b.centers.insert(f[0].to_string(), c.try_into().ok()?);
            }
            "P" if f.len() == 2 => {
                b.born.insert(f[0].to_string(), f[1].parse().ok()?);
            }
            "X" if f.len() == 2 => {
                b.rebased.insert(f[0].to_string(), f[1].parse().ok()?);
            }
            "V" if f.len() == 2 => {
                let s: f64 = f[1].parse().ok().filter(|s: &f64| s.is_finite() && *s >= 0.0)?;
                b.cover.insert(f[0].parse().ok()?, s);
            }
            "H" => {
                let (k, h) = Hour::read(rest)?;
                if b.open.insert(k, h).is_some() {
                    return None;
                }
            }
            "R" => {
                let (k, h) = Hour::read(rest)?;
                let q = b.closed.entry(k).or_default();
                if q.iter().any(|x| x.start == h.start) {
                    return None;
                }
                q.push_back(h);
            }
            "D" if f.len() == 1 => {
                b.dirty.insert(f[0].to_string());
            }
            "E" => {}
            _ => return None,
        }
    }
    for q in b.closed.values_mut() {
        q.make_contiguous().sort_by_key(|h| h.start);
    }
    // (a pool's words with no centres, or centres with no words: not this reader's checkpoint)
    if b.last.keys().any(|k| !b.centers.contains_key(k)) {
        return None;
    }
    had.then_some(b)
}

/// With no checkpoint: the hours of the last two days, read back from their files (each hour once).
fn load_hours(b: &mut Book, out: &Path, now: u64) {
    for day in [day_of(now.saturating_sub(86_400)), day_of(now)] {
        let dir = out.join("hours");
        if let Ok(text) = std::fs::read_to_string(dir.join(format!("{day}.tsv"))) {
            for l in text.lines().skip(1) {
                if let Some((k, h)) = Hour::read(l) {
                    let q = b.closed.entry(k).or_default();
                    if h.start + KEEP_HOURS * 3600 >= now && !q.iter().any(|x| x.start == h.start) {
                        q.push_back(h);
                    }
                }
            }
        }
        if let Ok(text) = std::fs::read_to_string(dir.join(format!("{day}.cover.tsv"))) {
            for l in text.lines().skip(1) {
                if let Some((h, s)) = l.split_once('\t') {
                    if let (Ok(h), Ok(s)) = (h.parse::<u64>(), s.parse::<f64>()) {
                        if s.is_finite() && s >= 0.0 {
                            b.cover.entry(h).or_insert(s);
                        }
                    }
                }
            }
        }
    }
    b.closed.retain(|_, q| !q.is_empty());
    for q in b.closed.values_mut() {
        q.make_contiguous().sort_by_key(|h| h.start);
    }
}

/// Dollars a whole token, from the pools whose tokens are proved: USDC is a dollar; every other token priced through
/// its deepest pool with a token already priced.
fn dollars(b: &Book) -> HashMap<[u8; 20], f64> {
    let mut px: HashMap<[u8; 20], f64> = HashMap::from([(unhex(USDC).unwrap(), 1.0)]);
    for _ in 0..6 {
        let mut best: HashMap<[u8; 20], (f64, f64)> = HashMap::new();
        for (k, i) in b.infos.iter().filter(|(_, i)| i.proved) {
            let (Some(t0), Some(t1), Some(l)) = (&i.t0, &i.t1, b.last.get(k)) else { continue };
            let root = l.root();
            if root <= 0.0 || l.liquidity == 0 {
                continue;
            }
            let whole = root * root * 10f64.powi(t0.decimals - t1.decimals);
            match (px.get(&t0.address), px.get(&t1.address)) {
                (Some(p0), None) => {
                    let depth = l.liquidity as f64 / root / 10f64.powi(t0.decimals) * p0;
                    if best.get(&t1.address).is_none_or(|(d, _)| depth > *d) {
                        best.insert(t1.address, (depth, p0 / whole));
                    }
                }
                (None, Some(p1)) => {
                    let depth = l.liquidity as f64 * root / 10f64.powi(t1.decimals) * p1;
                    if best.get(&t0.address).is_none_or(|(d, _)| depth > *d) {
                        best.insert(t0.address, (depth, p1 * whole));
                    }
                }
                _ => {}
            }
        }
        if best.is_empty() {
            break;
        }
        for (a, (_, p)) in best {
            if p.is_finite() && p > 0.0 {
                px.insert(a, p);
            }
        }
    }
    px
}

/// A number as JSON writes one: finite, or null.
fn n(x: f64) -> String {
    // (a sum of nothing is -0: written as 0)
    let x = x + 0.0;
    if x.is_finite() {
        format!("{x:.6e}")
    } else {
        "null".to_string()
    }
}

/// A string as JSON writes one.
fn quoted(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// A window of a pool's hours: its sums.
struct Window {
    records: u32,
    lvr1: f64,
    var: f64,
    fees0: f64,
    fees1: f64,
    vol0: f64,
    vol1: f64,
    bands: [Band; NB],
    from: Option<(u64, [u8; 32], [u8; 32])>,
}

fn window(hours: &[&Hour]) -> Window {
    let mut w = Window { records: 0, lvr1: 0.0, var: 0.0, fees0: 0.0, fees1: 0.0, vol0: 0.0, vol1: 0.0, bands: [Band::default(); NB], from: None };
    for h in hours {
        w.records += h.records;
        w.lvr1 += h.lvr1;
        w.var += h.var;
        w.fees0 += h.fees0;
        w.fees1 += h.fees1;
        w.vol0 += h.vol0;
        w.vol1 += h.vol1;
        for (a, b) in w.bands.iter_mut().zip(h.bands.iter()) {
            a.fee += b.fee;
            a.lvr += b.lvr;
            a.inside += b.inside;
            a.moves += b.moves;
            a.gas_eth += b.gas_eth;
            a.swap += b.swap;
        }
    }
    w.from = hours.iter().min_by_key(|h| h.start).map(|h| (h.block_open, h.fg0_open, h.fg1_open));
    w
}

/// The board: every pool that changed in the last 24 hours, best first.
fn board(b: &Book, size_usd: f64) -> String {
    let px = dollars(b);
    let eth = [WETH, "0000000000000000000000000000000000000000"].iter().find_map(|a| px.get(&unhex::<20>(a).unwrap()).copied()).unwrap_or(f64::NAN);
    let btc = ["2260fac5e5542a773aa44fbcfedf7c193bc2c599", "cbb7c0000ab88b473b1f5afd9ef808440eed33bf"].iter().find_map(|a| px.get(&unhex::<20>(a).unwrap()).copied()).unwrap_or(f64::NAN);
    let move_usd = if b.base_fee > 0 { GAS_PER_MOVE * (b.base_fee as f64 + TIP_WEI) / 1e18 * eth } else { f64::NAN };
    // the windows: the hours from 24 (and 1) before the hour going on, and the time each covered
    let (day_from, hour_from) = (b.hour.saturating_sub(24 * 3600), b.hour.saturating_sub(3600));
    let covered = |from: u64| b.cover.range(from..).map(|(_, s)| *s).sum::<f64>();
    let (day_s, hour_s) = (covered(day_from), covered(hour_from));
    struct Row {
        rank_usd: f64,
        json: String,
    }
    let mut rows: Vec<Row> = Vec::new();
    for (k, info) in &b.infos {
        let mut day: Vec<&Hour> = b.closed.get(k).map_or(Vec::new(), |q| q.iter().filter(|h| h.start >= day_from && h.start < b.hour).collect());
        day.extend(b.open.get(k).filter(|h| h.start == b.hour));
        if day.iter().all(|h| h.records == 0) {
            continue;
        }
        let last_hour: Vec<&Hour> = day.iter().copied().filter(|h| h.start >= hour_from).collect();
        let Some(l) = b.last.get(k) else { continue };
        let (d0, d1) = (info.t0.as_ref().map(|t| t.decimals), info.t1.as_ref().map(|t| t.decimals));
        // (dollars only of tokens proved: a pool named, not proved, says its returns but no dollars)
        let usd_raw = |t: &Option<Tok>| t.as_ref().filter(|_| info.proved).and_then(|t| px.get(&t.address).map(|p| p / 10f64.powi(t.decimals)));
        let (u0, u1) = (usd_raw(&info.t0), usd_raw(&info.t1));
        let root = l.root();
        let price = match (d0, d1) {
            (Some(a), Some(c)) => root * root * 10f64.powi(a - c),
            _ => f64::NAN,
        };
        // the liquidity in range at the price, valued as if it stood across 1% either side (what lies there is less
        // where it ends sooner: the door's `shard_pool` walks the ticks)
        let liquidity_usd_1pct = u1.map_or(f64::NAN, |u| worth(root, 100.0) * l.liquidity as f64 * u);
        // volume is the fees over the rate the liquidity keeps: not known where that rate is not (no fee, or a fee
        // its hooks set swap by swap)
        let volume_known = b.receipts || (l.lp_fee > 0 && !(info.v4 && info.fee & 0x80_0000 != 0));
        let continuous = |from: u64| b.rebased.get(k).is_none_or(|t| *t < from);
        let said = |w: &Window, from: u64| -> (String, f64) {
            let seconds = b.followed(k, from);
            let per_day = if seconds >= 60.0 { 86_400.0 / seconds } else { f64::NAN };
            let usd = |raw0: f64, raw1: f64| match (u0, u1) {
                (Some(a), Some(c)) => raw0 * a + raw1 * c,
                _ => f64::NAN,
            };
            let mut bands = Vec::new();
            let mut best: Option<(f64, String)> = None;
            for (i, bp) in BANDS.iter().enumerate() {
                if !feasible(*bp, info.spacing) {
                    continue;
                }
                let x = &w.bands[i];
                let (fee, lvr, moves) = (x.fee * per_day, x.lvr * per_day, x.moves as f64 * per_day);
                let in_range = if x.inside + x.moves > 0 { x.inside as f64 / (x.inside + x.moves) as f64 } else { f64::NAN };
                let gas_usd = if x.moves > 0 { x.gas_eth * per_day * eth } else { 0.0 };
                let swaps_usd = x.swap * per_day * size_usd;
                // the position's own liquidity beside the pool's in range now: it is paid its share of what the
                // liquidity there earns, no more (a pool with little liquidity pays a position of the size little of its
                // rate). Not sized without the pool's dollar price: no dollars then
                let (share, usd_day) = match u1 {
                    Some(u) if u > 0.0 => {
                        let ours = size_usd / (worth(root, *bp) * u);
                        let share = ours / (ours + l.liquidity as f64);
                        (share, size_usd * (fee * (1.0 - share) - lvr) - gas_usd - swaps_usd)
                    }
                    _ => (f64::NAN, f64::NAN),
                };
                let label = if *bp == 0.0 { "\"full\"".to_string() } else { format!("{bp}") };
                let one = format!(
                    "{{\"half_width_bp\":{label},\"fee_bp_day\":{},\"lvr_bp_day\":{},\"net_bp_day\":{},\"moves_day\":{},\"gas_usd_day\":{},\"rebalance_usd_day\":{},\"in_range\":{},\"share\":{},\"usd_day\":{}}}",
                    n(fee * 1e4),
                    n(lvr * 1e4),
                    n((fee - lvr) * 1e4),
                    n(moves),
                    n(gas_usd),
                    n(swaps_usd),
                    n(in_range),
                    n(share),
                    n(usd_day)
                );
                if usd_day.is_finite() && best.as_ref().is_none_or(|(u, _)| usd_day > *u) {
                    best = Some((usd_day, one.clone()));
                }
                bands.push(one);
            }
            let full = &w.bands[NB - 1];
            let (best_usd, best_json) = best.unwrap_or((f64::NEG_INFINITY, "null".to_string()));
            let from_json = w.from.map_or("null".to_string(), |(blk, f0, f1)| format!("{{\"block\":{blk},\"fee_growth0\":\"0x{}\",\"fee_growth1\":\"0x{}\"}}", hex(&f0), hex(&f1)));
            (
                format!(
                    "{{\"hours\":{},\"changes\":{},\"fees_usd\":{},\"volume_usd\":{},\"fee_full_bp_day\":{},\"lvr_full_bp_day\":{},\"vol_day_pct\":{},\"bands\":[{}],\"best\":{best_json},\"counters_from\":{from_json},\"counters_continuous\":{}}}",
                    n(seconds / 3600.0),
                    w.records,
                    n(usd(w.fees0, w.fees1) * per_day),
                    if volume_known { n(usd(w.vol0, w.vol1) * per_day) } else { "null".to_string() },
                    n(full.fee * per_day * 1e4),
                    n(full.lvr * per_day * 1e4),
                    n((w.var * per_day).sqrt() * 100.0),
                    bands.join(","),
                    continuous(from)
                ),
                best_usd,
            )
        };
        let (d24, rank_usd) = said(&window(&day), day_from);
        let (d1h, _) = said(&window(&last_hour), hour_from);
        let tok = |t: &Option<Tok>| t.as_ref().map_or("null".to_string(), |t| format!("{{\"symbol\":{},\"address\":\"0x{}\",\"decimals\":{},\"usd\":{}}}", quoted(&t.symbol), hex(&t.address), t.decimals, n(if info.proved { px.get(&t.address).copied().unwrap_or(f64::NAN) } else { f64::NAN })));
        // where the counters lie: a v3 pool's slots 1 and 2, a v4 pool's words one and two after its state's first
        let slots = if info.v4 {
            let s = v4_state(&info.id, 6);
            format!("[\"0x{}\",\"0x{}\"]", hex(&after(&s, 1)), hex(&after(&s, 2)))
        } else {
            "[\"0x1\",\"0x2\"]".to_string()
        };
        let json = format!(
            "{{\"key\":{},\"name\":{},\"v4\":{},\"fee\":{},\"spacing\":{},\"token0\":{},\"token1\":{},\"tokens_proved\":{},\"price\":{},\"tick\":{},\"liquidity\":\"{}\",\"liquidity_usd_1pct\":{},\"lp_fee\":{},\"protocol_fee\":{},\"h24\":{d24},\"h1\":{d1h},\"counters\":{{\"holder\":\"0x{}\",\"slots\":{slots},\"block\":{},\"fee_growth0\":\"0x{}\",\"fee_growth1\":\"0x{}\"}},\"realized\":{}}}",
            quoted(&info.key),
            quoted(&info.name),
            info.v4,
            info.fee,
            info.spacing.map_or("null".to_string(), |s| s.to_string()),
            tok(&info.t0),
            tok(&info.t1),
            info.proved,
            n(price),
            l.tick,
            l.liquidity,
            n(liquidity_usd_1pct),
            l.lp_fee,
            l.protocol_fee,
            hex(&info.holder),
            l.block,
            hex(&l.fg0),
            hex(&l.fg1),
            b.realized.get(&info.key).map_or("null", |x| x.as_str()),
        );
        rows.push(Row { rank_usd, json });
    }
    rows.sort_by(|a, c| c.rank_usd.partial_cmp(&a.rank_usd).unwrap_or(std::cmp::Ordering::Equal));
    // a token the pools price far from what it is pegged to: its decimals, or the pool it was priced through, are not
    // to be taken at their word
    let mut tokens: BTreeMap<String, &Tok> = BTreeMap::new();
    for i in b.infos.values().filter(|i| i.proved) {
        for t in [&i.t0, &i.t1].into_iter().flatten() {
            tokens.insert(hex(&t.address), t);
        }
    }
    let peg_usd = |p: &str| match p {
        "USD" => Some(1.0),
        "ETH" => Some(eth).filter(|x| x.is_finite()),
        "BTC" => Some(btc).filter(|x| x.is_finite()),
        _ => None,
    };
    let off: Vec<String> = tokens
        .values()
        .filter_map(|t| {
            let (have, want) = (px.get(&t.address).copied()?, peg_usd(&t.peg)?);
            let ratio = have / want;
            (!(0.5..=2.0).contains(&ratio) && !t.symbol.contains("stETH")).then(|| format!("{{\"symbol\":{},\"address\":\"0x{}\",\"peg\":{},\"usd\":{}}}", quoted(&t.symbol), hex(&t.address), quoted(&t.peg), n(have)))
        })
        .collect();
    format!(
        "{{\"at\":{},\"block\":{},\"hash\":\"0x{}\",\"since\":{},\"window_h\":{},\"hour_h\":{},\"eth_usd\":{},\"btc_usd\":{},\"base_fee_gwei\":{},\"gas_per_move\":{GAS_PER_MOVE},\"move_usd\":{},\"size_usd\":{},\"fees_from\":\"{}\",\"pool_blocks_by_swaps\":{},\"pool_blocks_without_swaps\":{},\"priced_off_peg\":[{}],\"pools\":[{}]}}",
        b.time,
        b.block,
        hex(&b.hash),
        b.since,
        n(day_s / 3600.0),
        n(hour_s / 3600.0),
        n(eth),
        n(btc),
        if b.base_fee > 0 { n(b.base_fee as f64 / 1e9) } else { "null".to_string() },
        n(move_usd),
        n(size_usd),
        // a position's fees: the part of each swap's move inside it (cochain's receipts); a block without them, the
        // part of the move from its first price to its last
        if b.receipts { "swaps" } else { "block prices" },
        b.by_swaps,
        b.without_swaps,
        off.join(","),
        rows.iter().map(|r| r.json.as_str()).collect::<Vec<_>>().join(",")
    )
}

/// A block's POOL record as the pool's words after it.
fn words(p: &rec::Pool, blk: &rec::Block) -> Last {
    Last { block: blk.number, time: blk.time, sqrt: p.sqrt_price, tick: p.tick, liquidity: p.liquidity, fg0: p.fee_growth0, fg1: p.fee_growth1, lp_fee: p.lp_fee, protocol_fee: p.protocol_fee }
}

/// A block read off the ring, its POOL records with it (`whole`: a boundary was read before its first record, so
/// none of them was missed): taken where it starts from the reader's state, else the door asked. A block whose
/// records list every pool (the first after a writer began) says which pools its writer holds: one it does not is let
/// go; one new to the reader is begun from its words there.
fn on_block(b: &mut Book, blk: &rec::Block, mine: Vec<rec::Pool>, whole: bool, door: &str, swaps: Option<&HashMap<String, PoolBlock>>) {
    if whole && (blk.base_number, blk.base_hash) == (b.block, b.hash) {
        // (a block of another branch may carry an earlier time: the reader's time does not go back)
        let dt = blk.time.saturating_sub(b.time);
        let long = dt >= LONG_GAP_S;
        if hour_of(blk.time) > b.hour {
            b.ended(hour_of(blk.time));
        }
        if !long {
            b.covered(dt);
        }
        if blk.base_fee > 0 {
            b.base_fee = blk.base_fee;
        }
        if mine.iter().any(|p| p.flags & rec::POOL_ALL != 0) {
            let listed: std::collections::HashSet<String> = mine.iter().map(|p| key_of(&p.holder, &p.id)).collect();
            let gone: Vec<String> = b.last.keys().filter(|k| !listed.contains(*k)).cloned().collect();
            for k in gone {
                b.retire(&k);
            }
        }
        for p in mine {
            let key = key_of(&p.holder, &p.id);
            if !b.infos.contains_key(&key) {
                // a pool the door has not described yet: what it is is asked of the door again; its words kept now
                b.infos.insert(key.clone(), Info { key: key.clone(), name: key.clone(), v4: p.id != [0; 32], holder: p.holder, id: p.id, fee: p.lp_fee, spacing: None, t0: None, t1: None, proved: false });
            }
            // (a whole block's receipts that name no event of a pool: it had none; an event that does not read, or its
            // protocol fee set anew within the block: its swaps not taken)
            let sw = match swaps.map(|m| m.get(&key)) {
                None => None,
                Some(None) => Some((&[][..], (false, false))),
                Some(Some(pb)) if pb.bad || pb.fee_set => None,
                Some(Some(pb)) => Some((pb.swaps.as_slice(), pb.paid)),
            };
            b.take(&key, words(&p, blk), !long, blk.base_fee, sw);
        }
        if long {
            b.recenter();
        }
        (b.block, b.hash, b.time) = (blk.number, blk.hash, b.time.max(blk.time));
    } else if blk.number > b.block {
        // a block that does not start from the reader's state (or whose records may not all have been read): the
        // pools' words are the door's
        let why = if whole { format!("block {} starts from block {}, the reader is at block {}", blk.number, blk.base_number, b.block) } else { format!("block {}'s records may not all have been read", blk.number) };
        if !resync(b, door, &why) {
            b.owed = Some(why);
        }
    }
}

pub fn run(a: &Args) {
    let ring_path = a.get("--ring").unwrap_or_else(|| crate::die("--ring PATH: the node's ring"));
    let door = a.get("--rpc").unwrap_or("127.0.0.1:8547").to_string();
    let chain = a.num("--network", 1);
    let out = std::path::PathBuf::from(a.get("--out").unwrap_or_else(|| crate::die("--out DIR: where the hours and the checkpoint are kept")));
    let (size_usd, board_every) = (a.num("--size-usd", 1000) as f64, Duration::from_secs(a.num("--board-every", 60).clamp(1, 86_400)));
    let status = a.get("--status").map(str::to_string);
    // cochain's receipts (every receipt of a block, checked against its header): each block's swaps, so that a
    // position is credited with the part of each swap's move inside it. Without them, a block's first and last price
    let manager: [u8; 20] = unhex(crate::pools::V4_POOL_MANAGER).unwrap_or([0; 20]);
    let mut feed = a.get("--receipts").map(|path| Feed::open(path, manager).unwrap_or_else(|e| crate::die(&format!("{path}: {e}"))));
    // the board where its readers are let read it (cochain's MCP: /dev/shm/evm-shard is open to them; the state is not)
    let board_path = a.get("--board").map_or_else(|| out.join("board.json"), std::path::PathBuf::from);
    std::fs::create_dir_all(out.join("hours")).unwrap_or_else(|e| crate::die(&format!("{}: {e}", out.display())));
    // one reader a folder
    let _lock = crate::run::lock_for(&out.join("lp.lock").to_string_lossy(), "another reader keeps this folder");

    // the state: the checkpoint's, or (none) the door's words to begin from, waited for
    let mut b = match load(&out, chain) {
        Some(b) => {
            println!("lp: going on from the checkpoint: block {}, {} pools' words, {} hours kept", b.block, b.last.len(), b.closed.values().map(|q| q.len()).sum::<usize>());
            b
        }
        None => Book { chain, ..Default::default() },
    };
    let mut said_wait = Instant::now() - Duration::from_secs(60);
    loop {
        let begun = if b.block == 0 {
            load_hours(&mut b, &out, shard_base::now_ns() / 1_000_000_000);
            resync(&mut b, &door, "begun")
        } else {
            // (what each pool is; which pools the writer holds is the ring's to say as it is read)
            match ask_pools(&door) {
                Ok((_, _, _, pools)) if !pools.is_empty() => {
                    describe_pools(&mut b, pools);
                    true
                }
                _ => false,
            }
        };
        if begun {
            break;
        }
        if said_wait.elapsed() >= Duration::from_secs(60) {
            eprintln!("lp: the door at {door} does not say the pools yet: waited for");
            said_wait = Instant::now();
        }
        std::thread::sleep(Duration::from_secs(3));
    }
    println!("lp: {} pools ({} with both tokens proved); at block {}: the ring's blocks after it are read", b.infos.len(), b.infos.values().filter(|i| i.proved).count(), b.block);

    let mut ino = crate::history::inode(ring_path);
    let mut ring = Reader::open(Path::new(ring_path)).unwrap_or_else(|e| crate::die(&format!("{ring_path}: {e}")));
    ring.seek_oldest();
    // a block is whole only if a boundary (a BLOCK or a START) was read before its first record, and every record of
    // it read
    let (mut pending, mut pending_block, mut boundary, mut first_whole): (Vec<rec::Pool>, u64, bool, Option<bool>) = (Vec::new(), 0, false, None);
    let (mut looked, mut asked, mut wrote, mut owed_at, mut due) = (Instant::now(), Instant::now(), Instant::now(), Instant::now(), true);
    let (mut lost, mut describe_again) = (0u64, false);
    // blocks read whole from the node's ring, waiting for their swaps (in order; the first waits RECEIPTS_WAIT at most)
    let mut queue: VecDeque<(rec::Block, Vec<rec::Pool>, bool, Instant)> = VecDeque::new();
    b.receipts = feed.is_some();
    let realized_path = a.get("--realized").map(str::to_string);
    let mut realized_at: Option<std::time::SystemTime> = None;
    let (mut watched, mut watch_at) = ((0u64, 0u64), Instant::now() - Duration::from_secs(10));
    loop {
        match ring.poll() {
            Poll::Empty => {
                if looked.elapsed() >= Duration::from_secs(5) {
                    looked = Instant::now();
                    let now = crate::history::inode(ring_path);
                    if now != ino {
                        if let Ok(r) = Reader::open(Path::new(ring_path)) {
                            println!("lp: the ring was set aside: another is at its path, read from its start");
                            (ring, ino) = (r, now);
                            ring.seek_oldest();
                            (boundary, first_whole, pending_block) = (false, None, 0);
                            pending.clear();
                            continue;
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Poll::Lost(k) => {
                lost += k;
                pending.clear();
                (boundary, first_whole, pending_block) = (false, None, 0);
            }
            Poll::Rec(r) => match r.kind {
                rec::POOL => {
                    let Some(p) = rec::Pool::read(r.data) else {
                        // a record that does not read: the block it is of is not whole
                        (first_whole, boundary) = (Some(false), false);
                        continue;
                    };
                    if p.number != pending_block || first_whole.is_none() {
                        pending.clear();
                        pending_block = p.number;
                        first_whole = Some(boundary && first_whole != Some(false));
                    }
                    pending.push(p);
                }
                rec::START => {
                    pending.clear();
                    (boundary, first_whole, pending_block, describe_again) = (true, None, 0, true);
                }
                rec::BLOCK => {
                    let Some(blk) = rec::Block::read(r.data) else {
                        (boundary, first_whole, pending_block) = (false, None, 0);
                        pending.clear();
                        continue;
                    };
                    let (mine, whole) = if pending_block == blk.number && first_whole.is_some() { (std::mem::take(&mut pending), first_whole == Some(true)) } else { (Vec::new(), boundary && first_whole.is_none()) };
                    pending.clear();
                    (boundary, first_whole, pending_block) = (true, None, 0);
                    if blk.chain != chain {
                        continue;
                    }
                    queue.push_back((blk, mine, whole, Instant::now()));
                }
                _ => {}
            },
        }
        // the blocks waiting, in order: each once its swaps are had (or will not be, or were waited for long enough);
        // one that changed no pool, or is not to be credited, at once
        if let Some(f) = feed.as_mut() {
            // the pools read: named anew whenever the reader's pools are others (a pool for another of the same count)
            // -- looked at once a second (the ring's backlog is read a record a turn)
            if watch_at.elapsed() >= Duration::from_secs(1) {
                watch_at = Instant::now();
                let ids = b.infos.keys().fold((b.infos.len() as u64, 0u64), |(n, x), k| (n, x ^ crate::lp::fingerprint(k)));
                if ids != watched {
                    f.watch_all(b.infos.values().map(|i| (i.key.as_str(), i.v4, i.holder, i.id)));
                    watched = ids;
                }
            }
            f.pump();
        }
        while let Some((blk, mine, whole, at)) = queue.front() {
            // (a block's receipts are its own: only a block whose records begin at its parent is credited by them --
            // not a stretch of blocks, nor a turn of the chain)
            let child = blk.base_number.checked_add(1) == Some(blk.number) && blk.base_hash == blk.parent && (blk.base_number, blk.base_hash) == (b.block, b.hash);
            let swaps = match feed.as_mut() {
                Some(f) if !mine.is_empty() && *whole && child => match f.said(blk.number, blk.hash) {
                    Said::Whole(m) => Some(m),
                    Said::Gone => None,
                    Said::Wait if at.elapsed() >= RECEIPTS_WAIT => None,
                    Said::Wait => break,
                },
                _ => None,
            };
            let Some((blk, mine, whole, _)) = queue.pop_front() else { break };
            let hour = b.hour;
            on_block(&mut b, &blk, mine, whole, &door, swaps.as_ref());
            if b.hour != hour {
                // an hour ended: the checkpoint first (it holds the hours ended and the days due), then the days'
                // files, then the checkpoint again (nothing due)
                save(&b, &out);
                b.write_days(&out);
                save(&b, &out);
            }
        }
        // a resync the door did not answer: asked again, however quiet the ring
        if b.owed.is_some() && owed_at.elapsed() >= Duration::from_secs(5) {
            owed_at = Instant::now();
            let why = b.owed.clone().unwrap_or_default();
            let hour = b.hour;
            if resync(&mut b, &door, &why) && b.hour != hour {
                save(&b, &out);
                b.write_days(&out);
                save(&b, &out);
            }
        }
        // what each pool is, asked again now and then -- soon after a writer began, until the door says
        if asked.elapsed() >= Duration::from_secs(if describe_again { 5 } else { 600 }) {
            asked = Instant::now();
            if let Ok((_, _, _, pools)) = ask_pools(&door) {
                if !pools.is_empty() {
                    describe_pools(&mut b, pools);
                    describe_again = false;
                }
            }
        }
        if (due || wrote.elapsed() >= board_every) && b.time > 0 {
            (wrote, due) = (Instant::now(), false);
            // what real positions made: read again when its file changed
            if let Some(p) = &realized_path {
                let m = std::fs::metadata(p).and_then(|m| m.modified()).ok();
                if m.is_some() && m != realized_at {
                    match read_realized(p) {
                        Some(r) => {
                            println!("lp: {p}: what real positions made, {} pools", r.len());
                            (b.realized, realized_at) = (r, m);
                        }
                        None => eprintln!("lp: {p}: does not read whole: the last one kept"),
                    }
                }
            }
            save(&b, &out);
            if let Err(e) = put(&board_path, &board(&b, size_usd)) {
                eprintln!("lp: {}: {e}", board_path.display());
            }
            if let Some(s) = &status {
                let line = format!(
                    "{{\"block\":{},\"time\":{},\"pools\":{},\"records\":{},\"begun_again\":{},\"resyncs\":{},\"owed\":{},\"lost\":{lost},\"open_hours\":{},\"covered_h_24\":{},\"pool_blocks_by_swaps\":{},\"pool_blocks_without_swaps\":{},\"waiting_for_receipts\":{},\"at\":{}}}",
                    b.block,
                    b.time,
                    b.infos.len(),
                    b.records,
                    b.begun_again,
                    b.resyncs,
                    b.owed.is_some(),
                    b.open.len(),
                    n(b.cover.range(b.hour.saturating_sub(24 * 3600)..).map(|(_, s)| *s).sum::<f64>() / 3600.0),
                    b.by_swaps,
                    b.without_swaps,
                    queue.len(),
                    shard_base::now_ns() / 1_000_000_000
                );
                let _ = put(Path::new(s), &line);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn last(block: u64, time: u64, root: f64, fg1: u128, liquidity: u128) -> Last {
        // the root as Q64.96
        let q = (root * 2f64.powi(96)) as u128;
        let mut sqrt = [0u8; 20];
        sqrt[4..].copy_from_slice(&q.to_be_bytes());
        let mut g1 = [0u8; 32];
        g1[16..].copy_from_slice(&fg1.to_be_bytes());
        Last { block, time, sqrt, tick: 0, liquidity, fg0: [0; 32], fg1: g1, lp_fee: 100, protocol_fee: 0 }
    }

    fn info(key: &str) -> Info {
        Info { key: key.into(), name: "p".into(), v4: false, holder: [1; 20], id: [0; 32], fee: 100, spacing: Some(1), t0: None, t1: None, proved: true }
    }

    fn book(key: &str) -> Book {
        let mut b = Book { chain: 1, ..Default::default() };
        b.infos.insert(key.into(), info(key));
        b
    }

    /// A swap that pushes the price far through a range holding almost nothing and another that brings it back: the
    /// counters leap, and a position at the price is paid only the part of the two moves inside it.
    #[test]
    fn a_position_is_paid_the_part_of_each_swap_inside_it() {
        let (key, t) = ("0xpool", 1_797_400_800u64);
        let mut b = book(key);
        b.hour = t;
        b.take(key, last(10, t + 12, 1.0, 0, 1000), true, 0, None);
        // the fee 0.01% (no protocol part): a unit of liquidity keeps 1e-4 / (1 - 1e-4) of the net amount in
        let k = 1e-4 / (1.0 - 1e-4);
        // the root of the price up to 1.2 (token1 in), then back to 1.0 (token0 in); the counters say both legs
        let (up, down) = (0.2 * k, (1.0 - 1.0 / 1.2) * k);
        let g1 = (up * 2f64.powi(128)) as u128;
        let mut next = last(11, t + 24, 1.0, g1, 1000);
        let mut g0 = [0u8; 32];
        g0[16..].copy_from_slice(&((down * 2f64.powi(128)) as u128).to_be_bytes());
        next.fg0 = g0;
        let sqrt = |root: f64| {
            let mut s = [0u8; 20];
            s[4..].copy_from_slice(&((root * 2f64.powi(96)) as u128).to_be_bytes());
            s
        };
        let l = 1000.0;
        let swaps = [
            Swap { sqrt: sqrt(1.2), fee: None, a0: -1, a1: (l * 0.2 / (1.0 - 1e-4)) as i128 },
            Swap { sqrt: sqrt(1.0), fee: None, a0: (l * (1.0 - 1.0 / 1.2) / (1.0 - 1e-4)) as i128, a1: -1 },
        ];
        b.take(key, next, true, 0, Some((&swaps, (false, false))));
        let h = b.open.get(key).unwrap().clone();
        assert_eq!(b.by_swaps, 1);
        // the 1 bp position: up to its edge (token1) and back (token0, valued where it was paid), nothing of the rest
        let edge = 1.0001f64.sqrt();
        let want = 2.0 * (edge - 1.0) * k / worth(1.0, 1.0);
        assert!((h.bands[0].fee - want).abs() < want * 1e-6, "{} {want}", h.bands[0].fee);
        // the old way (the counters' growth over its worth) would have said thousands of times more
        let counters = (up + down) / worth(1.0, 1.0);
        assert!(counters > 1000.0 * want);
        // the 500 bp position: its own width both ways; the whole range: the counters' growth
        let r = 1.05f64.sqrt();
        let want500 = 2.0 * (r - 1.0) * k / worth(1.0, 500.0);
        assert!((h.bands[6].fee - want500).abs() < want500 * 1e-6, "{} {want500}", h.bands[6].fee);
        assert!((h.bands[NB - 1].fee - (up + down) / worth(1.0, 0.0)).abs() < 1e-12);
        // the pool's fees and volume: each swap's amount in, its liquidity's part of it
        assert!((h.vol1 - l * 0.2 / (1.0 - 1e-4)).abs() < 1.0 && (h.fees1 - h.vol1 * 1e-4).abs() < 1e-9);
        assert!((h.vol0 - l * (1.0 - 1.0 / 1.2) / (1.0 - 1e-4)).abs() < 1.0);
        // receipts that name no swap of a pool whose price moved: as if the swaps were not had
        let mut moved = last(12, t + 36, 1.0001, g1 * 2, 1000);
        moved.fg0 = g0;
        b.take(key, moved, true, 0, Some((&[], (false, false))));
        assert_eq!((b.by_swaps, b.without_swaps), (1, 1));
    }

    /// The mirror (down 20% and back up), a swap that paid nothing in, and a donation: no growth is taken for a
    /// donation unless the receipts say one was made.
    #[test]
    fn down_and_back_and_what_no_swap_paid() {
        let (key, t) = ("0xpool", 1_797_400_800u64);
        let k = 1e-4 / (1.0 - 1e-4);
        let sqrt = |root: f64| {
            let mut s = [0u8; 20];
            s[4..].copy_from_slice(&((root * 2f64.powi(96)) as u128).to_be_bytes());
            s
        };
        let counters = |down: f64, up: f64, block: u64, at: u64| {
            let mut x = last(block, at, 1.0, (up * 2f64.powi(128)) as u128, 1000);
            let mut g0 = [0u8; 32];
            g0[16..].copy_from_slice(&((down * 2f64.powi(128)) as u128).to_be_bytes());
            x.fg0 = g0;
            x
        };
        let (down, up) = ((1.0 / 0.8 - 1.0) * k, 0.2 * k);
        // (nothing in: the price moved through liquidity nobody had -- the counters did not grow there, and the band
        // at the price is paid nothing of it)
        let with_empty = [Swap { sqrt: sqrt(0.8), fee: None, a0: 250, a1: -1 }, Swap { sqrt: sqrt(0.7), fee: None, a0: 0, a1: 0 }, Swap { sqrt: sqrt(1.0), fee: None, a0: -1, a1: 300 }];
        let plain = [Swap { sqrt: sqrt(0.8), fee: None, a0: 250, a1: -1 }, Swap { sqrt: sqrt(1.0), fee: None, a0: -1, a1: 300 }];
        // growth beyond the swaps' (5e-6 of token1 a unit): taken only where the receipts say a donation was made.
        // (Where a swap's move crosses a range nobody holds, the path says more than the counters: what no swap paid
        // is then said less, never more)
        // (a donation in token0 alone does not let token1's growth through)
        for (swaps, paid, extra, credited) in [(&with_empty[..], (false, false), 0.0, 0.0), (&plain[..], (false, false), 5e-6, 0.0), (&plain[..], (true, false), 5e-6, 0.0), (&plain[..], (false, true), 5e-6, 5e-6)] {
            let mut b = book(key);
            b.hour = t;
            b.take(key, last(10, t + 12, 1.0, 0, 1000), true, 0, None);
            b.take(key, counters(down, up + extra, 11, t + 24), true, 0, Some((swaps, paid)));
            let h = b.open.get(key).unwrap().clone();
            let edge = 1.0001f64.sqrt();
            // down to its lower edge (token0, valued where paid) and back up (token1); nothing of the rest
            let want = 2.0 * (1.0 - 1.0 / edge) * k / worth(1.0, 1.0) + credited / worth(1.0, 1.0);
            assert!((h.bands[0].fee - want).abs() < want * 1e-5, "paid {paid:?} extra {extra}: {} {want}", h.bands[0].fee);
        }
    }

    #[test]
    fn a_pools_growth_is_its_hours_and_a_position_out_of_range_is_moved() {
        let (key, t) = ("0xpool", 1_797_400_800u64); // an hour's start
        let mut b = book(key);
        b.hour = t;
        b.take(key, last(10, t + 12, 1.0, 0, 1000), true, 0, None);
        assert_eq!(b.born.get(key), Some(&(t + 12)));
        // a counter's growth of 2^128 * 1e-6: a unit of liquidity earned 1e-6 of token1
        let g = (2f64.powi(128) * 1e-6) as u128;
        b.take(key, last(11, t + 24, 1.0, g, 1000), true, 1_000_000_000, None);
        let h = b.open.get(key).unwrap().clone();
        assert_eq!((h.records, h.first_block, h.last_block, h.block_open, h.start), (1, 11, 11, 10, t));
        assert!((h.fee1 - 1e-6).abs() < 1e-15 && (h.fee_value1 - 1e-6).abs() < 1e-15 && h.lvr1 == 0.0);
        assert!((h.fees1 - 1e-3).abs() < 1e-12, "the growth times the liquidity in range before: {}", h.fees1);
        // the volume it stands for: the fee 0.01%, no protocol part
        assert!((h.vol1 - 1e-3 / 1e-4).abs() < 1e-6);
        // every position in range took it: over the value of a unit of its liquidity
        let full = h.bands[NB - 1];
        assert!((full.fee - 1e-6 / 2.0).abs() < 1e-15 && full.inside == 1 && full.moves == 0);
        // a narrow position: without the block's swaps, only the move from its first price to its last counts -- none
        // here (growth with no move: paid where, the counters cannot say)
        assert!(h.bands[0].fee == 0.0 && h.bands[0].inside == 1);
        // the price moves 3 bp up: the 1 bp position leaves its range and is moved -- its gas at this block's base fee,
        // its swap (token1 paid in) at the pool's fee
        b.take(key, last(12, t + 36, 1.0003f64.sqrt(), g, 1000), true, 2_000_000_000, None);
        let h = b.open.get(key).unwrap().clone();
        assert_eq!((h.bands[0].moves, h.bands[1].moves, h.bands[1].inside), (1, 0, 2));
        assert!((h.bands[0].gas_eth - GAS_PER_MOVE * (2e9 + TIP_WEI) / 1e18).abs() < 1e-15 && (h.bands[0].swap - 0.5 * 100e-6).abs() < 1e-15);
        let dln = 1.0003f64.ln();
        assert!((h.lvr1 - 1.0003f64.powf(0.25) * dln * dln / 4.0).abs() < 1e-18 && h.bands[1].lvr > 0.0);
        // the 1 bp position bore the loss of the move up to its edge; its fee for the block, the counters' growth at the
        // most (none: the test's counters stood still)
        let edge = 1.0001f64.sqrt();
        let want = edge.sqrt() * 1.0001f64.ln().powi(2) / 4.0 / worth(1.0, 1.0);
        assert!((h.bands[0].lvr - want).abs() < 1e-15 && h.bands[0].fee == 0.0, "{} {want}", h.bands[0].lvr);
        // a listing that says a pool again as it was is no activity; its fees' settings alone changed are said in its hour
        let mut fee_only = last(13, t + 48, 1.0003f64.sqrt(), g, 1000);
        fee_only.protocol_fee = 0x44;
        b.take(key, fee_only, true, 0, None);
        assert_eq!((b.open.get(key).unwrap().records, b.open.get(key).unwrap().protocol_fee), (2, 0x44));
        // older words than those held are passed over
        b.take(key, last(12, t + 36, 2.0, 0, 1), true, 0, None);
        assert_eq!(b.last.get(key).unwrap().block, 13);
        // the chain took a block back: the counter falls, and what it had added is taken back
        b.take(key, last(14, t + 60, 1.0003f64.sqrt(), g / 2, 1000), true, 0, None);
        b.take(key, last(15, t + 72, 1.0003f64.sqrt(), g, 1000), true, 0, None);
        assert!((b.open.get(key).unwrap().fee1 - 1e-6).abs() < 1e-15, "the counters' own difference: {}", b.open.get(key).unwrap().fee1);
        // not credited (a stretch too long): begun from, nothing taken, said
        b.take(key, last(16, t + 2000, 1.0, g * 5, 1000), false, 0, None);
        assert!((b.open.get(key).unwrap().fee1 - 1e-6).abs() < 1e-15 && b.begun_again == 1 && b.rebased.get(key) == Some(&(t + 2000)));
        // a row is written and read back as it was
        let h = b.open.get(key).unwrap().clone();
        let row = h.row(key);
        assert_eq!(Hour::read(&row), Some((key.to_string(), h.clone())));
        assert_eq!(Hour::head().split('\t').count(), row.split('\t').count());
        // an older row (five columns a width) is read, its swaps' cost none
        let old: Vec<&str> = row.split('\t').collect();
        let mut five: Vec<&str> = old[..Hour::FIXED].to_vec();
        for i in 0..NB {
            five.extend_from_slice(&old[Hour::FIXED + 6 * i..Hour::FIXED + 6 * i + 5]);
        }
        assert_eq!(Hour::read(&five.join("\t")).map(|(_, h)| h.bands[0].swap), Some(0.0));
        // the hour ends: kept, its day's file written whole (rows already there kept, ours put over them)
        let dir = std::env::temp_dir().join(format!("evm-shard-lp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("hours")).unwrap();
        let mut other = Hour::open(t - 3600, &last(1, t - 3600, 1.0, 0, 1));
        other.records = 3;
        std::fs::write(dir.join("hours").join(format!("{}.tsv", day_of(t))), format!("{}\n{}\nsomething else\n", Hour::head(), other.row("0xother"))).unwrap();
        b.covered(60);
        b.ended(t + 3600);
        save(&b, &dir);
        b.write_days(&dir);
        b.dirty.insert(day_of(t));
        b.write_days(&dir);
        let text = std::fs::read_to_string(dir.join("hours").join(format!("{}.tsv", day_of(t)))).unwrap();
        assert_eq!(text.lines().count(), 4, "{text}");
        assert!(text.contains("0xother") && text.contains("something else"));
        let cover = std::fs::read_to_string(dir.join("hours").join(format!("{}.cover.tsv", day_of(t)))).unwrap();
        assert_eq!(cover.lines().nth(1), Some(format!("{t}\t60").as_str()));
        assert!(b.open.is_empty() && b.closed.get(key).unwrap().len() == 1);
        // the checkpoint read back whole; one cut short, of another chain, with a counter cut short or an hour twice, not
        (b.block, b.hash, b.time, b.since) = (16, [7; 32], t + 2000, t);
        save(&b, &dir);
        let again = load(&dir, 1).unwrap();
        assert_eq!((again.last.get(key), again.centers.get(key), again.closed.get(key).map(|q| q.len()), again.cover.get(&t), again.born.get(key)), (b.last.get(key), b.centers.get(key), Some(1), Some(&60.0), b.born.get(key)));
        assert!(load(&dir, 5).is_none());
        let text = std::fs::read_to_string(dir.join("state.tsv")).unwrap();
        std::fs::write(dir.join("state.tsv"), &text[..text.len() - 3]).unwrap();
        assert!(load(&dir, 1).is_none());
        let fg = hex(&b.last.get(key).unwrap().fg1);
        std::fs::write(dir.join("state.tsv"), text.replace(&fg, "")).unwrap();
        assert!(load(&dir, 1).is_none());
        let r = text.lines().find(|l| l.starts_with("R\t")).unwrap();
        std::fs::write(dir.join("state.tsv"), text.replace("E\n", &format!("{r}\nE\n"))).unwrap();
        assert!(load(&dir, 1).is_none());
        std::fs::write(dir.join("state.tsv"), "B\t1\nH\nE\n").unwrap();
        assert!(load(&dir, 1).is_none());
        // with no checkpoint the day's files are read back, each hour once
        let mut fresh = Book::default();
        load_hours(&mut fresh, &dir, t + 3600);
        load_hours(&mut fresh, &dir, t + 3600);
        assert_eq!((fresh.closed.get(key).map(|q| q.len()), fresh.closed.get("0xother").map(|q| q.len()), fresh.cover.get(&t)), (Some(1), Some(1), Some(&60.0)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_block_is_taken_where_it_starts_from_the_readers_state() {
        let (key, t) = ("0x0101010101010101010101010101010101010101", 1_797_400_800u64);
        let mut b = book(key);
        (b.block, b.hash, b.time, b.hour, b.since) = (100, [1; 32], t + 10, t, t);
        b.last.insert(key.into(), last(90, t, 1.0, 0, 1000));
        b.born.insert(key.into(), t);
        let pool = |holder: u8, fg1: u128, flags: u32| rec::Pool { number: 0, holder: [holder; 20], id: [0; 32], flags, sqrt_price: last(0, 0, 1.0, 0, 0).sqrt, tick: 0, liquidity: 1000, fee_growth0: [0; 32], fee_growth1: last(0, 0, 1.0, fg1, 0).fg1, lp_fee: 100, protocol_fee: 0 };
        let blk = |n: u64, base: u64, base_hash: [u8; 32], time: u64| rec::Block { chain: 1, number: n, time, hash: [n as u8; 32], parent: base_hash, state_root: [0; 32], flags: 0, changed: 1, base_number: base, base_hash, base_fee: 3 };
        // from the reader's state, whole: taken, and the 12 seconds covered
        on_block(&mut b, &blk(101, 100, [1; 32], t + 22), vec![pool(1, 1 << 100, 0)], true, "127.0.0.1:1", None);
        assert_eq!((b.block, b.records, b.cover.get(&t).copied(), b.base_fee), (101, 1, Some(12.0), 3));
        // a block whose records may not all have been read, the door not answering: nothing taken, the resync owed
        on_block(&mut b, &blk(102, 101, [101; 32], t + 34), vec![pool(1, 1 << 101, 0)], false, "127.0.0.1:1", None);
        assert_eq!((b.block, b.records, b.owed.is_some()), (101, 1, true));
        b.owed = None;
        // an older block: passed over
        on_block(&mut b, &blk(99, 98, [98; 32], t), vec![pool(1, 1, 0)], true, "127.0.0.1:1", None);
        assert_eq!(b.block, 101);
        // after a long stretch the node's next block, whole: its pools begun from, the stretch not covered
        on_block(&mut b, &blk(160, 101, [101; 32], t + 22 + 720), vec![pool(1, 1 << 102, 0)], true, "127.0.0.1:1", None);
        assert_eq!((b.block, b.records, b.begun_again, b.cover.values().sum::<f64>()), (160, 1, 1, 12.0));
        // a writer's listing of every pool: one it does not hold is let go, one new to the reader is begun from
        on_block(&mut b, &blk(161, 160, [160; 32], t + 22 + 732), vec![pool(2, 5, rec::POOL_ALL)], true, "127.0.0.1:1", None);
        let other = format!("0x{}", hex(&[2u8; 20]));
        assert!(!b.last.contains_key(key) && b.last.contains_key(&other) && b.infos.get(&other).is_some_and(|i| !i.proved));
        assert_eq!(b.born.get(&other), Some(&(t + 22 + 732)));
    }

    #[test]
    fn what_real_positions_made_is_read_whole_or_not_at_all() {
        assert!(json_whole("{\"a\":[1,{\"b\":\"x}]\\\"\"}]}") && !json_whole("{\"a\":[1,2}") && !json_whole("{\"a\":\"}") && !json_whole("[1]"));
        let d = std::env::temp_dir().join(format!("evm-shard-realized-{}", std::process::id()));
        std::fs::write(&d, "{\"at\":1,\"pools\":[{\"key\":\"0xAB\",\"by_width\":{\"<=150\":{\"net_bp_day\":3.5}}},{\"key\":\"0xcd\",\"by_width\":{}}]}").unwrap();
        let r = read_realized(d.to_str().unwrap()).unwrap();
        assert_eq!((r.len(), r.get("0xab").map(|x| x.contains("3.5"))), (2, Some(true)));
        std::fs::write(&d, "{\"at\":1,\"pools\":[{\"key\":\"0xab\"").unwrap();
        assert!(read_realized(d.to_str().unwrap()).is_none());
        let _ = std::fs::remove_file(&d);
    }

    #[test]
    fn a_pools_day_is_scaled_by_the_time_it_was_followed() {
        let (key, t) = ("0xpool", 1_797_400_800u64);
        let mut b = book(key);
        (b.hour, b.time) = (t + 23 * 3600, t + 23 * 3600 + 1800);
        // the chain followed for 23.5 hours; the pool there for the last half hour of it
        for h in 0..23 {
            b.cover.insert(t + h * 3600, 3600.0);
        }
        b.cover.insert(t + 23 * 3600, 1800.0);
        b.born.insert(key.into(), t + 23 * 3600);
        assert_eq!(b.followed(key, t), 1800.0);
        b.born.insert(key.into(), t + 22 * 3600 + 1800);
        assert_eq!(b.followed(key, t), 3600.0);
        assert_eq!(b.followed("0xnone", t), 23.0 * 3600.0 + 1800.0);
        // a reader begun at 38 minutes past: the hour's 22 minutes covered are all its pools' (seen first then)
        let mut b = book(key);
        (b.hour, b.time) = (t + 3600, t + 3600 + 600);
        b.cover.insert(t, 1320.0);
        b.cover.insert(t + 3600, 600.0);
        b.born.insert(key.into(), t + 2280);
        assert_eq!(b.followed(key, t), 1920.0);
        // a pool first seen 10 minutes after that: the hour's last 12 minutes are its own
        b.born.insert(key.into(), t + 2880);
        assert_eq!(b.followed(key, t), 720.0 + 600.0);
    }

    #[test]
    fn widths_rates_days_text_and_dollars() {
        // a unit of liquidity over the whole range is worth 2 roots; a 100 bp position about a hundredth of that
        assert_eq!(worth(2.0, 0.0), 4.0);
        assert!((worth(1.0, 100.0) - 2.0 * (1.0 - 1.0 / 1.01f64.sqrt())).abs() < 1e-15);
        assert!(within(1.0004, 1.0, 10.0) && !within(1.0006, 1.0, 10.0) && within(1e9, 1.0, 0.0));
        assert!(feasible(1.0, Some(1)) && !feasible(1.0, Some(10)) && feasible(5.0, Some(10)) && feasible(0.0, Some(200)) && !feasible(1.0, None) && feasible(0.0, None));
        // v3 at 0.05% with feeProtocol 0x44: the liquidity keeps three quarters; v4 at 0.05% with 0.0125% the protocol's:
        // the swap pays 625 millionths and the liquidity keeps its 500
        assert!((kept_rate(500, 0x44, false, true) - 0.000375).abs() < 1e-12 && (kept_rate(500, 0x40, false, true) - 0.0005).abs() < 1e-12);
        assert!((kept_rate(500, 0x07d07d, true, false) - 0.0005).abs() < 1e-12);
        let mut l = last(1, 1, 1.0, 0, 1);
        (l.lp_fee, l.protocol_fee) = (3000, 1000);
        assert!((l.swap_rate(true, true) - 0.003997).abs() < 1e-12 && (l.swap_rate(true, false) - 0.003).abs() < 1e-12 && (l.swap_rate(false, true) - 0.003).abs() < 1e-12);
        assert_eq!((day_of(0), day_of(1_797_455_567), day_of(951_782_400)), ("1970-01-01".to_string(), "2026-12-16".to_string(), "2000-02-29".to_string()));
        assert_eq!((text_of("\"a\\\"b\\\\c\\u0041\\b\\f\\ud83d\\ude00\""), quoted("a\"b\\c\n")), ("a\"b\\cA\u{8}\u{c}😀".to_string(), "\"a\\\"b\\\\c\\u000a\"".to_string()));
        let mut one = [0u8; 32];
        one[15] = 1;
        assert_eq!((n(f64::INFINITY), n(f64::NAN), n(-0.0), growth(&[0; 32], &one)), ("null".to_string(), "null".to_string(), "0.000000e0".to_string(), -1.0));
        // dollars: USDC is one; WETH from a USDC/WETH pool (token0 USDC, 6 decimals; token1 WETH, 18): 3,000 USDC an
        // ETH is 1/3000 ETH a USDC, raw 10^12/3000 WETH-wei a USDC unit -- only from a pool whose tokens are proved
        let mut b = Book::default();
        let (usdc, weth): ([u8; 20], [u8; 20]) = (unhex(USDC).unwrap(), unhex(WETH).unwrap());
        let tokens = (Some(Tok { symbol: "USDC".into(), address: usdc, decimals: 6, peg: "USD".into() }), Some(Tok { symbol: "WETH".into(), address: weth, decimals: 18, peg: "ETH".into() }));
        b.infos.insert("p".into(), Info { key: "p".into(), name: "p".into(), v4: false, holder: [1; 20], id: [0; 32], fee: 500, spacing: Some(10), t0: tokens.0.clone(), t1: tokens.1.clone(), proved: false });
        b.last.insert("p".into(), last(1, 1, (1e12f64 / 3000.0).sqrt(), 0, 1u128 << 70));
        assert!(!dollars(&b).contains_key(&weth));
        b.infos.get_mut("p").unwrap().proved = true;
        let px = dollars(&b);
        assert!((px[&weth] - 3000.0).abs() < 1e-6, "{px:?}");
        // a board of a pool that never moved says no pool; its numbers are JSON's
        b.time = 1;
        let text = board(&b, 1000.0);
        assert!(text.contains("\"pools\":[]") && text.contains("\"eth_usd\":3.000000e3") && text.contains("\"base_fee_gwei\":null"), "{text}");
        // a pool whose liquidity in range is little beside the size: the position is paid its share, not the rate
        let (t, root) = (1_797_400_800u64, (1e12f64 / 3000.0).sqrt());
        (b.hour, b.time) = (t, t + 1800);
        b.cover.insert(t, 1800.0);
        b.born.insert("p".into(), t);
        let mut h = Hour::open(t, &last(1, t, root, 0, 1));
        (h.records, h.bands[NB - 1].fee, h.bands[NB - 1].inside) = (1, 1e-3, 1);
        b.open.insert("p".into(), h);
        let share_of = |b: &Book| {
            let text = board(b, 1000.0);
            let at = text.find("\"half_width_bp\":\"full\"").unwrap();
            let rest = &text[at..];
            let s = &rest[rest.find("\"share\":").unwrap() + 8..];
            s[..s.find(',').unwrap()].parse::<f64>().unwrap()
        };
        // 2^70 units of liquidity at 3,000 USDC an ETH: a $1,000 position is a small part of it
        assert!(share_of(&b) < 1e-3, "{}", share_of(&b));
        b.last.get_mut("p").unwrap().liquidity = 1_000;
        assert!(share_of(&b) > 0.999, "{}", share_of(&b));
    }
}
