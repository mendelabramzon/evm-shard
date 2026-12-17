//! The door: JSON-RPC over HTTP, answered as a node answers -- for what is held, and for nothing else.
//!
//! `eth_chainId`, `eth_blockNumber`, `eth_getBlockByNumber` (the head: its number, hash, parent, state root, time),
//! `eth_getStorageAt`, `eth_getCode`, `eth_getBalance`, `eth_getTransactionCount`, and of its own `shard_status` (how
//! the node stands), `shard_held` (the contracts held), `shard_pools` (every Uniswap pool of the watch list as the
//! head leaves it) and `shard_pool` (one pool, with the ticks in use around its price and what moving the price
//! takes, read from its tick tables). The state is the head's: a block tag may be left out, be
//! `latest`, or be the head's own number; any other is refused (-32003) -- nothing older is kept.
//!
//! An address that is not held is REFUSED (-32001), never answered with zeros: a node of a part does not know what
//! the rest of the state holds, and says so. While a block is being applied, or before the first one is, there is no
//! head and every question of state is refused (-32002): what is answered is always all of one block.
//!
//! One request a body (no batches); a connection is kept for more. Meant for this machine and its private network:
//! there is no key and no limit.

use crate::hex::{hex, unhex};
use crate::run::Held;
use crate::uni::{self, Def, Tokens};
use shard_state::Contract;
use shard_state::bal::word;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// A request's parts: its id as it was written, its method, its parameters (a string's text, anything else as written).
#[derive(Debug, PartialEq, Eq)]
struct Request {
    id: String,
    method: String,
    params: Vec<String>,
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
    let mut params = Vec::new();
    if let Some(list) = member(body, "params") {
        let mut rest = list.strip_prefix('[')?;
        while let Some((v, after)) = value(rest) {
            if v.starts_with(']') {
                break;
            }
            params.push(v.trim_matches('"').to_string());
            rest = after.trim_start().strip_prefix(',').unwrap_or(after);
        }
    }
    Some(Request { id, method, params })
}

