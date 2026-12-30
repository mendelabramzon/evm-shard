//! The door: JSON-RPC over HTTP, answered as a node answers -- for what is held, and for nothing else.
//!
//! `eth_chainId`, `eth_blockNumber`, `eth_getBlockByNumber` (the head: its number, hash, parent, state root, time),
//! `eth_getStorageAt`, `eth_getCode`, `eth_getBalance`, `eth_getTransactionCount`, and of its own `shard_status` (how
//! the node stands), `shard_attested` (which blocks the validators signed, `--attest`), `shard_held` (the contracts held), `shard_pools` (every Uniswap pool of the watch list as the
//! head leaves it) and `shard_pool` (one pool, with the ticks in use around its price and what moving the price
//! takes, read from its tick tables). The state is the head's: a block tag may be left out, be
//! `latest`, or be the head's own number; any other is refused (-32003) -- nothing older is kept.
//!
//! An address that is not held is REFUSED (-32001), never answered with zeros: a node of a part does not know what
//! the rest of the state holds, and says so. While a block is being applied, or before the first one is, there is no
//! head: a question waits for that [`MOMENT`], and is refused if it lasts longer (-32002): what is answered is always all of one block.
//!
//! One request a body, or a batch of them (100 at the most); a connection is kept for more. Meant for this machine and
//! its private network: there is no key, and whoever asks may keep it busy. What one body can take is bounded: half a
//! minute for all its requests together, some 32 MB of answers. A web page gets nothing: a browser would send its question
//! from this machine, and to a name of the page's own that leads here as well. (Who sends an `Origin` is answered only if
//! it sends JSON, which a browser asks leave for, and to an address.)
//!
//! Who answers is whoever is asked ([`Answers`]): the node that holds whole contracts (above), the same with what it does not
//! hold fetched and calls run (`--calls`: [`crate::calls`]) or with transactions passed on (`--send`: [`crate::send`]), or one
//! that holds slots ([`crate::node`]).

use crate::hex::{hex, unhex};
use crate::run::Held;
use crate::uni::{self, Def, Tokens};
use shard_state::Contract;
use shard_state::bal::word;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// A request's parts: its id as it was written, its method, its parameters (a string's text, anything else as written),
/// and these as they were written, one after the other.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) id: String,
    pub(crate) method: String,
    pub(crate) params: Vec<String>,
    pub(crate) written: String,
}

