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
//!   the block's base fee and 0.1 gwei more. Dollars: the pools' own prices (USDC is a dollar; every other token is
//!   priced through its deepest pool with a token already priced).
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
use crate::uni::{root_price, sub, x128};
use shard_base::rec::shard as rec;
use shard_base::ring::{Poll, Reader};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

/// The half-widths of the positions weighed, in basis points (0: the whole range).
const BANDS: [f64; 8] = [1.0, 5.0, 10.0, 25.0, 50.0, 100.0, 500.0, 0.0];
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
        let p = (if zero_for_one { protocol_fee & 0xfff } else { protocol_fee >> 12 }) as f64 / 1e6;
        fee * (1.0 - p)
    } else {
        let n = if zero_for_one { protocol_fee % 16 } else { protocol_fee >> 4 };
        if n == 0 {
            fee
        } else {
            fee * (1.0 - 1.0 / n as f64)
        }
    }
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
            let _ = write!(h, "\tfee_{w}\tlvr_{w}\tinside_{w}\tmoves_{w}\tgas_eth_{w}");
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
            let _ = write!(o, "\t{:e}\t{:e}\t{}\t{}\t{:e}", b.fee, b.lvr, b.inside, b.moves, b.gas_eth);
        }
        o
    }

    /// A row read back: the hour and its pool's key.
    fn read(line: &str) -> Option<(String, Hour)> {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != Hour::FIXED + 5 * NB {
            return None;
        }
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
            fg0_open: w32(f[23])?,
            fg1_open: w32(f[24])?,
            block_close: n(25)?,
            fg0_close: w32(f[26])?,
            fg1_close: w32(f[27])?,
            bands: [Band::default(); NB],
        };
        for (i, b) in h.bands.iter_mut().enumerate() {
            let at = Hour::FIXED + 5 * i;
            *b = Band { fee: x(at)?, lvr: x(at + 1)?, inside: f[at + 2].parse().ok()?, moves: f[at + 3].parse().ok()?, gas_eth: x(at + 4)? };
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
/// the narrowest position is one spacing wide).
fn feasible(bp: f64, spacing: Option<i32>) -> bool {
    bp == 0.0 || spacing.is_none_or(|s| 2.0 * bp >= s as f64)
}

fn hour_of(t: u64) -> u64 {
    t - t % 3600
}

/// Everything the reader keeps.
#[derive(Default)]
struct Book {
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
    /// positions did, into its hour -- or, not `credit`ed, begun from.
    fn take(&mut self, key: &str, new: Last, credit: bool, base_fee: u64) {
        let Some(last) = self.last.get(key).cloned() else {
            self.centers.insert(key.to_string(), [new.root(); NB]);
            self.last.insert(key.to_string(), new);
            return;
        };
        if new.same(&last) {
            self.last.insert(key.to_string(), new);
            return;
        }
        let (r0, r1) = (last.root(), new.root());
        if !credit || r0 <= 0.0 || r1 <= 0.0 {
            self.begun_again += 1;
            self.centers.insert(key.to_string(), [r1; NB]);
            self.last.insert(key.to_string(), new);
            return;
        }
        self.records += 1;
        let info = self.infos.get(key);
        let (spacing, v4) = (info.and_then(|i| i.spacing), info.is_some_and(|i| i.v4));
        let h = self.open.entry(key.to_string()).or_insert_with(|| Hour::open(hour_of(new.time), &last));
        let (f0, f1) = (growth(&new.fg0, &last.fg0), growth(&new.fg1, &last.fg1));
        let mid = (r0 * r1).sqrt();
        let value1 = f1 + f0 * r0 * r1;
        let dln = 2.0 * (r1 / r0).ln();
        let lvr1 = mid * dln * dln / 4.0;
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
        h.lp_fee = new.lp_fee;
        h.protocol_fee = new.protocol_fee;
        (h.block_close, h.fg0_close, h.fg1_close) = (new.block, new.fg0, new.fg1);
        // each position: in range across the block, it took the fees and bore the loss; out of it, moved to the price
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
            if within(r0, c, *bp) && within(r1, c, *bp) {
                let v = worth(c, *bp);
                b.fee += value1 / v;
                b.lvr += lvr1 / v;
                b.inside += 1;
            } else {
                b.moves += 1;
                b.gas_eth += gas_eth;
                centers[i] = r1;
            }
        }
        self.last.insert(key.to_string(), new);
    }

    /// The chain's time from `from` to `to` followed: covered, in the hours it falls in.
    fn covered(&mut self, from: u64, to: u64) {
        let mut t = from;
        while t < to {
            let end = (hour_of(t) + 3600).min(to);
            *self.cover.entry(hour_of(t)).or_default() += (end - t) as f64;
            t = end;
        }
        while self.cover.len() as u64 > KEEP_HOURS + 1 {
            self.cover.pop_first();
        }
    }

    /// The hour every state from now on is of has begun: the hours before it end, and their days' files are due.
    fn ended(&mut self, start: u64) {
        for (key, h) in self.open.drain() {
            self.dirty.insert(day_of(h.start));
            let q = self.closed.entry(key).or_default();
            q.retain(|x| x.start != h.start);
            q.push_back(h);
        }
        let oldest = start.saturating_sub(KEEP_HOURS * 3600);
        for q in self.closed.values_mut() {
            while q.front().is_some_and(|h| h.start < oldest) {
                q.pop_front();
            }
        }
        self.closed.retain(|_, q| !q.is_empty());
        self.hour = start;
    }

    /// The days' files due, written whole from the hours kept (each its rows, then the time its hours covered).
    fn write_days(&mut self, out: &Path) {
        let dir = out.join("hours");
        let _ = std::fs::create_dir_all(&dir);
        for day in std::mem::take(&mut self.dirty) {
            let mut rows: Vec<(u64, &String, &Hour)> = self.closed.iter().flat_map(|(k, q)| q.iter().filter(|h| day_of(h.start) == day).map(move |h| (h.start, k, h))).collect();
            rows.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
            let mut text = Hour::head() + "\n";
            for (_, k, h) in rows {
                text.push_str(&h.row(k));
                text.push('\n');
            }
            let mut cover = String::from("hour\tseconds\n");
            for (h, s) in self.cover.iter().filter(|(h, _)| day_of(**h) == day && **h < self.hour) {
                let _ = writeln!(cover, "{h}\t{s}");
            }
            let wrote = put(&dir.join(format!("{day}.tsv")), &text).and_then(|_| put(&dir.join(format!("{day}.cover.tsv")), &cover));
            if let Err(e) = wrote {
                eprintln!("lp: the hours of {day}: {e}: written again at the next hour's end");
                self.dirty.insert(day);
            }
        }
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

/// A JSON string's text (its escapes undone).
fn text_of(v: &str) -> String {
    let s = v.trim();
    let s = s.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(s);
    let (mut o, mut it) = (String::with_capacity(s.len()), s.chars());
    while let Some(c) = it.next() {
        if c != '\\' {
            o.push(c);
            continue;
        }
        match it.next() {
            Some('n') => o.push('\n'),
            Some('t') => o.push('\t'),
            Some('r') => o.push('\r'),
            Some('u') => {
                let h: String = it.by_ref().take(4).collect();
                o.push(u32::from_str_radix(&h, 16).ok().and_then(char::from_u32).unwrap_or('\u{fffd}'));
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

/// The pools of the door now: kept, as the door names them (a pool it no longer names is let go; one new to it is
/// begun from its words there); the words of those held are left to the ring.
fn name_pools(b: &mut Book, pools: Vec<(Info, Last)>) {
    let named: std::collections::HashSet<String> = pools.iter().map(|(i, _)| i.key.clone()).collect();
    b.infos.retain(|k, _| named.contains(k));
    b.last.retain(|k, _| named.contains(k));
    b.centers.retain(|k, _| named.contains(k));
    for (info, last) in pools {
        if !b.last.contains_key(&info.key) {
            b.centers.insert(info.key.clone(), [last.root(); NB]);
            b.last.insert(info.key.clone(), last);
        }
        b.infos.insert(info.key.clone(), info);
    }
}

/// The reader brought to the door's state: every pool's words as the door says them now -- what each grew by since
/// the reader's state taken, where that was under ten minutes before. False: the door did not answer.
fn resync(b: &mut Book, door: &str, why: &str) -> bool {
    let (block, hash, time, pools) = match ask_pools(door) {
        Ok(x) if !x.3.is_empty() => x,
        Ok(_) => return false,
        Err(e) => {
            eprintln!("lp: {why}: the door did not say the pools ({e}): asked again at the next block");
            return false;
        }
    };
    if b.block != 0 && (block < b.block || time < b.time) {
        return true; // the door is not past the reader: nothing to bring
    }
    let short = b.time != 0 && time - b.time < LONG_GAP_S;
    println!("lp: {why}: brought to the door's block {block} ({}), the words since block {} {}", crate::hex::short(&hash), b.block, if short { "taken" } else { "begun from (too long ago to tell when they were earned)" });
    if b.hour != 0 && hour_of(time) > b.hour {
        b.ended(hour_of(time));
    }
    if short {
        b.covered(b.time, time);
    }
    if b.since == 0 {
        b.since = time;
    }
    if b.hour == 0 {
        b.hour = hour_of(time);
    }
    let base_fee = b.base_fee;
    let mut keep: Vec<(Info, Last)> = Vec::new();
    for (info, last) in pools {
        if b.last.contains_key(&info.key) {
            b.take(&info.key, last.clone(), short, base_fee);
        }
        keep.push((info, last));
    }
    name_pools(b, keep);
    (b.block, b.hash, b.time) = (block, hash, time);
    b.resyncs += 1;
    true
}

/// The checkpoint: the reader's state, each pool's last words and positions' centres, the time covered, the hours
/// going on and the hours kept, the days to be written; its last line says it is whole.
fn save(b: &Book, out: &Path) {
    let mut o = format!("B\t{}\t{}\t{}\t{}\t{}\t{}\n", b.block, hex(&b.hash), b.time, b.since, b.hour, b.base_fee);
    for (k, l) in &b.last {
        let _ = writeln!(o, "S\t{k}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}", l.block, l.time, hex(&l.sqrt), l.tick, l.liquidity, hex(&l.fg0), hex(&l.fg1), l.lp_fee, l.protocol_fee);
    }
    for (k, c) in &b.centers {
        let _ = writeln!(o, "C\t{k}\t{}", c.iter().map(|x| format!("{x:e}")).collect::<Vec<_>>().join("\t"));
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

/// The checkpoint read back: None if there is none, or it is not whole (it ends in its `E` line) or a line of it does
/// not read.
fn load(out: &Path) -> Option<Book> {
    let text = std::fs::read_to_string(out.join("state.tsv")).ok()?;
    if !text.ends_with("E\n") {
        eprintln!("lp: {}: not whole (no end line): not taken", out.join("state.tsv").display());
        return None;
    }
    let mut b = Book::default();
    let mut had = false;
    for l in text.lines() {
        let (tag, rest) = l.split_once('\t').unwrap_or((l, ""));
        let f: Vec<&str> = rest.split('\t').collect();
        match tag {
            "B" if f.len() == 6 => {
                let (Some(block), Some(hash), Some(time), Some(since), Some(hour), Some(fee)) = (f[0].parse().ok(), w32(f[1]), f[2].parse().ok(), f[3].parse().ok(), f[4].parse().ok(), f[5].parse().ok()) else { return None };
                (b.block, b.hash, b.time, b.since, b.hour, b.base_fee) = (block, hash, time, since, hour, fee);
                had = block > 0;
            }
            "S" if f.len() == 10 => {
                let last = (|| {
                    Some(Last {
                        block: f[1].parse().ok()?,
                        time: f[2].parse().ok()?,
                        sqrt: unhex(f[3])?,
                        tick: f[4].parse().ok()?,
                        liquidity: f[5].parse().ok()?,
                        fg0: w32(f[6])?,
                        fg1: w32(f[7])?,
                        lp_fee: f[8].parse().ok()?,
                        protocol_fee: f[9].parse().ok()?,
                    })
                })()?;
                b.last.insert(f[0].to_string(), last);
            }
            "C" if f.len() == 1 + NB => {
                let c: Vec<f64> = f[1..].iter().filter_map(|x| x.parse().ok()).collect();
                b.centers.insert(f[0].to_string(), c.try_into().ok()?);
            }
            "V" if f.len() == 2 => {
                b.cover.insert(f[0].parse().ok()?, f[1].parse().ok()?);
            }
            "H" => {
                let (k, h) = Hour::read(rest)?;
                b.open.insert(k, h);
            }
            "R" => {
                let (k, h) = Hour::read(rest)?;
                b.closed.entry(k).or_default().push_back(h);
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
                        b.cover.entry(h).or_insert(s);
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

/// Dollars a whole token, from the pools: USDC is a dollar; every other token priced through its deepest pool with a
/// token already priced.
fn dollars(b: &Book) -> HashMap<[u8; 20], f64> {
    let mut px: HashMap<[u8; 20], f64> = HashMap::from([(unhex(USDC).unwrap(), 1.0)]);
    for _ in 0..6 {
        let mut best: HashMap<[u8; 20], (f64, f64)> = HashMap::new();
        for (k, i) in &b.infos {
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
        let usd_raw = |t: &Option<Tok>| t.as_ref().and_then(|t| px.get(&t.address).map(|p| p / 10f64.powi(t.decimals)));
        let (u0, u1) = (usd_raw(&info.t0), usd_raw(&info.t1));
        let root = l.root();
        let price = match (d0, d1) {
            (Some(a), Some(c)) => root * root * 10f64.powi(a - c),
            _ => f64::NAN,
        };
        let tvl_1pct = u1.map_or(f64::NAN, |u| worth(root, 100.0) * l.liquidity as f64 * u);
        let said = |w: &Window, seconds: f64| -> (String, f64) {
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
                let usd_day = size_usd * (fee - lvr) - gas_usd;
                let label = if *bp == 0.0 { "\"full\"".to_string() } else { format!("{bp}") };
                let one = format!(
                    "{{\"half_width_bp\":{label},\"fee_bp_day\":{},\"lvr_bp_day\":{},\"net_bp_day\":{},\"moves_day\":{},\"gas_usd_day\":{},\"in_range\":{},\"usd_day\":{}}}",
                    n(fee * 1e4),
                    n(lvr * 1e4),
                    n((fee - lvr) * 1e4),
                    n(moves),
                    n(gas_usd),
                    n(in_range),
                    n(usd_day)
                );
                if usd_day.is_finite() && best.as_ref().is_none_or(|(u, _)| usd_day > *u) {
                    best = Some((usd_day, one.clone()));
                }
                bands.push(one);
            }
            let full = &w.bands[NB - 1];
            let (best_usd, best_json) = best.unwrap_or((f64::NEG_INFINITY, "null".to_string()));
            let from = w.from.map_or("null".to_string(), |(blk, f0, f1)| format!("{{\"block\":{blk},\"fee_growth0\":\"0x{}\",\"fee_growth1\":\"0x{}\"}}", hex(&f0), hex(&f1)));
            (
                format!(
                    "{{\"hours\":{},\"changes\":{},\"fees_usd\":{},\"volume_usd\":{},\"fee_full_bp_day\":{},\"lvr_full_bp_day\":{},\"vol_day_pct\":{},\"bands\":[{}],\"best\":{best_json},\"counters_from\":{from}}}",
                    n(seconds / 3600.0),
                    w.records,
                    n(usd(w.fees0, w.fees1) * per_day),
                    n(usd(w.vol0, w.vol1) * per_day),
                    n(full.fee * per_day * 1e4),
                    n(full.lvr * per_day * 1e4),
                    n((w.var * per_day).sqrt() * 100.0),
                    bands.join(",")
                ),
                best_usd,
            )
        };
        let (d24, rank_usd) = said(&window(&day), day_s);
        let (d1h, _) = said(&window(&last_hour), hour_s);
        let tok = |t: &Option<Tok>| t.as_ref().map_or("null".to_string(), |t| format!("{{\"symbol\":{},\"address\":\"0x{}\",\"decimals\":{},\"usd\":{}}}", quoted(&t.symbol), hex(&t.address), t.decimals, n(px.get(&t.address).copied().unwrap_or(f64::NAN))));
        // where the counters lie: a v3 pool's slots 1 and 2, a v4 pool's words one and two after its state's first
        let slots = if info.v4 {
            let s = v4_state(&info.id, 6);
            format!("[\"0x{}\",\"0x{}\"]", hex(&after(&s, 1)), hex(&after(&s, 2)))
        } else {
            "[\"0x1\",\"0x2\"]".to_string()
        };
        let json = format!(
            "{{\"key\":{},\"name\":{},\"v4\":{},\"fee\":{},\"spacing\":{},\"token0\":{},\"token1\":{},\"price\":{},\"tick\":{},\"liquidity\":\"{}\",\"tvl_1pct_usd\":{},\"lp_fee\":{},\"protocol_fee\":{},\"h24\":{d24},\"h1\":{d1h},\"counters\":{{\"holder\":\"0x{}\",\"slots\":{slots},\"block\":{},\"fee_growth0\":\"0x{}\",\"fee_growth1\":\"0x{}\"}}}}",
            quoted(&info.key),
            quoted(&info.name),
            info.v4,
            info.fee,
            info.spacing.map_or("null".to_string(), |s| s.to_string()),
            tok(&info.t0),
            tok(&info.t1),
            n(price),
            l.tick,
            l.liquidity,
            n(tvl_1pct),
            l.lp_fee,
            l.protocol_fee,
            hex(&info.holder),
            l.block,
            hex(&l.fg0),
            hex(&l.fg1)
        );
        rows.push(Row { rank_usd, json });
    }
    rows.sort_by(|a, c| c.rank_usd.partial_cmp(&a.rank_usd).unwrap_or(std::cmp::Ordering::Equal));
    // a token the pools price far from what it is pegged to: its decimals, or the pool it was priced through, are not
    // to be taken at their word
    let mut tokens: BTreeMap<String, &Tok> = BTreeMap::new();
    for i in b.infos.values() {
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
        "{{\"at\":{},\"block\":{},\"hash\":\"0x{}\",\"since\":{},\"window_h\":{},\"hour_h\":{},\"eth_usd\":{},\"btc_usd\":{},\"base_fee_gwei\":{},\"gas_per_move\":{GAS_PER_MOVE},\"move_usd\":{},\"size_usd\":{},\"priced_off_peg\":[{}],\"pools\":[{}]}}",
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
        off.join(","),
        rows.iter().map(|r| r.json.as_str()).collect::<Vec<_>>().join(",")
    )
}

/// A block's POOL record as the pool's words after it.
fn words(p: &rec::Pool, blk: &rec::Block) -> Last {
    Last { block: blk.number, time: blk.time, sqrt: p.sqrt_price, tick: p.tick, liquidity: p.liquidity, fg0: p.fee_growth0, fg1: p.fee_growth1, lp_fee: p.lp_fee, protocol_fee: p.protocol_fee }
}

/// A block read off the ring, its POOL records with it (`whole`: a boundary was read before its first record, so
/// none of them was missed): taken where it starts from the reader's state, else the door asked.
fn on_block(b: &mut Book, blk: &rec::Block, mine: Vec<rec::Pool>, whole: bool, door: &str) {
    if whole && (blk.base_number, blk.base_hash) == (b.block, b.hash) {
        let long = blk.time.saturating_sub(b.time) >= LONG_GAP_S;
        if hour_of(blk.time) > b.hour {
            b.ended(hour_of(blk.time));
        }
        if !long {
            b.covered(b.time, blk.time);
        }
        if blk.base_fee > 0 {
            b.base_fee = blk.base_fee;
        }
        for p in mine {
            let key = key_of(&p.holder, &p.id);
            if !b.infos.contains_key(&key) {
                continue; // a pool the door does not name (yet): taken when it does
            }
            b.take(&key, words(&p, blk), !long, blk.base_fee);
        }
        (b.block, b.hash, b.time) = (blk.number, blk.hash, blk.time);
    } else if blk.number > b.block {
        // a block that does not start from the reader's state (or whose records may not all have been read): the
        // pools' words are the door's
        let why = if whole { format!("block {} starts from block {}, the reader is at block {}", blk.number, blk.base_number, b.block) } else { format!("block {}'s records may not all have been read", blk.number) };
        resync(b, door, &why);
    }
}

pub fn run(a: &Args) {
    let ring_path = a.get("--ring").unwrap_or_else(|| crate::die("--ring PATH: the node's ring"));
    let door = a.get("--rpc").unwrap_or("127.0.0.1:8547").to_string();
    let chain = a.num("--network", 1);
    let out = std::path::PathBuf::from(a.get("--out").unwrap_or_else(|| crate::die("--out DIR: where the hours and the checkpoint are kept")));
    let (size_usd, board_every) = (a.num("--size-usd", 1000) as f64, Duration::from_secs(a.num("--board-every", 60).clamp(1, 86_400)));
    let status = a.get("--status").map(str::to_string);
    // the board where its readers are let read it (cochain's MCP: /dev/shm/evm-shard is open to them; the state is not)
    let board_path = a.get("--board").map_or_else(|| out.join("board.json"), std::path::PathBuf::from);
    std::fs::create_dir_all(out.join("hours")).unwrap_or_else(|e| crate::die(&format!("{}: {e}", out.display())));
    // one reader a folder
    let _lock = crate::run::lock_for(&out.join("lp.lock").to_string_lossy(), "another reader keeps this folder");

    // the state: the checkpoint's, or (none) the door's words to begin from, waited for
    let mut b = match load(&out) {
        Some(b) => {
            println!("lp: going on from the checkpoint: block {}, {} pools' words, {} hours kept", b.block, b.last.len(), b.closed.values().map(|q| q.len()).sum::<usize>());
            b
        }
        None => Book::default(),
    };
    let mut said_wait = Instant::now() - Duration::from_secs(60);
    loop {
        let begun = if b.block == 0 {
            load_hours(&mut b, &out, shard_base::now_ns() / 1_000_000_000);
            resync(&mut b, &door, "begun")
        } else {
            match ask_pools(&door) {
                Ok((_, _, _, pools)) if !pools.is_empty() => {
                    name_pools(&mut b, pools);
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
    println!("lp: {} pools ({} with both tokens known); at block {}: the ring's blocks after it are read", b.infos.len(), b.infos.values().filter(|i| i.t0.is_some() && i.t1.is_some()).count(), b.block);

    let mut ino = crate::history::inode(ring_path);
    let mut ring = Reader::open(Path::new(ring_path)).unwrap_or_else(|e| crate::die(&format!("{ring_path}: {e}")));
    ring.seek_oldest();
    // a block is whole only if a boundary (a BLOCK or a START) was read before its first record
    let (mut pending, mut pending_block, mut boundary, mut first_whole): (Vec<rec::Pool>, u64, bool, Option<bool>) = (Vec::new(), 0, false, None);
    let (mut looked, mut asked, mut wrote, mut due) = (Instant::now(), Instant::now(), Instant::now(), true);
    let (mut lost, mut name_again) = (0u64, false);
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
                    let Some(p) = rec::Pool::read(r.data) else { continue };
                    if p.number != pending_block || first_whole.is_none() {
                        pending.clear();
                        pending_block = p.number;
                        first_whole = Some(boundary);
                    }
                    pending.push(p);
                }
                rec::START => {
                    pending.clear();
                    (boundary, first_whole, pending_block, name_again) = (true, None, 0, true);
                }
                rec::BLOCK => {
                    let Some(blk) = rec::Block::read(r.data) else { continue };
                    let (mine, whole) = if pending_block == blk.number && first_whole.is_some() { (std::mem::take(&mut pending), first_whole == Some(true)) } else { (Vec::new(), boundary) };
                    pending.clear();
                    (boundary, first_whole, pending_block) = (true, None, 0);
                    if blk.chain != chain {
                        continue;
                    }
                    let hour = b.hour;
                    on_block(&mut b, &blk, mine, whole, &door);
                    if b.hour != hour {
                        // an hour ended: its rows written (with the day's others), and the checkpoint at once
                        b.write_days(&out);
                        save(&b, &out);
                    }
                }
                _ => {}
            },
        }
        // the door asked again now and then -- soon after a writer began (its watch list may be another), until it says
        if asked.elapsed() >= Duration::from_secs(if name_again { 5 } else { 600 }) {
            asked = Instant::now();
            if let Ok((_, _, _, pools)) = ask_pools(&door) {
                if !pools.is_empty() {
                    name_pools(&mut b, pools);
                    name_again = false;
                }
            }
        }
        if (due || wrote.elapsed() >= board_every) && b.time > 0 {
            (wrote, due) = (Instant::now(), false);
            save(&b, &out);
            if let Err(e) = put(&board_path, &board(&b, size_usd)) {
                eprintln!("lp: {}: {e}", board_path.display());
            }
            if let Some(s) = &status {
                let line = format!(
                    "{{\"block\":{},\"time\":{},\"pools\":{},\"records\":{},\"begun_again\":{},\"resyncs\":{},\"lost\":{lost},\"open_hours\":{},\"covered_h_24\":{},\"at\":{}}}",
                    b.block,
                    b.time,
                    b.infos.len(),
                    b.records,
                    b.begun_again,
                    b.resyncs,
                    b.open.len(),
                    n(b.cover.range(b.hour.saturating_sub(24 * 3600)..).map(|(_, s)| *s).sum::<f64>() / 3600.0),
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

    fn book(key: &str) -> Book {
        let mut b = Book::default();
        b.infos.insert(key.into(), Info { key: key.into(), name: "p".into(), v4: false, holder: [1; 20], id: [0; 32], fee: 100, spacing: Some(1), t0: None, t1: None });
        b
    }

    #[test]
    fn a_pools_growth_is_its_hours_and_a_position_out_of_range_is_moved() {
        let (key, t) = ("0xpool", 1_797_400_800u64); // an hour's start
        let mut b = book(key);
        b.hour = t;
        b.take(key, last(10, t + 12, 1.0, 0, 1000), true, 0);
        // a counter's growth of 2^128 * 1e-6: a unit of liquidity earned 1e-6 of token1
        let g = (2f64.powi(128) * 1e-6) as u128;
        b.take(key, last(11, t + 24, 1.0, g, 1000), true, 1_000_000_000);
        let h = b.open.get(key).unwrap().clone();
        assert_eq!((h.records, h.first_block, h.last_block, h.block_open, h.start), (1, 11, 11, 10, t));
        assert!((h.fee1 - 1e-6).abs() < 1e-15 && (h.fee_value1 - 1e-6).abs() < 1e-15 && h.lvr1 == 0.0);
        assert!((h.fees1 - 1e-3).abs() < 1e-12, "the growth times the liquidity in range before: {}", h.fees1);
        // the volume it stands for: the fee 0.01%, no protocol part
        assert!((h.vol1 - 1e-3 / 1e-4).abs() < 1e-6);
        // every position in range took it: over the value of a unit of its liquidity
        let full = h.bands[NB - 1];
        assert!((full.fee - 1e-6 / 2.0).abs() < 1e-15 && full.inside == 1 && full.moves == 0);
        assert!((h.bands[0].fee - 1e-6 / worth(1.0, 1.0)).abs() < 1e-12);
        // the price moves 3 bp: the 1 bp position leaves its range and is moved, its gas at this block's base fee
        b.take(key, last(12, t + 36, 1.0003f64.sqrt(), g, 1000), true, 2_000_000_000);
        let h = b.open.get(key).unwrap().clone();
        assert_eq!((h.bands[0].moves, h.bands[1].moves, h.bands[1].inside), (1, 0, 2));
        assert!((h.bands[0].gas_eth - GAS_PER_MOVE * (2e9 + TIP_WEI) / 1e18).abs() < 1e-15);
        let dln = 1.0003f64.ln();
        assert!((h.lvr1 - 1.0003f64.powf(0.25) * dln * dln / 4.0).abs() < 1e-18 && h.bands[1].lvr > 0.0 && h.bands[0].lvr == 0.0);
        // a listing that says a pool again as it was is no activity
        b.take(key, last(13, t + 48, 1.0003f64.sqrt(), g, 1000), true, 0);
        assert_eq!(b.open.get(key).unwrap().records, 2);
        // the chain took a block back: the counter falls, and what it had added is taken back
        b.take(key, last(14, t + 60, 1.0003f64.sqrt(), g / 2, 1000), true, 0);
        b.take(key, last(15, t + 72, 1.0003f64.sqrt(), g, 1000), true, 0);
        assert!((b.open.get(key).unwrap().fee1 - 1e-6).abs() < 1e-15, "the counters' own difference: {}", b.open.get(key).unwrap().fee1);
        // not credited (a stretch too long): begun from, nothing taken
        b.take(key, last(16, t + 2000, 1.0, g * 5, 1000), false, 0);
        assert!((b.open.get(key).unwrap().fee1 - 1e-6).abs() < 1e-15 && b.begun_again == 1);
        // a row is written and read back as it was
        let h = b.open.get(key).unwrap().clone();
        let row = h.row(key);
        assert_eq!(Hour::read(&row), Some((key.to_string(), h.clone())));
        assert_eq!(Hour::head().split('\t').count(), row.split('\t').count());
        // the hour ends: kept, its day's file written whole (and again, the same)
        let dir = std::env::temp_dir().join(format!("evm-shard-lp-{}", std::process::id()));
        b.covered(t + 12, t + 72);
        b.ended(t + 3600);
        b.write_days(&dir);
        b.dirty.insert(day_of(t));
        b.write_days(&dir);
        let text = std::fs::read_to_string(dir.join("hours").join(format!("{}.tsv", day_of(t)))).unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
        let cover = std::fs::read_to_string(dir.join("hours").join(format!("{}.cover.tsv", day_of(t)))).unwrap();
        assert_eq!(cover.lines().nth(1), Some(format!("{t}\t60").as_str()));
        assert!(b.open.is_empty() && b.closed.get(key).unwrap().len() == 1);
        // the checkpoint read back whole; one cut short, or with a line that does not read, is not taken
        (b.block, b.hash, b.time, b.since) = (16, [7; 32], t + 2000, t);
        save(&b, &dir);
        let again = load(&dir).unwrap();
        assert_eq!((again.last.get(key), again.centers.get(key), again.closed.get(key).map(|q| q.len()), again.cover.get(&t)), (b.last.get(key), b.centers.get(key), Some(1), Some(&60.0)));
        let text = std::fs::read_to_string(dir.join("state.tsv")).unwrap();
        std::fs::write(dir.join("state.tsv"), &text[..text.len() - 3]).unwrap();
        assert!(load(&dir).is_none());
        std::fs::write(dir.join("state.tsv"), "B\t1\nH\nE\n").unwrap();
        assert!(load(&dir).is_none());
        // with no checkpoint the day's files are read back, each hour once
        let mut fresh = Book::default();
        load_hours(&mut fresh, &dir, t + 3600);
        load_hours(&mut fresh, &dir, t + 3600);
        assert_eq!((fresh.closed.get(key).map(|q| q.len()), fresh.cover.get(&t)), (Some(1), Some(&60.0)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_block_is_taken_where_it_starts_from_the_readers_state() {
        let (key, t) = ("0x0101010101010101010101010101010101010101", 1_797_400_800u64);
        let mut b = book(key);
        (b.block, b.hash, b.time, b.hour, b.since) = (100, [1; 32], t + 10, t, t);
        b.last.insert(key.into(), last(90, t, 1.0, 0, 1000));
        let pool = |fg1: u128| rec::Pool { number: 101, holder: [1; 20], id: [0; 32], flags: 0, sqrt_price: last(0, 0, 1.0, 0, 0).sqrt, tick: 0, liquidity: 1000, fee_growth0: [0; 32], fee_growth1: last(0, 0, 1.0, fg1, 0).fg1, lp_fee: 100, protocol_fee: 0 };
        let blk = |n: u64, base: u64, base_hash: [u8; 32], time: u64| rec::Block { chain: 1, number: n, time, hash: [n as u8; 32], parent: base_hash, state_root: [0; 32], flags: 0, changed: 1, base_number: base, base_hash, base_fee: 3 };
        // from the reader's state, whole: taken, and the 12 seconds covered
        on_block(&mut b, &blk(101, 100, [1; 32], t + 22), vec![pool(1 << 100)], true, "127.0.0.1:1");
        assert_eq!((b.block, b.records, b.cover.get(&t).copied(), b.base_fee), (101, 1, Some(12.0), 3));
        // a block whose records may not all have been read, the door not answering: nothing taken, the state kept
        on_block(&mut b, &blk(102, 101, [101; 32], t + 34), vec![pool(1 << 101)], false, "127.0.0.1:1");
        assert_eq!((b.block, b.records), (101, 1));
        // an older block: passed over
        on_block(&mut b, &blk(99, 98, [98; 32], t), vec![pool(1)], true, "127.0.0.1:1");
        assert_eq!(b.block, 101);
        // after a long stretch the node's next block, whole: its pools begun from, the stretch not covered
        on_block(&mut b, &blk(160, 101, [101; 32], t + 22 + 720), vec![pool(1 << 102)], true, "127.0.0.1:1");
        assert_eq!((b.block, b.records, b.begun_again, b.cover.values().sum::<f64>()), (160, 1, 1, 12.0));
    }

    #[test]
    fn widths_rates_days_text_and_dollars() {
        // a unit of liquidity over the whole range is worth 2 roots; a 100 bp position about a hundredth of that
        assert_eq!(worth(2.0, 0.0), 4.0);
        assert!((worth(1.0, 100.0) - 2.0 * (1.0 - 1.0 / 1.01f64.sqrt())).abs() < 1e-15);
        assert!(within(1.0004, 1.0, 10.0) && !within(1.0006, 1.0, 10.0) && within(1e9, 1.0, 0.0));
        assert!(feasible(1.0, Some(1)) && !feasible(1.0, Some(10)) && feasible(5.0, Some(10)) && feasible(0.0, Some(200)));
        // v3 at 0.05% with feeProtocol 0x44: the liquidity keeps three quarters; v4 at 0.05% with 0.0125% the protocol's
        assert!((kept_rate(500, 0x44, false, true) - 0.000375).abs() < 1e-12 && (kept_rate(500, 0x40, false, true) - 0.0005).abs() < 1e-12);
        assert!((kept_rate(500, 0x07d07d, true, false) - 0.0005 * (1.0 - 125e-6)).abs() < 1e-12);
        assert_eq!((day_of(0), day_of(1_797_455_567), day_of(951_782_400)), ("1970-01-01".to_string(), "2026-12-16".to_string(), "2000-02-29".to_string()));
        assert_eq!((text_of("\"a\\\"b\\\\c\\u0041\""), quoted("a\"b\\c\n")), ("a\"b\\cA".to_string(), "\"a\\\"b\\\\c\\u000a\"".to_string()));
        let mut one = [0u8; 32];
        one[15] = 1;
        assert_eq!((n(f64::INFINITY), n(f64::NAN), growth(&[0; 32], &one)), ("null".to_string(), "null".to_string(), -1.0));
        // dollars: USDC is one; WETH from a USDC/WETH pool (token0 USDC, 6 decimals; token1 WETH, 18): 3,000 USDC an
        // ETH is 1/3000 ETH a USDC, raw 10^12/3000 WETH-wei a USDC unit
        let mut b = Book::default();
        let (usdc, weth): ([u8; 20], [u8; 20]) = (unhex(USDC).unwrap(), unhex(WETH).unwrap());
        b.infos.insert("p".into(), Info { key: "p".into(), name: "p".into(), v4: false, holder: [1; 20], id: [0; 32], fee: 500, spacing: Some(10), t0: Some(Tok { symbol: "USDC".into(), address: usdc, decimals: 6, peg: "USD".into() }), t1: Some(Tok { symbol: "WETH".into(), address: weth, decimals: 18, peg: "ETH".into() }) });
        b.last.insert("p".into(), last(1, 1, (1e12f64 / 3000.0).sqrt(), 0, 1u128 << 70));
        let px = dollars(&b);
        assert!((px[&weth] - 3000.0).abs() < 1e-6, "{px:?}");
        // a board of a pool that never moved says no pool; its numbers are JSON's
        b.time = 1;
        let text = board(&b, 1000.0);
        assert!(text.contains("\"pools\":[]") && text.contains("\"eth_usd\":3.000000e3") && text.contains("\"base_fee_gwei\":null"), "{text}");
    }
}
