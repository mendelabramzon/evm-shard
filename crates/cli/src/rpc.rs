//! The door: JSON-RPC over HTTP, answered as a node answers -- for what is held, and for nothing else.
//!
//! `eth_chainId`, `eth_blockNumber`, `eth_getBlockByNumber` (the head: its number, hash, parent, state root, time),
//! `eth_getStorageAt`, `eth_getCode`, `eth_getBalance`, `eth_getTransactionCount`, and of its own `shard_status` (how
//! the node stands) and `shard_held` (the contracts held). The state is the head's: a block tag may be left out, be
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

/// One HTTP message off `s`: its body, and whether its sender asked for the connection to end after it. `None`: the
/// connection is over, or what came is no message with a length.
fn body_of(s: &mut TcpStream, buf: &mut Vec<u8>) -> Option<(String, bool)> {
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
    if len > 1 << 20 {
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
                while let Some((body, close)) = body_of(&mut s, &mut buf) {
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

/// One question at a door: the result as written, or the error's words. `params`: each as JSON.
pub fn call(addr: &str, method: &str, params: &[String]) -> Result<String, String> {
    let body = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{}]}}", params.join(","));
    let mut s = TcpStream::connect(addr).map_err(|e| format!("{addr}: {e}"))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
    s.write_all(format!("POST / HTTP/1.1\r\nhost: {addr}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).map_err(|e| e.to_string())?;
    let (answer, _) = body_of(&mut s, &mut Vec::new()).ok_or_else(|| format!("{addr}: no answer"))?;
    match member(&answer, "result") {
        Some(r) => Ok(r.to_string()),
        None => Err(member(&answer, "error").unwrap_or(&answer).to_string()),
    }
}

/// `evm-shard ask --rpc ADDR --method M [--param P ..]`: one question at the door, its answer printed.
pub fn ask(a: &crate::args::Args) {
    let addr = a.get("--rpc").unwrap_or("127.0.0.1:8547");
    let method = a.get("--method").unwrap_or_else(|| crate::die("--method NAME, then --param for each of its parameters"));
    let params: Vec<String> = a.all("--param").iter().map(|p| if matches!(*p, "true" | "false" | "null") || p.starts_with('[') { p.to_string() } else { format!("\"{p}\"") }).collect();
    let body = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{}]}}", params.join(","));
    let mut s = TcpStream::connect(addr).unwrap_or_else(|e| crate::die(&format!("{addr}: {e}")));
    s.write_all(format!("POST / HTTP/1.1\r\nhost: {addr}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).unwrap_or_else(|e| crate::die(&format!("{addr}: {e}")));
    let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
    match body_of(&mut s, &mut Vec::new()) {
        Some((answer, _)) => println!("{answer}"),
        None => crate::die(&format!("{addr}: no answer")),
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
        let head = Block { number: 0x1968a33, hash: [1; 32], parent: [2; 32], state_root: [3; 32], bal_hash: None, time: 0x6b22_0000, gas_used: 0, fields: 21 };
        RwLock::new(Held { chain: 1, head: Some(head), by_address: [([0x88; 20], 0)].into_iter().collect(), contracts: vec![w], status: "{\"head\":1}".to_string() })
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
            body_of(s, &mut Vec::new()).map(|(b, _)| b)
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