/// The JSON value at the head of `s` (after spaces): the value as written, and what follows it.
pub(crate) fn value(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    let b = s.as_bytes();
    let end = match *b.first()? {
        b'"' => {
            let mut i = 1;
            while i < b.len() && b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            (i < b.len()).then_some(i + 1)?
        }
        b'[' | b'{' => {
            let (mut depth, mut i, mut quoted) = (0, 0, false);
            loop {
                match *b.get(i)? {
                    b'\\' if quoted => i += 1,
                    b'"' => quoted = !quoted,
                    b'[' | b'{' if !quoted => depth += 1,
                    b']' | b'}' if !quoted => {
                        depth -= 1;
                        if depth == 0 {
                            break i + 1;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
        }
        _ => b.iter().position(|c| matches!(c, b',' | b']' | b'}' | b' ' | b'\n' | b'\r' | b'\t')).unwrap_or(b.len()),
    };
    (end > 0).then(|| (&s[..end], &s[end..]))
}

/// What `"key":` is followed by at the top of the object `body`.
pub(crate) fn member<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = body.trim_start().strip_prefix('{')?;
    loop {
        let (k, after) = value(rest)?;
        let (v, after) = value(after.trim_start().strip_prefix(':')?)?;
        if k.trim_matches('"') == key {
            return Some(v);
        }
        rest = after.trim_start().strip_prefix(',')?;
    }
}

fn request(body: &str) -> Option<Request> {
    let method = member(body, "method")?.trim_matches('"').to_string();
    let id = member(body, "id").unwrap_or("null").to_string();
    let (mut params, mut written) = (Vec::new(), Vec::new());
    if let Some(list) = member(body, "params") {
        let mut rest = list.strip_prefix('[')?;
        while let Some((v, after)) = value(rest) {
            if v.starts_with(']') {
                break;
            }
            params.push(v.trim_matches('"').to_string());
            written.push(v);
            rest = after.trim_start().strip_prefix(',').unwrap_or(after);
        }
    }
    Some(Request { id, method, params, written: written.join(",") })
}

/// A string as JSON writes one.
pub(crate) fn text(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// A quantity as nodes write one: hex without leading zeros.
pub(crate) fn quantity(n: u64) -> String {
    format!("\"0x{n:x}\"")
}

pub(crate) fn data(b: &[u8]) -> String {
    format!("\"0x{}\"", hex(b))
}

/// An account's balance, as nodes write it.
pub(crate) fn balance(b: &[u8]) -> String {
    let h = hex(b);
    let h = h.trim_start_matches('0');
    format!("\"0x{}\"", if h.is_empty() { "0" } else { h })
}

/// A quantity or a word a caller wrote (`0x..`), as 32 bytes.
pub(crate) fn word_of(s: &str) -> Option<[u8; 32]> {
    let h = s.strip_prefix("0x")?;
    if h.is_empty() || h.len() > 64 || !h.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    unhex(&format!("{h:0>64}"))
}

/// A float as JSON writes one (null: not a number).
fn num(x: f64) -> String {
    if x.is_finite() {
        format!("{x}")
    } else {
        "null".to_string()
    }
}

/// A pool as the door says it: what it is, its tokens, its words, and its price in whole tokens (token1 a token0).
pub(crate) fn pool_json(d: &Def, c: &Contract, spacing: Option<i32>, tokens: &Tokens) -> String {
    let s = d.state(c);
    let token = |t: Option<[u8; 20]>| match t {
        None => "null".to_string(),
        Some(a) => match tokens.of(&a) {
            Some(x) => format!("{{\"symbol\":{},\"address\":{},\"decimals\":{},\"peg\":{}}}", text(&x.symbol), data(&a), x.decimals, text(&x.peg)),
            None => format!("{{\"address\":{}}}", data(&a)),
        },
    };
    let decimals = |t: Option<[u8; 20]>| t.and_then(|a| tokens.of(&a)).map(|x| x.decimals as i32);
    let root = uni::root_price(&s.sqrt_price);
    let price = match (decimals(d.token0), decimals(d.token1)) {
        (Some(d0), Some(d1)) => num(root * root * 10f64.powi(d0 - d1)),
        _ => "null".to_string(),
    };
    // (said of such a pool only: whoever reads the others reads them as before)
    let kind = if d.pancake { ",\"pancake\":true" } else { "" };
    format!(
        "{{\"key\":{},\"name\":{},\"v4\":{}{kind},\"holder\":{},\"fee\":{},\"spacing\":{},\"token0\":{},\"token1\":{},\"tokens_proved\":{},\"sqrtPriceX96\":{},\"tick\":{},\"liquidity\":\"{}\",\"feeGrowthGlobal0X128\":{},\"feeGrowthGlobal1X128\":{},\"lpFee\":{},\"protocolFee\":{},\"price\":{price}}}",
        text(&d.key()),
        text(&d.name),
        d.v4,
        data(&d.holder),
        d.fee,
        spacing.map_or("null".to_string(), |x| x.to_string()),
        token(d.token0),
        token(d.token1),
        d.proved,
        data(&s.sqrt_price),
        s.tick,
        s.liquidity,
        data(&s.fee_growth0),
        data(&s.fee_growth1),
        s.lp_fee,
        s.protocol_fee
    )
}

/// The basis points `shard_pool` says the depth at.
const DEPTHS: [f64; 4] = [1.0, 5.0, 25.0, 100.0];

/// How many ticks either side of the price `shard_pool` shows: as many as are asked for (none said: 2,000, about 20%).
pub(crate) fn width_of(asked: Option<&str>) -> i32 {
    asked.and_then(|w| w.parse().ok()).unwrap_or(2000).clamp(1, 2 * uni::MAX_TICK)
}

/// How far from the price ticks are read for that: the depth is walked across every tick it can reach (100 bp is about 100 ticks),
/// whatever is shown.
pub(crate) fn reach_of(width: i32, spacing: Option<i32>) -> i32 {
    width.max(110 + spacing.unwrap_or(1).min(uni::MAX_SPACING))
}

/// What `shard_pool` says of a pool after a block (its number, hash and time), by the contract that holds its words: the ticks in use that
/// many ticks either side of its price, and what moving the price takes.
pub(crate) fn deep_json(d: &Def, c: &Contract, (block, hash, time): (u64, &[u8; 32], u64), width: i32, tokens: &Tokens) -> String {
    let (s, reach) = (d.state(c), reach_of(width, d.spacing(c)));
    let ticks = d.ticks_between(c, s.tick.saturating_sub(reach), s.tick.saturating_add(reach));
    let root = uni::root_price(&s.sqrt_price);
    let decimals = |t: Option<[u8; 20]>| t.and_then(|a| tokens.of(&a)).map(|x| x.decimals as i32);
    let whole = |raw: f64, dec: Option<i32>| dec.map_or("null".to_string(), |d| num(raw / 10f64.powi(d)));
    let depth: Vec<String> = DEPTHS
        .iter()
        .map(|bp| {
            let (up, down) = (uni::depth(root, s.tick, s.liquidity, &ticks, *bp, true), uni::depth(root, s.tick, s.liquidity, &ticks, *bp, false));
            format!("{{\"bp\":{bp},\"up\":{{\"token1_raw\":{},\"token1\":{}}},\"down\":{{\"token0_raw\":{},\"token0\":{}}}}}", num(up), whole(up, decimals(d.token1)), num(down), whole(down, decimals(d.token0)))
        })
        .collect();
    let listed: Vec<String> = ticks.iter().filter(|(t, _)| t.abs_diff(s.tick) <= width as u32).map(|(t, net)| format!("[{t},\"{net}\"]")).collect();
    let one = pool_json(d, c, d.spacing(c), tokens);
    format!("{{\"block\":{block},\"hash\":{},\"time\":{time},\"pool\":{one},\"width\":{width},\"ticks\":[{}],\"depth\":[{}]}}", data(hash), listed.join(","), depth.join(","))
}

type Answer = Result<String, (i32, String)>;

/// Why a question is not answered: a code, words, and what a caller may read of it (a revert's bytes, as JSON).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub(crate) code: i32,
    pub(crate) why: String,
    pub(crate) data: Option<String>,
}

impl From<(i32, String)> for Refusal {
    fn from((code, why): (i32, String)) -> Refusal {
        Refusal { code, why, data: None }
    }
}

/// Whoever answers at a door.
pub(crate) trait Answers: Send + Sync + 'static {
    /// The result as JSON, or why there is none. Nothing is waited for past `until`.
    fn answer(&self, r: &Request, until: Instant) -> Result<String, Refusal>;
}

/// So long at the most a question waits for the block that is being applied, from when the last one was let go: a hundred in one body wait no longer
/// than one alone. (It takes some 10 ms, a few times a second on BNB Smart Chain: of ten thousand questions there six came upon it.)
const MOMENT: Duration = Duration::from_millis(200);

impl Answers for RwLock<Held> {
    fn answer(&self, r: &Request, until: Instant) -> Result<String, Refusal> {
        loop {
            match answer(r, self) {
                Err((-32002, _)) if Instant::now() < until.min(self.read().unwrap().gone + MOMENT) => std::thread::sleep(Duration::from_millis(2)),
                x => return x.map_err(Refusal::from),
            }
        }
    }
}

fn refuse<T>(code: i32, why: &str) -> Result<T, (i32, String)> {
    Err((code, why.to_string()))
}

fn answer(r: &Request, held: &RwLock<Held>) -> Answer {
    let g = held.read().unwrap();
    let param = |i: usize| r.params.get(i).map(String::as_str);
    // the state is the head's: a tag is none, `latest`, or the head's number
    let head = || g.head.as_ref().ok_or((-32002, "no block is held whole at this moment".to_string()));
    let tagged = |i: usize| -> Result<(), (i32, String)> {
        let h = head()?;
        match param(i) {
            None | Some("latest") => Ok(()),
            Some(t) if word_of(t) == Some(word(&h.number.to_be_bytes())) => Ok(()),
            Some(t) => refuse(-32003, &format!("only the head (block {}) is held, not {t}", h.number)),
        }
    };
    let contract = |i: usize| {
        let address: [u8; 20] = param(i).and_then(unhex).ok_or((-32602, "an address is asked for".to_string()))?;
        match g.by_address.get(&address) {
            Some(n) => Ok(&g.contracts[*n]),
            None => refuse(-32001, &format!("0x{} is not held: this node keeps a part of the state, and that account is not of it", hex(&address))),
        }
    };
    match r.method.as_str() {
        "eth_chainId" => Ok(quantity(g.chain)),
        "eth_blockNumber" => Ok(quantity(head()?.number)),
        "eth_getBlockByNumber" => {
            tagged(0)?;
            let h = head()?;
            Ok(format!("{{\"number\":{},\"hash\":{},\"parentHash\":{},\"stateRoot\":{},\"timestamp\":{}}}", quantity(h.number), data(&h.hash), data(&h.parent), data(&h.state_root), quantity(h.time)))
        }
        "eth_getStorageAt" => {
            tagged(2)?;
            let slot = param(1).and_then(word_of).ok_or((-32602, "a slot is asked for".to_string()))?;
            Ok(data(&contract(0)?.c.slot(&slot)))
        }
        "eth_getCode" => {
            tagged(1)?;
            let c = &contract(0)?.c;
            // the code is answered only where it is the code the account names
            let held = if c.code.is_empty() { !c.account.has_code() } else { shard_base::keccak::keccak256(&c.code) == c.account.code_hash };
            if !held {
                return refuse(-32004, "this contract's code is not held at this moment");
            }
            Ok(data(&c.code))
        }
        "eth_getBalance" => {
            tagged(1)?;
            Ok(balance(&contract(0)?.c.account.balance))
        }
        "eth_getTransactionCount" => {
            tagged(1)?;
            Ok(quantity(contract(0)?.c.account.nonce))
        }
        "shard_status" => Ok(if g.status.is_empty() { "null".to_string() } else { g.status.clone() }),
        "shard_attested" => Ok(g.attested.as_ref().map_or("null".to_string(), |a| a())),
        "shard_held" => {
            head()?;
            let all: Vec<String> = g.contracts.iter().map(|w| format!("{{\"address\":{},\"name\":{},\"slots\":{},\"storageRoot\":{}}}", data(&w.c.address), text(&w.name), w.c.storage.len(), data(&w.c.account.storage_root))).collect();
            Ok(format!("[{}]", all.join(",")))
        }
        "shard_pools" => {
            let h = head()?;
            let all: Vec<String> = g.pools.defs.iter().filter_map(|d| g.by_address.get(&d.holder).map(|i| &g.contracts[*i].c).map(|c| pool_json(d, c, d.spacing(c), &g.tokens))).collect();
            Ok(format!("{{\"block\":{},\"hash\":{},\"time\":{},\"pools\":[{}]}}", h.number, data(&h.hash), h.time, all.join(",")))
        }
        "shard_pool" => {
            let h = head()?;
            let key = param(0).ok_or((-32602, "a pool is asked for: a v3 pool's address, a v4 pool's id, or its name".to_string()))?;
            let d = g.pools.find(key).ok_or((-32001, format!("{key}: no pool this node keeps")))?;
            let c = &g.contracts[*g.by_address.get(&d.holder).ok_or((-32001, "the contract that holds the pool is not held".to_string()))?].c;
            Ok(deep_json(d, c, (h.number, &h.hash, h.time), width_of(param(1)), &g.tokens))
        }
        m => refuse(-32601, &format!("{m}: not a method of this node")),
    }
}

/// Requests answered in one batch.
const MAX_BATCH: usize = 100;
/// What all the requests of a body may take together, waiting and running; the bytes of a batch's answers, after which
/// the rest of it is refused (as many as there may be connections, each with so many, fit beside what a node holds).
pub(crate) const LONGEST: Duration = Duration::from_secs(30);
const MAX_ANSWERS: usize = 16 << 20;

/// When a request came to the door, by until when it is answered. (All that wait inside came before they are begun: each behind those
/// before it in its list, or written before it over the same connection: [`Comes`].)
pub(crate) fn came(until: Instant) -> Instant {
    until.checked_sub(LONGEST).unwrap_or_else(Instant::now)
}

#[cfg(test)]
pub(crate) fn reply<A: Answers + ?Sized>(body: &str, who: &A) -> String {
    reply_until(body, who, Instant::now() + LONGEST, MAX_ANSWERS)
}

fn reply_until<A: Answers + ?Sized>(body: &str, who: &A, until: Instant, most: usize) -> String {
    let mut out = String::new();
    // (whatever it is, it is not begun when its time is over)
    let late = |why| (Instant::now() >= until).then_some(why);
    if body.trim_start().starts_with('[') {
        let all = elements(body);
        if (1..=MAX_BATCH).contains(&all.len()) {
            for (i, b) in all.into_iter().enumerate() {
                out.push(if i == 0 { '[' } else { ',' });
                let full = (out.len() > most).then_some("the answers before this one fill the batch: ask for it in another");
                reply_one(b, who, until, full.or_else(|| late("the requests before this one took all the batch's time: ask for it in another")), &mut out);
            }
            out.push(']');
            return out;
        }
        if all.len() > MAX_BATCH {
            return format!("{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":-32700,\"message\":\"a batch of {}: {MAX_BATCH} requests at the most\"}}}}", all.len());
        }
    }
    reply_one(body, who, until, late("the requests written before this one over the same connection took all the time: ask again"), &mut out);
    out
}

fn reply_one<A: Answers + ?Sized>(body: &str, who: &A, until: Instant, refused: Option<&str>, out: &mut String) {
    let Some(r) = request(body) else {
        return out.push_str("{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"not a request\"}}");
    };
    out.push_str(&format!("{{\"jsonrpc\":\"2.0\",\"id\":{},", r.id));
    match refused.map_or_else(|| who.answer(&r, until), |why| Err((-32010, why.to_string()).into())) {
        Ok(result) => ["\"result\":", &result, "}"].iter().for_each(|s| out.push_str(s)),
        Err(e) => out.push_str(&format!("\"error\":{{\"code\":{},\"message\":{}{}}}}}", e.code, text(&e.why), e.data.map_or(String::new(), |d| format!(",\"data\":{d}")))),
    }
}

/// A request's body at the most (what the door is asked), and an answer's (what a caller of a door takes).
const MAX_REQUEST: usize = 1 << 20;
#[cfg(test)]
const MAX_ANSWER: usize = 256 << 20;
/// How long a connection may say nothing between two requests, and how long one may take to come, or its answer to go.
const IDLE: Duration = Duration::from_secs(60);
const COMING: Duration = Duration::from_secs(30);
const GOING: Duration = Duration::from_secs(60);

/// An HTTP message: its body, whether its sender asked for the connection to end after it, whether it comes from a web
/// page that could not have asked for leave to send it; and how many bytes it was in all.
struct Message {
    body: String,
    close: bool,
    page: bool,
    long: usize,
}

/// When the questions of one connection came. One that was written behind another is taken up only when that one is answered, and may
/// have been here for long by then: as those of a list came with the list.
struct Comes {
    /// So many bytes of the connection were taken up as questions.
    taken: u64,
    /// So many had come in all, and no more, when it was looked at: more and more, the oldest look first; the first before all that is
    /// still to be taken up was here.
    looks: VecDeque<(u64, Instant)>,
}

impl Comes {
    fn new() -> Comes {
        Comes { taken: 0, looks: [(0, Instant::now())].into() }
    }

    /// Whatever is here of the next questions is read, and nothing is waited for.
    fn look(&mut self, s: &mut TcpStream, buf: &mut Vec<u8>) {
        let (mut chunk, mut all) = ([0u8; 8192], false);
        if s.set_nonblocking(true).is_ok() {
            while !all && buf.len() < MAX_REQUEST {
                match s.read(&mut chunk) {
                    Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                    _ => all = true,
                }
            }
            let _ = s.set_nonblocking(false);
        }
        // (where more waits than is read here, everything that ever comes may have been here by now)
        self.seen(if all { self.taken + buf.len() as u64 } else { u64::MAX }, Instant::now());
    }

    fn seen(&mut self, here: u64, now: Instant) {
        while self.looks.back().is_some_and(|l| l.0 >= here) {
            self.looks.pop_back();
        }
        self.looks.push_back((here, now));
    }

    /// The question that was just taken up, of so many bytes: when it came, or a moment before that.
    fn of(&mut self, long: usize, now: Instant) -> Instant {
        self.taken += long as u64;
        // the last look at which not all of it was here
        while self.looks.get(1).is_some_and(|l| l.0 < self.taken) {
            self.looks.pop_front();
        }
        if self.looks.len() == 1 {
            // (that was the last look of all: so it was waited for, and has just come. And so has whatever came with it)
            self.looks = [(self.taken - 1, now)].into();
        }
        self.looks[0].1
    }
}

/// Whether a `Host` names an address, or this machine; and no name that anybody could have made.
fn by_number(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };
    name == "localhost" || name.parse::<std::net::IpAddr>().is_ok()
}

/// One HTTP message off `s` (its body `max` bytes at the most). `None`: the connection is over, or what came is no
/// message with a length, or it did not come in time.
fn body_of(s: &mut TcpStream, buf: &mut Vec<u8>, max: usize) -> Option<Message> {
    let mut chunk = [0u8; 8192];
    let mut begun = (!buf.is_empty()).then(Instant::now);
    let mut more = |buf: &mut Vec<u8>| -> Option<()> {
        let left = begun.map_or(IDLE, |t| COMING.saturating_sub(t.elapsed()));
        if left.is_zero() {
            return None;
        }
        s.set_read_timeout(Some(left)).ok()?;
        let n = s.read(&mut chunk).ok().filter(|n| *n > 0)?;
        begun.get_or_insert_with(Instant::now);
        buf.extend_from_slice(&chunk[..n]);
        Some(())
    };
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > 64 << 10 {
            return None;
        }
        more(buf)?;
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
    let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok())?;
    if len > max {
        return None;
    }
    while buf.len() < head_end + len {
        more(buf)?;
    }
    let body = String::from_utf8_lossy(&buf[head_end..head_end + len]).into_owned();
    buf.drain(..head_end + len);
    let says = |name: &str, what: &str| head.lines().any(|l| l.starts_with(name) && l.contains(what));
    // (a page may send plain text anywhere without being asked, whatever parameters it gives it; JSON only after a question
    // this door does not answer -- or where it came from: and whose page it is may have given its own name this address)
    let field = |name: &str| head.lines().find_map(|l| l.strip_prefix(name)).unwrap_or("").trim();
    let json = field("content-type:").split(';').next().is_some_and(|v| v.trim() == "application/json");
    let page = says("origin:", "") && !(json && by_number(field("host:")));
    Some(Message { body, close: says("connection:", "close"), page, long: head_end + len })
}