/// A string as JSON writes one.
fn text(s: &str) -> String {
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
fn quantity(n: u64) -> String {
    format!("\"0x{n:x}\"")
}

fn data(b: &[u8]) -> String {
    format!("\"0x{}\"", hex(b))
}

/// A quantity or a word a caller wrote (`0x..`), as 32 bytes.
fn word_of(s: &str) -> Option<[u8; 32]> {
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
fn pool_json(d: &Def, c: &Contract, tokens: &Tokens) -> String {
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
    format!(
        "{{\"key\":{},\"name\":{},\"v4\":{},\"holder\":{},\"fee\":{},\"spacing\":{},\"token0\":{},\"token1\":{},\"tokens_proved\":{},\"sqrtPriceX96\":{},\"tick\":{},\"liquidity\":\"{}\",\"feeGrowthGlobal0X128\":{},\"feeGrowthGlobal1X128\":{},\"lpFee\":{},\"protocolFee\":{},\"price\":{price}}}",
        text(&d.key()),
        text(&d.name),
        d.v4,
        data(&d.holder),
        d.fee,
        d.spacing(c).map_or("null".to_string(), |x| x.to_string()),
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

type Answer = Result<String, (i32, String)>;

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
            let b = &contract(0)?.c.account.balance;
            Ok(if b.is_empty() { "\"0x0\"".to_string() } else { format!("\"0x{}\"", hex(b).trim_start_matches('0')) })
        }
        "eth_getTransactionCount" => {
            tagged(1)?;
            Ok(quantity(contract(0)?.c.account.nonce))
        }
        "shard_status" => Ok(if g.status.is_empty() { "null".to_string() } else { g.status.clone() }),
        "shard_held" => {
            head()?;
            let all: Vec<String> = g.contracts.iter().map(|w| format!("{{\"address\":{},\"name\":{},\"slots\":{},\"storageRoot\":{}}}", data(&w.c.address), text(&w.name), w.c.storage.len(), data(&w.c.account.storage_root))).collect();
            Ok(format!("[{}]", all.join(",")))
        }
        "shard_pools" => {
            let h = head()?;
            let all: Vec<String> = g.pools.defs.iter().filter_map(|d| g.by_address.get(&d.holder).map(|i| pool_json(d, &g.contracts[*i].c, &g.tokens))).collect();
            Ok(format!("{{\"block\":{},\"hash\":{},\"time\":{},\"pools\":[{}]}}", h.number, data(&h.hash), h.time, all.join(",")))
        }
        "shard_pool" => {
            let h = head()?;
            let key = param(0).ok_or((-32602, "a pool is asked for: a v3 pool's address, a v4 pool's id, or its name".to_string()))?;
            let d = g.pools.find(key).ok_or((-32001, format!("{key}: no pool this node keeps")))?;
            let c = &g.contracts[*g.by_address.get(&d.holder).ok_or((-32001, "the contract that holds the pool is not held".to_string()))?].c;
            // the ticks in use this many ticks either side of the price (2,000: about 20%)
            let width: i32 = param(1).and_then(|w| w.parse().ok()).unwrap_or(2000).clamp(1, 2 * uni::MAX_TICK);
            let s = d.state(c);
            // the depth is walked across every tick it can reach (100 bp is about 100 ticks), whatever is shown
            let reach = width.max(110 + d.spacing(c).unwrap_or(1).min(uni::MAX_SPACING));
            let ticks = d.ticks_between(c, s.tick.saturating_sub(reach), s.tick.saturating_add(reach));
            let root = uni::root_price(&s.sqrt_price);
            let decimals = |t: Option<[u8; 20]>| t.and_then(|a| g.tokens.of(&a)).map(|x| x.decimals as i32);
            let whole = |raw: f64, dec: Option<i32>| dec.map_or("null".to_string(), |d| num(raw / 10f64.powi(d)));
            let depth: Vec<String> = DEPTHS
                .iter()
                .map(|bp| {
                    let (up, down) = (uni::depth(root, s.tick, s.liquidity, &ticks, *bp, true), uni::depth(root, s.tick, s.liquidity, &ticks, *bp, false));
                    format!("{{\"bp\":{bp},\"up\":{{\"token1_raw\":{},\"token1\":{}}},\"down\":{{\"token0_raw\":{},\"token0\":{}}}}}", num(up), whole(up, decimals(d.token1)), num(down), whole(down, decimals(d.token0)))
                })
                .collect();
            let listed: Vec<String> = ticks.iter().filter(|(t, _)| t.abs_diff(s.tick) <= width as u32).map(|(t, net)| format!("[{t},\"{net}\"]")).collect();
            let one = pool_json(d, c, &g.tokens);
            Ok(format!("{{\"block\":{},\"hash\":{},\"time\":{},\"pool\":{one},\"width\":{width},\"ticks\":[{}],\"depth\":[{}]}}", h.number, data(&h.hash), h.time, listed.join(","), depth.join(",")))
        }
        m => refuse(-32601, &format!("{m}: not a method of this node")),
    }
}

fn reply(body: &str, held: &RwLock<Held>) -> String {
    match request(body) {
        None => "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"not a request\"}}".to_string(),
        Some(r) => match answer(&r, held) {
            Ok(result) => format!("{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{result}}}", r.id),
            Err((code, why)) => format!("{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":{code},\"message\":{}}}}}", r.id, text(&why)),
        },
    }
}

/// A request's body at the most (what the door is asked), and an answer's (what a caller of a door takes).
const MAX_REQUEST: usize = 1 << 20;
#[cfg(test)]
const MAX_ANSWER: usize = 256 << 20;

/// One HTTP message off `s` (its body `max` bytes at the most): its body, and whether its sender asked for the
/// connection to end after it. `None`: the connection is over, or what came is no message with a length.
fn body_of(s: &mut TcpStream, buf: &mut Vec<u8>, max: usize) -> Option<(String, bool)> {
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > 64 << 10 {
            return None;
        }
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
    let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok())?;
    if len > max {
        return None;
    }
    while buf.len() < head_end + len {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let body = String::from_utf8_lossy(&buf[head_end..head_end + len]).into_owned();
    buf.drain(..head_end + len);
    Some((body, head.lines().any(|l| l.starts_with("connection:") && l.contains("close"))))
}

/// Connections answered at once: one more is closed at its first word.
const MAX_CONNECTIONS: usize = 32;

/// Answers at `addr` (`127.0.0.1:8547`) on threads of its own, for as long as the process lives.
pub fn serve(addr: &str, held: Arc<RwLock<Held>>) {
    let listener = TcpListener::bind(addr).unwrap_or_else(|e| crate::die(&format!("--rpc {addr}: {e}")));
    println!("the door: http://{addr}");
    let open = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            if open.load(std::sync::atomic::Ordering::Relaxed) >= MAX_CONNECTIONS {
                continue; // dropped: closed
            }
            let (held, open_) = (held.clone(), open.clone());
            open.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let spawned = std::thread::Builder::new().spawn(move || {
                let (mut s, mut buf) = (s, Vec::new());
                let _ = s.set_read_timeout(Some(Duration::from_secs(60)));
                let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
                let _ = s.set_nodelay(true);
                while let Some((body, close)) = body_of(&mut s, &mut buf, MAX_REQUEST) {
                    let out = reply(&body, &held);
                    if s.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{out}", out.len()).as_bytes()).is_err() || close {
                        break;
                    }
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
    let body = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{}]}}", params.join(","));
    let a = crate::web::post(addr, &body, Duration::from_secs(60), max).map_err(Failure::Other)?;
    let text = a.body.trim();
    let short = || text.chars().take(200).collect::<String>();
    if a.status != 200 {
        return Err(Failure::Other(format!("{addr}: HTTP {}: {}", a.status, short())));
    }
    if !crate::lp::json_whole(text) || !crate::keep::one_object(text) {
        return Err(Failure::Other(format!("{addr}: not one whole JSON answer: {}", short())));
    }
    let (version, id) = (member(text, "jsonrpc").map(|v| v.trim_matches('"')), member(text, "id").map(|v| v.trim_matches('"')));
    if version != Some("2.0") || id != Some("1") {
        return Err(Failure::Other(format!("{addr}: not an answer to this call: {}", short())));
    }
    match (member(text, "result"), member(text, "error")) {
        (Some(r), None) => Ok(r.to_string()),
        (None, Some(e)) if member(e, "code").is_some_and(|c| c.trim().parse::<i64>().is_ok()) && member(e, "message").is_some_and(|m| m.starts_with('"')) => Err(Failure::Rpc(e.to_string())),
        _ => Err(Failure::Other(format!("{addr}: neither a result nor an error, or both: {}", short()))),
    }
}