/// Connections answered at once: one more is told so, and closed.
const MAX_CONNECTIONS: usize = 32;

/// Answers at `addr` (`127.0.0.1:8547`) on threads of its own, for as long as the process lives.
pub(crate) fn serve<A: Answers + ?Sized>(addr: &str, who: Arc<A>) {
    let listener = TcpListener::bind(addr).unwrap_or_else(|e| crate::die(&format!("--rpc {}: {e}", crate::web::shown(addr))));
    println!("the door: http://{addr}");
    let open = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            if open.load(std::sync::atomic::Ordering::Relaxed) >= MAX_CONNECTIONS {
                // (some bytes on a new connection: they are not waited for)
                let _ = s.set_nonblocking(true).and_then(|_| s.write_all(b"HTTP/1.1 503 Service Unavailable\r\nretry-after: 1\r\nconnection: close\r\ncontent-length: 0\r\n\r\n"));
                continue;
            }
            let (who, open_) = (who.clone(), open.clone());
            open.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let spawned = std::thread::Builder::new().spawn(move || {
                let (mut s, mut buf, mut comes) = (s, Vec::new(), Comes::new());
                let _ = s.set_nodelay(true);
                while let Some(m) = body_of(&mut s, &mut buf, MAX_REQUEST) {
                    let until = comes.of(m.long, Instant::now()) + LONGEST;
                    comes.look(&mut s, &mut buf);
                    let (status, out) = if m.page { ("415 Unsupported Media Type", String::new()) } else { ("200 OK", reply_until(&m.body, &*who, until, MAX_ANSWERS)) };
                    let mut first = format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n", out.len()).into_bytes();
                    // (a short one goes in one piece; a long one is not copied for it)
                    let (with, after) = out.as_bytes().split_at(if out.len() <= 64 << 10 { out.len() } else { 0 });
                    first.extend_from_slice(with);
                    let Ok(to) = s.try_clone() else { break };
                    let mut to = crate::web::Timed::new(to, Instant::now() + GOING);
                    if to.write_all(&first).and_then(|_| to.write_all(after)).is_err() || m.close || m.page {
                        break;
                    }
                    comes.look(&mut s, &mut buf);
                }
                open_.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            });
            if spawned.is_err() {
                open.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    });
}

/// The elements of a JSON array, each as written.
pub(crate) fn elements(list: &str) -> Vec<&str> {
    let (mut out, mut rest) = (Vec::new(), list.trim_start().strip_prefix('[').unwrap_or(""));
    while let Some((v, after)) = value(rest) {
        if v.starts_with(']') {
            break;
        }
        out.push(v);
        rest = after.trim_start().strip_prefix(',').unwrap_or(after);
    }
    out
}

/// What went wrong with a call: the node's own JSON-RPC error (its error object, as written), or anything else -- no
/// answer, a status but 200, an answer that is not one whole JSON-RPC answer to this call.
#[derive(Debug)]
pub enum Failure {
    Rpc(String),
    Other(String),
}

/// One question at a door (`host:port`), or at any JSON-RPC (`http://...`, `https://...`): the result as written, or
/// what went wrong. The answer is taken only whole: status 200, one JSON object, version 2.0, this call's id, a result
/// or an error (a code and a message), not both. `params`: each as JSON; `max`: the answer's bytes at the most.
pub fn call_typed(addr: &str, method: &str, params: &[String], max: usize) -> Result<String, Failure> {
    call_within(addr, method, params, max, Duration::from_secs(60))
}

/// [`call_typed`], all of it within `wait`.
pub fn call_within(addr: &str, method: &str, params: &[String], max: usize, wait: Duration) -> Result<String, Failure> {
    let a = crate::web::post(addr, &call_body(method, params), wait, max).map_err(Failure::Other)?;
    read_answer(addr, &a, false)
}