/// `call_typed`, its failures as words, its answer up to 256 MiB.
pub fn call(addr: &str, method: &str, params: &[String]) -> Result<String, String> {
    call_typed(addr, method, params, 256 << 20).map_err(|f| match f {
        Failure::Rpc(e) | Failure::Other(e) => e,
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
        Ok(a) => crate::die(&format!("{addr}: HTTP {}: {}", a.status, a.body)),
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
        let head = Block { number: 0x1968a33, hash: [1; 32], parent: [2; 32], state_root: [3; 32], bal_hash: None, time: 0x6b22_0000, gas_used: 0, base_fee: 0, fields: 21 };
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
        RwLock::new(Held { chain: 1, head: Some(head), by_address: [([0x88; 20], 0), ([0x77; 20], 1)].into_iter().collect(), contracts: vec![w, p], status: "{\"head\":1}".to_string(), pools, tokens })
    }

    #[test]
    fn a_request_is_read_and_answered_for_what_is_held_and_refused_for_what_is_not() {
        let r = request(r#"{"jsonrpc":"2.0","id":7,"method":"eth_getStorageAt","params":["0x8888888888888888888888888888888888888888", "0x0", "latest"]}"#).unwrap();
        assert_eq!(r, Request { id: "7".into(), method: "eth_getStorageAt".into(), params: vec!["0x8888888888888888888888888888888888888888".into(), "0x0".into(), "latest".into()] });
        assert_eq!(request(r#"{"method":"eth_blockNumber","id":"a b","params":[]}"#).unwrap(), Request { id: "\"a b\"".into(), method: "eth_blockNumber".into(), params: vec![] });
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
        assert!(reply("garbage", &h).contains("-32700"));
        // the pools: raw price 1.0 is 10^12 WETH-wei a USDC-unit: 10^-12 whole WETH a USDC
        let pools = ask("shard_pools", &[]);
        assert!(pools.contains("\"name\":\"v3-USDC-WETH-500\"") && pools.contains("\"symbol\":\"USDC\"") && pools.contains("\"liquidity\":\"1000000000000\"") && pools.contains("\"spacing\":10"), "{pools}");
        assert!(pools.contains("\"price\":0.000000000001") || pools.contains("\"price\":1e-12"), "{pools}");
        let one = ask("shard_pool", &["v3-USDC-WETH-500", "100"]);
        assert!(one.contains("\"width\":100") && one.contains("\"ticks\":[]") && one.contains("\"bp\":25"), "{one}");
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
            body_of(s, &mut Vec::new(), MAX_ANSWER).map(|(b, _)| b)
        };
        let q = r#"{"jsonrpc":"2.0","id":1,"method":"eth_blockNumber","params":[]}"#;
        assert_eq!(post(&mut s, q, false).as_deref(), Some(r#"{"jsonrpc":"2.0","id":1,"result":"0x1968a33"}"#));
        assert_eq!(post(&mut s, q, true).as_deref(), Some(r#"{"jsonrpc":"2.0","id":1,"result":"0x1968a33"}"#));
        let mut rest = Vec::new();
        assert_eq!(s.read_to_end(&mut rest).ok(), Some(0), "ended as asked");
        // while a block is applied there is no head: state is not answered
        h.write().unwrap().head = None;
        assert!(ask("eth_getStorageAt", &[pool, "0x0"]).contains("-32002") && ask("eth_blockNumber", &[]).contains("-32002"));
    }
}