/// A call as it is written.
pub(crate) fn call_body(method: &str, params: &[String]) -> String {
    format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{}]}}", params.join(","))
}

/// What an answer to it says, taken only whole ([`call_typed`]). `refusals`: a server's own error may come with a status that says
/// so too (400 to 499), as the sequencers of the OP Stack's chains send it. (Not one that says that the server waited too long,
/// or that whoever asked was gone: it may have done what was asked.)
pub(crate) fn read_answer(addr: &str, a: &crate::web::Answer, refusals: bool) -> Result<String, Failure> {
    let text = a.body.trim();
    let short = || crate::web::words(addr, text, 200);
    let whole = crate::lp::json_whole(text) && crate::keep::one_object(text);
    let refused = refusals && whole && matches!(a.status, 400..=407 | 409..=498);
    if a.status != 200 && !refused {
        return Err(Failure::Other(format!("{}: HTTP {}: {}", crate::web::shown(addr), a.status, short())));
    }
    if !whole {
        return Err(Failure::Other(format!("{}: not one whole JSON answer: {}", crate::web::shown(addr), short())));
    }
    let (version, id) = (member(text, "jsonrpc").map(|v| v.trim_matches('"')), member(text, "id").map(|v| v.trim_matches('"')));
    if version != Some("2.0") || id != Some("1") {
        return Err(Failure::Other(format!("{}: not an answer to this call: {}", crate::web::shown(addr), short())));
    }
    match (member(text, "result"), member(text, "error")) {
        (Some(r), None) if !refused => Ok(r.to_string()),
        (None, Some(e)) if member(e, "code").is_some_and(|c| c.trim().parse::<i64>().is_ok()) && member(e, "message").is_some_and(|m| m.starts_with('"')) => Err(Failure::Rpc(e.to_string())),
        _ => Err(Failure::Other(format!("{}: neither a result nor an error, or both: {}", crate::web::shown(addr), short()))),
    }
}

/// `call_typed`, its failures as words (without the path of `addr`, should the server name it), its answer up to 256 MiB.
pub fn call(addr: &str, method: &str, params: &[String]) -> Result<String, String> {
    call_typed(addr, method, params, 256 << 20).map_err(|f| match f {
        Failure::Rpc(e) => crate::web::words(addr, &e, usize::MAX),
        Failure::Other(e) => e,
    })
}

/// `evm-shard ask --rpc ADDR --method M [--param P ..]`: one question at the door, its answer printed.
pub fn ask(a: &crate::args::Args) {
    let addr = a.get("--rpc").unwrap_or("127.0.0.1:8547");
    let method = a.get("--method").unwrap_or_else(|| crate::die("--method NAME, then --param for each of its parameters"));
    let params: Vec<String> = a.all("--param").iter().map(|p| if matches!(*p, "true" | "false" | "null") || p.starts_with('[') { p.to_string() } else { format!("\"{p}\"") }).collect();
    let body = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{}]}}", params.join(","));
    match crate::web::post(addr, &body, Duration::from_secs(60), 256 << 20) {
        Ok(a) if a.status == 200 => println!("{}", a.body),
        Ok(a) => crate::die(&format!("{}: HTTP {}: {}", crate::web::shown(addr), a.status, crate::web::words(addr, &a.body, a.body.len()))),
        Err(e) => crate::die(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chain::Block;
    use crate::watch::Watched;
    use shard_state::Account;

    fn held() -> RwLock<Held> {
        let mut w = Watched::new([0x88; 20], "a-pool");
        w.c.set_slot(&word(&[0]), &[0x01, 0x02]);
        w.c.account = Account { nonce: 1, balance: vec![0x0d, 0xe0], storage_root: w.c.root(), code_hash: [5; 32] };
        w.c.code = vec![0x60, 0x80];
        let head = Block { number: 0x1968a33, hash: [1; 32], parent: [2; 32], state_root: [3; 32], bal_hash: None, time: 0x6b22_0000, gas_used: 0, base_fee: 0, fields: 21, raw: Default::default() };
        // a v3 pool: USDC/WETH at 0.05%, its tokens pushed by its code; price 2^96 (1.0 raw), liquidity 10^12 in range
        let mut p = Watched::new([0x77; 20], "v3-USDC-WETH-500");
        let mut slot0 = [0u8; 32];
        slot0[19] = 1;
        p.c.set_slot(&word(&[0]), &slot0);
        p.c.set_slot(&word(&[4]), &1_000_000_000_000u128.to_be_bytes());
        p.c.code = [word(&[0xa0; 20]), word(&[0xc0; 20])].concat();
        let tokens = Tokens::read_text("USDC 0xa0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0 6 USD\nWETH 0xc0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0 18 ETH\n").unwrap();
        let code = p.c.code.clone();
        let pools = uni::Pools::of_list("0x7777777777777777777777777777777777777777=v3-USDC-WETH-500\n", [0x44; 20], &tokens, &|a| (*a == [0x77; 20]).then(|| code.clone()));
        RwLock::new(Held { chain: 1, head: Some(head), gone: Instant::now(), by_address: [([0x88; 20], 0), ([0x77; 20], 1)].into_iter().collect(), contracts: vec![w, p], status: "{\"head\":1}".to_string(), pools, tokens, attested: Some(Box::new(|| "{\"attested\":7}".into())) })
    }

    /// (Found by a review: one that was written behind another counted as having come when that was answered. Meanwhile whoever wrote it had been told
    /// over another connection that the same is refused.)
    #[test]
    fn a_question_that_was_written_behind_another_has_come_before_that_is_answered() {
        let (t, mut c) = (Instant::now(), Comes::new());
        let at = |s: u64| t + Duration::from_secs(100 + s);
        // one after the other, each written when the one before it is answered: each has just come, however long nobody asked anything
        for (k, s) in [(1, 0), (2, 40), (3, 90)] {
            assert_eq!(c.of(100, at(s)), at(s));
            c.seen(k * 100, at(s));
            c.seen(k * 100, at(s + 5));
        }
        // three in one piece (100 bytes each), and a fourth while the first of these is answered, which takes 20 seconds as the second does
        assert_eq!(c.of(100, at(200)), at(200));
        c.seen(600, at(200));
        c.seen(700, at(220));
        assert_eq!(c.of(100, at(220)), at(200));
        c.seen(700, at(220));
        c.seen(700, at(240));
        assert_eq!([c.of(100, at(240)), { c.seen(700, at(240)); c.seen(700, at(241)); c.of(100, at(241)) }], [at(200), at(200)]);
        // one of which half was here is here when the rest is; and where more waits than is read, all that comes after may have waited
        c.seen(750, at(300));
        assert_eq!(c.of(100, at(310)), at(310));
        c.seen(u64::MAX, at(311));
        assert_eq!((c.of(100, at(320)), c.of(100, at(321))), (at(310), at(310)));
        c.seen(1000, at(330));
        assert_eq!((c.of(100, at(340)), c.looks.len()), (at(340), 1));
        // and as it is read
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut w = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (mut r, mut buf, mut c) = (l.accept().unwrap().0, Vec::new(), Comes::new());
        let one = |n: usize| format!("POST / HTTP/1.1\r\nhost: 127.0.0.1\r\ncontent-length: {n}\r\n\r\n{}", "x".repeat(n)).into_bytes();
        w.write_all(&[one(5), one(20_000)].concat()).unwrap();
        let m = body_of(&mut r, &mut buf, MAX_REQUEST).unwrap();
        assert_eq!((m.body.len(), m.long), (5, one(5).len()));
        let first = c.of(m.long, Instant::now());
        while buf.len() < one(20_000).len() {
            c.look(&mut r, &mut buf);
        }
        std::thread::sleep(Duration::from_millis(20));
        c.look(&mut r, &mut buf);
        let m = body_of(&mut r, &mut buf, MAX_REQUEST).unwrap();
        assert_eq!((m.body.len(), buf.len()), (20_000, 0));
        let second = c.of(m.long, Instant::now());
        assert!(second >= first && second.elapsed() >= Duration::from_millis(20), "{:?}", second.elapsed());
        // (nothing is here: a look waits for nothing, and whoever reads after it waits as before)
        let t = Instant::now();
        c.look(&mut r, &mut buf);
        assert!(t.elapsed() < Duration::from_secs(1) && buf.is_empty());
        std::thread::scope(|s| {
            s.spawn(|| { std::thread::sleep(Duration::from_millis(50)); w.write_all(&one(7)).unwrap() });
            assert_eq!(body_of(&mut r, &mut buf, MAX_REQUEST).map(|m| m.body.len()), Some(7));
        });
        assert!(c.of(one(7).len(), Instant::now()) >= t + Duration::from_millis(50));
    }

    #[test]
    fn a_request_is_read_and_answered_for_what_is_held_and_refused_for_what_is_not() {
        let r = request(r#"{"jsonrpc":"2.0","id":7,"method":"eth_getStorageAt","params":["0x8888888888888888888888888888888888888888", "0x0", "latest"]}"#).unwrap();
        assert_eq!(r, Request { id: "7".into(), method: "eth_getStorageAt".into(), params: vec!["0x8888888888888888888888888888888888888888".into(), "0x0".into(), "latest".into()], written: r#""0x8888888888888888888888888888888888888888","0x0","latest""#.into() });
        assert_eq!(request(r#"{"method":"eth_blockNumber","id":"a b","params":[]}"#).unwrap(), Request { id: "\"a b\"".into(), method: "eth_blockNumber".into(), params: vec![], written: String::new() });
        assert_eq!(request(r#"{"id":null,"params":[{"x":[1,"]"]},false],"method":"m"}"#).unwrap().params, [r#"{"x":[1,"]"]}"#, "false"]);
        assert!(request("[]").is_none() && request("{\"id\":1}").is_none());

        let h = held();
        let ask = |method: &str, params: &[&str]| reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{}]}}", params.iter().map(|p| format!("\"{p}\"")).collect::<Vec<_>>().join(",")), &h);
        let pool = "0x8888888888888888888888888888888888888888";
        assert_eq!(ask("eth_chainId", &[]), r#"{"jsonrpc":"2.0","id":1,"result":"0x1"}"#);
        assert_eq!(ask("eth_blockNumber", &[]), r#"{"jsonrpc":"2.0","id":1,"result":"0x1968a33"}"#);
        assert!(ask("eth_getStorageAt", &[pool, "0x0", "latest"]).ends_with(&format!("\"result\":\"0x{}0102\"}}", "0".repeat(60))));
        assert!(ask("eth_getStorageAt", &[pool, "0x7"]).ends_with(&format!("\"result\":\"0x{}\"}}", "0".repeat(64))), "a slot it holds nothing at is zero: the contract is held whole");
        assert!(ask("eth_getStorageAt", &[pool, "0x0", "0x1968a33"]).contains("0102"), "the head by its number");
        assert!(ask("eth_getStorageAt", &[pool, "0x0", "0x10"]).contains("-32003"), "nothing older is kept");
        assert!(ask("eth_getStorageAt", &[pool, "0x0", "finalized"]).contains("-32003"));
        assert!(ask("eth_getCode", &[pool]).contains("-32004"), "code that is not the account's code is not answered");
        {
            let mut g = h.write().unwrap();
            g.contracts[0].c.account.code_hash = shard_base::keccak::keccak256(&[0x60, 0x80]);
        }
        assert_eq!(ask("eth_getCode", &[pool]), r#"{"jsonrpc":"2.0","id":1,"result":"0x6080"}"#);
        assert_eq!(text("a\tb\"c\\"), "\"a\\u0009b\\\"c\\\\\"");
        assert_eq!(ask("eth_getBalance", &[pool, "latest"]), r#"{"jsonrpc":"2.0","id":1,"result":"0xde0"}"#);
        assert_eq!(ask("eth_getTransactionCount", &[pool]), r#"{"jsonrpc":"2.0","id":1,"result":"0x1"}"#);
        assert!(ask("eth_getBlockByNumber", &["latest"]).contains(&format!("\"stateRoot\":\"0x{}\"", "03".repeat(32))));
        // what is not held is refused, never zero
        let other = ask("eth_getStorageAt", &["0x9999999999999999999999999999999999999999", "0x0"]);
        assert!(other.contains("-32001") && other.contains("not held") && !other.contains("result"));
        assert!(ask("eth_getBalance", &["0x9999999999999999999999999999999999999999"]).contains("-32001"));
        assert!(ask("eth_call", &[]).contains("-32601") && ask("eth_getStorageAt", &["nonsense", "0x0"]).contains("-32602"));
        assert!(ask("shard_status", &[]).ends_with("\"result\":{\"head\":1}}") && ask("shard_held", &[]).contains("\"slots\":1"));
        assert!(ask("shard_attested", &[]).ends_with("\"result\":{\"attested\":7}}"));
        assert!(reply("garbage", &h).contains("-32700"));
        // a batch: each answered in its place; an empty one is no request
        let q = |i: u32, m: &str| format!("{{\"jsonrpc\":\"2.0\",\"id\":{i},\"method\":\"{m}\",\"params\":[]}}");
        assert_eq!(reply(&format!("[{}, {}]", q(1, "eth_chainId"), q(2, "eth_no")), &h), r#"[{"jsonrpc":"2.0","id":1,"result":"0x1"},{"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"eth_no: not a method of this node"}}]"#);
        assert!(reply("[]", &h).contains("-32700") && reply("[1]", &h).starts_with("[{") && reply(&format!("[{}]", vec![q(1, "eth_chainId"); 101].join(",")), &h).contains("-32700,\"message\":\"a batch of 101: 100 requests at the most"));
        // what a batch may take: past its size or its time the rest is refused, each in its place. (One alone, too: it may have waited behind others)
        let four = format!("[{}]", [1, 2, 3, 4].map(|i| q(i, "eth_chainId")).join(","));
        let later = Instant::now() + Duration::from_secs(5);
        let codes = |a: String| elements(&a).iter().map(|x| member(x, "error").and_then(|e| member(e, "code")).unwrap_or("0").to_string()).collect::<Vec<_>>();
        assert_eq!(codes(reply_until(&four, &h, later, 50)), ["0", "0", "-32010", "-32010"]);
        assert_eq!(codes(reply_until(&four, &h, Instant::now(), 1 << 20)), ["-32010"; 4]);
        assert!(reply_until(&q(1, "eth_chainId"), &h, Instant::now(), 1 << 20).contains("-32010"));
        assert_eq!(codes(reply_until(&four, &h, later, 1 << 20)), ["0"; 4]);
        // the pools: raw price 1.0 is 10^12 WETH-wei a USDC-unit: 10^-12 whole WETH a USDC
        let pools = ask("shard_pools", &[]);
        assert!(pools.contains("\"name\":\"v3-USDC-WETH-500\"") && pools.contains("\"symbol\":\"USDC\"") && pools.contains("\"liquidity\":\"1000000000000\"") && pools.contains("\"spacing\":10"), "{pools}");
        assert!(pools.contains("\"price\":0.000000000001") || pools.contains("\"price\":1e-12"), "{pools}");
        let one = ask("shard_pool", &["v3-USDC-WETH-500", "100"]);
        assert!(one.contains("\"width\":100") && one.contains("\"ticks\":[]") && one.contains("\"bp\":25"), "{one}");
        // (to the byte what it was before `part`'s door said the same by this function: programs read it)
        assert_eq!(one, r#"{"jsonrpc":"2.0","id":1,"result":{"block":26642995,"hash":"0x0101010101010101010101010101010101010101010101010101010101010101","time":1797390336,"pool":{"key":"0x7777777777777777777777777777777777777777","name":"v3-USDC-WETH-500","v4":false,"holder":"0x7777777777777777777777777777777777777777","fee":500,"spacing":10,"token0":{"symbol":"USDC","address":"0xa0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0","decimals":6,"peg":"USD"},"token1":{"symbol":"WETH","address":"0xc0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0","decimals":18,"peg":"ETH"},"tokens_proved":true,"sqrtPriceX96":"0x0000000000000001000000000000000000000000","tick":0,"liquidity":"1000000000000","feeGrowthGlobal0X128":"0x0000000000000000000000000000000000000000000000000000000000000000","feeGrowthGlobal1X128":"0x0000000000000000000000000000000000000000000000000000000000000000","lpFee":500,"protocolFee":0,"price":0.000000000001},"width":100,"ticks":[],"depth":[{"bp":1,"up":{"token1_raw":49998750.06239662,"token1":0.00000000004999875006239662},"down":{"token0_raw":50003750.31261051,"token0":50.00375031261051}},{"bp":5,"up":{"token1_raw":249968757.81013727,"token1":0.00000000024996875781013727},"down":{"token0_raw":250093789.07947522,"token0":250.09378907947521}},{"bp":25,"up":{"token1_raw":1249219725.03933,"token1":0.00000000124921972503933},"down":{"token0_raw":1252348643.5176423,"token0":1252.3486435176424}},{"bp":100,"up":{"token1_raw":4987562112.08895,"token1":0.00000000498756211208895},"down":{"token0_raw":5037815259.212097,"token0":5037.815259212097}}]}}"#);
        assert!(ask("shard_pool", &["0x7777777777777777777777777777777777777777"]).contains("\"depth\":["));
        assert!(ask("shard_pool", &["v3-NONE"]).contains("-32001") && ask("shard_pool", &[]).contains("-32602"));
        // the door itself, over a socket: answered at once, the connection kept for a second question, ended when asked
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        drop(l);
        let shared = Arc::new(held());
        serve(&addr, shared.clone());
        let mut s = TcpStream::connect(&addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let post = |s: &mut TcpStream, body: &str, close: bool| {
            s.write_all(format!("POST / HTTP/1.1\r\nContent-Length: {}\r\n{}\r\n{body}", body.len(), if close { "Connection: close\r\n" } else { "" }).as_bytes()).unwrap();
            body_of(s, &mut Vec::new(), MAX_ANSWER).map(|m| m.body)
        };
        let q = r#"{"jsonrpc":"2.0","id":1,"method":"eth_blockNumber","params":[]}"#;
        assert_eq!(post(&mut s, q, false).as_deref(), Some(r#"{"jsonrpc":"2.0","id":1,"result":"0x1968a33"}"#));
        assert_eq!(post(&mut s, q, true).as_deref(), Some(r#"{"jsonrpc":"2.0","id":1,"result":"0x1968a33"}"#));
        let mut rest = Vec::new();
        assert_eq!(s.read_to_end(&mut rest).ok(), Some(0), "ended as asked");
        // a web page's plain text is not answered; what a page may send only with leave, and everybody else, is
        for (heads, is) in [
            ("Origin: https://a.example\r\nContent-Type: text/plain", false),
            ("Origin: https://a.example\r\nContent-Type: text/plain; x=application/json", false),
            ("Origin: https://a.example", false),
            ("Origin: https://a.example\r\nContent-Type: application/json; charset=utf-8\r\nHost: 127.0.0.1:8547", true),
            ("Host: LOCALHOST\r\nOrigin: https://a.example\r\nContent-Type: application/json", true),
            ("Origin: https://a.example\r\nContent-Type: application/json\r\nHost: [::1]:8547", true),
            // (a page of a name that leads here is of the door's own origin to its browser)
            ("Origin: http://a.example:8547\r\nContent-Type: application/json\r\nHost: a.example:8547", false),
            ("Origin: http://a.example\r\nContent-Type: application/json", false),
            ("Content-Type: text/plain", true),
            ("Host: evm-shard:8547", true),
        ] {
            let mut s = TcpStream::connect(&addr).unwrap();
            s.write_all(format!("POST / HTTP/1.1\r\n{heads}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{q}", q.len()).as_bytes()).unwrap();
            let mut said = String::new();
            s.read_to_string(&mut said).unwrap();
            assert!(said.starts_with(if is { "HTTP/1.1 200 OK" } else { "HTTP/1.1 415" }) && said.contains("0x1968a33") == is, "{said}");
        }
        // where no block is held whole state is not answered
        h.write().unwrap().let_go();
        assert!(ask("eth_getStorageAt", &[pool, "0x0"]).contains("-32002") && ask("eth_blockNumber", &[]).contains("-32002"));
    }

    #[test]
    fn a_question_waits_for_the_moment_in_which_a_block_is_applied() {
        const ONE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"eth_blockNumber","params":[]}"#;
        let h = Arc::new(held());
        let ask = |h: &RwLock<Held>| reply(ONE, h);
        // (a machine that stood still for so long meanwhile says nothing: once more)
        loop {
            let (t, head, asker) = (Instant::now(), h.write().unwrap().let_go(), h.clone());
            let asked = std::thread::spawn(move || ask(&asker));
            std::thread::sleep(Duration::from_millis(20));
            let waits = !asked.is_finished();
            h.write().unwrap().head = head;
            let said = asked.join().unwrap();
            if t.elapsed() < MOMENT {
                assert!(waits && said.contains("0x1968a33"), "{said}");
                break;
            }
        }
        // no longer than that, and a hundred in one body together no longer than one alone: there is no head since the same moment for all of them
        let t = Instant::now();
        h.write().unwrap().let_go();
        let said = reply(&format!("[{}]", [ONE; 100].join(",")), &*h);
        assert!(said.matches("-32002").count() == 100 && t.elapsed() >= MOMENT && t.elapsed() < MOMENT * 40, "{:?}: {said}", t.elapsed());
    }
}
