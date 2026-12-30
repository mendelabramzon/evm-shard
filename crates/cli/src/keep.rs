//! `evm-shard keep`: one Uniswap v3 liquidity position, kept. Opened at a half-width around the price, watched block by
//! block from the pool's own storage, moved (re-centred) by a fixed rule, its fees collected, closed at a day stop --
//! every transaction built and signed here, every action written to a log a reader can check (docs/keep.md).
//!
//! * **What it trades**: the pool `--pool` names -- its tokens, fee and spacing read from the pool, the pool checked to
//!   be the factory's for them, the manager and router checked to be that factory's; on the chain `--chain-id` says.
//! * **What it reads**: each block a snapshot of the pool -- price, tick, its range's fee growth inside -- every word at
//!   one block: the state endpoint's head (`--state`: the node's door on the box, proved storage), held by `--rpc`
//!   under the same hash before and after the reads, no older than `--stale` seconds and not older than its own last
//!   transaction; the position (the manager's `positions`) and the balances read at that same block.
//! * **What it does**: with nothing open (and its stop not reached), it swaps the token it holds too much of into the
//!   other (SwapRouter02, inside a deadline, its floor `--tol-bp` under the pool's price), reads the pool again, and
//!   mints at most `--size` (token1, at the price; never past `--max-size`), its minimums those of a price moved
//!   `--tol-bp`. Out of range `--recenter-after` blocks in a row: its liquidity taken out and everything collected
//!   (minimums at a price moved `--tol-bp`), checked empty, then opened again. Behind holding its first tokens by more
//!   than `--stop-bp` of the size (gas counted at `--eth-in1`): the book marked stopped, closed, and it stops for good.
//! * **What it remembers** (`--book FILE`, locked while it runs; written, synced and moved in before each transaction
//!   leaves): its first tokens and their price, gas spent, the block of its last transaction, the position's NFT,
//!   whether it is stopped, every transaction sent and not yet settled (two blocks deep, its block still the chain's).
//!   A start settles those first; one still out there stops it (exit 3). A position of this pool the book does not
//!   name stops it too (exit 3), unless the book names none and `--adopt` is given.
//! * **Its accounting**: the fees its liquidity earned since the manager's checkpoint, as the pool computes them
//!   (floored), and what the manager already owed -- set at each close against the tokens that came in beyond the
//!   principal: a difference is said (`fees_differ`).
//! * **Safety**: nothing is sent, and the book is not written, without `--send` (a switch; without it each step is
//!   simulated and said); flags it does not know are refused; gas bounded (`--max-fee-gwei`, `--max-gas`,
//!   `--max-tx-eth`), and a transaction's worth of ETH kept for the way out; the key read from a regular file of this
//!   user's only it can read, never written out.

use crate::args::Args;
use crate::hex::{hex, unhex};
use crate::rpc::{call_typed, elements, member, Failure};
use crate::uni::{root_at, small, sub, times};
use crate::v3math::{self, W};
use secp256k1::{Message, PublicKey, Secp256k1, SecretKey};
use shard_base::keccak::keccak256;
use shard_base::rlp;
use std::io::{Read as _, Write as _};
use std::time::{Duration, Instant};

/// An answer's bytes at the most (a block with its transactions is under 1 MiB; the unit's memory is 200 MiB).
const MAX_ANSWER: usize = 16 << 20;

/// A question at a JSON-RPC, its answer taken only whole (rpc::call_typed), its failures as words.
fn call(addr: &str, method: &str, params: &[String]) -> Result<String, String> {
    call_typed(addr, method, params, MAX_ANSWER).map_err(|f| match f {
        Failure::Rpc(e) | Failure::Other(e) => e,
    })
}

/// Uniswap v3 on Ethereum mainnet (a fork of it keeps them).
const NPM: &str = "c36442b4a4522e871399cd717abdd847ab11fe88";
const ROUTER: &str = "68b3465833fb72a70ecdf485e0e4c7bd8665fc45";
const FACTORY: &str = "1f98431c8ad98523631ae4a59f267346ea31f984";
const MAX_TICK: i32 = 887_272;
/// Blocks over a transaction's own before it counts as done (its block still the chain's at its height).
const CONFIRM: u64 = 2;
/// What a float's amount is taken down by before it is a minimum (floats of tick roots err by ~1e-13).
/// What the size is taken down by, for the floats that value a position by the price.
const MARGIN: f64 = 1e-9;

// ------------------------------------------------------------------------------------------------- encoding

/// A 256-bit word of an unsigned number (up to 128 bits).
fn w_u(v: u128) -> [u8; 32] {
    let mut w = [0u8; 32];
    w[16..].copy_from_slice(&v.to_be_bytes());
    w
}

/// A 256-bit word of a signed number (two's complement, sign-extended).
fn w_i(v: i128) -> [u8; 32] {
    let mut w = if v < 0 { [0xff; 32] } else { [0; 32] };
    w[16..].copy_from_slice(&v.to_be_bytes());
    w
}

fn w_a(a: &[u8; 20]) -> [u8; 32] {
    let mut w = [0u8; 32];
    w[12..].copy_from_slice(a);
    w
}

const MAX: [u8; 32] = [0xff; 32];

fn sel(sig: &str) -> [u8; 4] {
    keccak256(sig.as_bytes())[..4].try_into().unwrap()
}

/// A call's data: the function's selector, then its arguments' words (static arguments and static tuples in place).
fn data(sig: &str, words: &[[u8; 32]]) -> Vec<u8> {
    let mut d = sel(sig).to_vec();
    for w in words {
        d.extend_from_slice(w);
    }
    d
}

/// A `bytes[]` as the ABI writes it where its offset points: the length, each element's offset, the elements padded.
fn bytes_array(calls: &[Vec<u8>]) -> Vec<u8> {
    let mut d = w_u(calls.len() as u128).to_vec();
    let (mut offs, mut body) = (Vec::new(), Vec::new());
    let head = 32 * calls.len();
    for c in calls {
        offs.push(w_u((head + body.len()) as u128));
        body.extend_from_slice(&w_u(c.len() as u128));
        body.extend_from_slice(c);
        body.resize(body.len() + (32 - c.len() % 32) % 32, 0);
    }
    for o in offs {
        d.extend_from_slice(&o);
    }
    d.extend_from_slice(&body);
    d
}

/// The position manager's `multicall(bytes[])`.
fn multicall(calls: &[Vec<u8>]) -> Vec<u8> {
    let mut d = sel("multicall(bytes[])").to_vec();
    d.extend_from_slice(&w_u(32));
    d.extend_from_slice(&bytes_array(calls));
    d
}

/// The router's `multicall(uint256 deadline, bytes[])`: nothing in it runs after the deadline.
fn multicall_by(deadline: u128, calls: &[Vec<u8>]) -> Vec<u8> {
    let mut d = sel("multicall(uint256,bytes[])").to_vec();
    d.extend_from_slice(&w_u(deadline));
    d.extend_from_slice(&w_u(64));
    d.extend_from_slice(&bytes_array(calls));
    d
}

/// An EIP-1559 transaction.
#[derive(Clone, Debug)]
pub struct Tx {
    pub chain: u64,
    pub nonce: u64,
    pub tip: u128,
    pub max_fee: u128,
    pub gas: u64,
    pub to: [u8; 20],
    pub value: u128,
    pub data: Vec<u8>,
}

impl Tx {
    fn fields(&self, out: &mut Vec<u8>) {
        rlp::put_num(self.chain, out);
        rlp::put_num(self.nonce, out);
        put_be(&self.tip.to_be_bytes(), out);
        put_be(&self.max_fee.to_be_bytes(), out);
        rlp::put_num(self.gas, out);
        rlp::put_bytes(&self.to, out);
        put_be(&self.value.to_be_bytes(), out);
        rlp::put_bytes(&self.data, out);
        rlp::put_list(&[], out); // no access list
    }

    /// What is signed: Keccak-256 of 0x02 and the fields.
    pub fn signing_hash(&self) -> [u8; 32] {
        let mut f = Vec::new();
        self.fields(&mut f);
        let mut l = vec![0x02];
        rlp::put_list(&f, &mut l);
        keccak256(&l)
    }

    /// The signed transaction as it is sent, and its hash. (A recovery id past 1 is not Ethereum's: refused.)
    pub fn signed(&self, key: &SecretKey) -> Result<(Vec<u8>, [u8; 32]), String> {
        let secp = Secp256k1::signing_only();
        let (rec, sig) = secp.sign_ecdsa_recoverable(&Message::from_digest(self.signing_hash()), key).serialize_compact();
        let parity = rec.to_i32();
        if !(0..=1).contains(&parity) {
            return Err(format!("a signature whose recovery id is {parity}"));
        }
        let mut f = Vec::new();
        self.fields(&mut f);
        rlp::put_num(parity as u64, &mut f);
        put_be(&sig[..32], &mut f);
        put_be(&sig[32..], &mut f);
        let mut raw = vec![0x02];
        rlp::put_list(&f, &mut raw);
        let hash = keccak256(&raw);
        Ok((raw, hash))
    }
}

/// A big-endian number as RLP (no leading zeros; zero is the empty string).
fn put_be(be: &[u8], out: &mut Vec<u8>) {
    let skip = be.iter().take_while(|b| **b == 0).count();
    rlp::put_bytes(&be[skip..], out);
}

/// The address a key signs for: the last 20 bytes of Keccak-256 of its public key.
pub fn address_of(key: &SecretKey) -> [u8; 20] {
    let p = PublicKey::from_secret_key(&Secp256k1::signing_only(), key).serialize_uncompressed();
    keccak256(&p[1..])[12..].try_into().unwrap()
}

// ------------------------------------------------------------------------------------------------- the chain

fn quoted(h: &[u8]) -> String {
    format!("\"0x{}\"", hex(h))
}

fn num_of(s: &str) -> Option<u128> {
    let h = s.trim_matches('"').strip_prefix("0x")?;
    u128::from_str_radix(h, 16).ok()
}

fn word_of(s: &str) -> Option<[u8; 32]> {
    let h = s.trim_matches('"').trim_start_matches("0x");
    if h.len() > 64 {
        return None;
    }
    unhex::<32>(&format!("{h:0>64}"))
}

/// A 32-byte word written whole: "0x" and 64 hex digits, nothing shorter padded.
fn word32(s: &str) -> Option<[u8; 32]> {
    let h = s.trim_matches('"').strip_prefix("0x")?;
    (h.len() == 64).then(|| unhex::<32>(h)).flatten()
}

fn word_at(b: &[u8], i: usize) -> Option<[u8; 32]> {
    b.get(32 * i..32 * i + 32)?.try_into().ok()
}

fn uint_at(b: &[u8], i: usize) -> Option<u128> {
    small(&word_at(b, i)?)
}

fn addr_at(b: &[u8], i: usize) -> Option<[u8; 20]> {
    let w = word_at(b, i)?;
    w[..12].iter().all(|x| *x == 0).then(|| w[12..].try_into().unwrap())
}

fn int_at(b: &[u8], i: usize) -> Option<i128> {
    let w = word_at(b, i)?;
    let v = i128::from_be_bytes(w[16..].try_into().unwrap());
    let ext = if v < 0 { 0xff } else { 0 };
    w[..16].iter().all(|x| *x == ext).then_some(v)
}

/// An allowance past 2^95: as good as unlimited (a token that keeps allowances in 96 bits keeps the whole there).
fn ample(w: &[u8]) -> bool {
    w.len() >= 32 && (w[..20].iter().any(|b| *b != 0) || w[20] & 0x80 != 0)
}

/// Text fit to stand inside a JSON string of the log.
fn clean(s: &str) -> String {
    s.chars().map(|c| if c == '"' || c == '\\' || c.is_control() { '\'' } else { c }).take(300).collect()
}

fn opt(c: Option<u128>) -> String {
    c.map_or("null".to_string(), |c| c.to_string())
}

#[derive(Clone, Debug)]
struct Head {
    number: u64,
    time: u64,
    hash: [u8; 32],
    parent: [u8; 32],
    base_fee: Option<u128>,
}

struct Receipt {
    ok: bool,
    gas: u128,
    price: u128,
    block: u64,
    block_hash: [u8; 32],
    logs: Vec<([u8; 20], Vec<[u8; 32]>, Vec<u8>)>,
}

/// What is asked of the chain: the pool's storage at `state`, the rest at `rpc` (one address on a fork, two on the box),
/// and its transactions sent to `send_to` (a private relay, or the RPC).
struct Chain {
    state: String,
    rpc: String,
    send_to: String,
}

impl Chain {
    fn block(at: &str, which: &str) -> Result<Head, String> {
        let r = call(at, "eth_getBlockByNumber", &[format!("\"{which}\""), "false".into()])?;
        Ok(Head {
            number: member(&r, "number").and_then(num_of).ok_or("a block without its number")? as u64,
            time: member(&r, "timestamp").and_then(num_of).ok_or("a block without its time")? as u64,
            hash: member(&r, "hash").and_then(word_of).ok_or("a block without its hash")?,
            parent: member(&r, "parentHash").and_then(word_of).ok_or("a block without its parent")?,
            base_fee: member(&r, "baseFeePerGas").and_then(num_of),
        })
    }

    fn head(&self) -> Result<Head, String> {
        Chain::block(&self.rpc, "latest")
    }

    fn storage(&self, addr: &[u8; 20], slot: &[u8; 32], block: u64) -> Result<[u8; 32], String> {
        let r = call(&self.state, "eth_getStorageAt", &[quoted(addr), quoted(slot), format!("\"0x{block:x}\"")])?;
        word_of(&r).ok_or_else(|| format!("a storage word that does not read: {r}"))
    }

    /// A call, at a block (or the latest).
    fn eth_call(&self, from: &[u8; 20], to: &[u8; 20], data: &[u8], block: Option<u64>) -> Result<Vec<u8>, String> {
        let tx = format!("{{\"from\":{},\"to\":{},\"data\":{}}}", quoted(from), quoted(to), quoted(data));
        let at = block.map_or("\"latest\"".to_string(), |n| format!("\"0x{n:x}\""));
        let r = call(&self.rpc, "eth_call", &[tx, at])?;
        let h = r.trim_matches('"').trim_start_matches("0x");
        let mut out = Vec::new();
        shard_base::put::unhex(h.as_bytes(), &mut out).then_some(out).ok_or_else(|| format!("an answer that does not read: {r}"))
    }

    fn view(&self, to: &[u8; 20], d: &[u8], block: Option<u64>) -> Result<Vec<u8>, String> {
        self.eth_call(&[0; 20], to, d, block)
    }

    fn balance(&self, token: &[u8; 20], who: &[u8; 20], block: Option<u64>) -> Result<u128, String> {
        uint_at(&self.view(token, &data("balanceOf(address)", &[w_a(who)]), block)?, 0).ok_or_else(|| "a balance that does not read".into())
    }

    fn eth_balance(&self, who: &[u8; 20]) -> Result<u128, String> {
        let r = call(&self.rpc, "eth_getBalance", &[quoted(who), "\"latest\"".into()])?;
        num_of(&r).ok_or_else(|| format!("a balance that does not read: {r}"))
    }

    fn nonce(&self, who: &[u8; 20], which: &str) -> Result<u64, String> {
        let r = call(&self.rpc, "eth_getTransactionCount", &[quoted(who), format!("\"{which}\"")])?;
        num_of(&r).and_then(|n| u64::try_from(n).ok()).ok_or_else(|| format!("a nonce that does not read: {r}"))
    }

    fn chain_id(&self) -> Result<u64, String> {
        let r = call(&self.rpc, "eth_chainId", &[])?;
        num_of(&r).and_then(|n| u64::try_from(n).ok()).ok_or_else(|| format!("a chain id that does not read: {r}"))
    }

    fn estimate(&self, from: &[u8; 20], to: &[u8; 20], data: &[u8]) -> Result<u64, String> {
        let tx = format!("{{\"from\":{},\"to\":{},\"data\":{}}}", quoted(from), quoted(to), quoted(data));
        let r = call(&self.rpc, "eth_estimateGas", &[tx])?;
        num_of(&r).and_then(|n| u64::try_from(n).ok()).ok_or_else(|| format!("an estimate that does not read: {r}"))
    }

    /// A signed transaction sent: the hash the node names, or what went wrong (its own error kept apart).
    fn send(&self, raw: &[u8]) -> Result<[u8; 32], Failure> {
        let r = call_typed(&self.send_to, "eth_sendRawTransaction", &[quoted(raw)], MAX_ANSWER)?;
        word32(&r).ok_or_else(|| Failure::Other(format!("a hash that does not read: {r}")))
    }

    /// A transaction's receipt, whole (every field it is read for there and readable), or none yet.
    fn receipt(&self, hash: &[u8; 32]) -> Result<Option<Receipt>, String> {
        let r = call(&self.rpc, "eth_getTransactionReceipt", &[quoted(hash)])?;
        if r.trim() == "null" {
            return Ok(None);
        }
        let need = |k: &str| member(&r, k).ok_or_else(|| format!("a receipt without its {k}"));
        if word32(need("transactionHash")?) != Some(*hash) {
            return Err("a receipt of another transaction".into());
        }
        let n = |k: &str| -> Result<u128, String> { num_of(need(k)?).ok_or_else(|| format!("a receipt whose {k} does not read")) };
        let array = |v: &str| v.trim_start().starts_with('[');
        let mut logs = Vec::new();
        let all = need("logs")?;
        if !array(all) {
            return Err("a receipt whose logs are not a list".into());
        }
        for l in elements(all) {
            let a = member(l, "address").and_then(|x| unhex::<20>(x.trim_matches('"'))).ok_or("a log without its address")?;
            let t = member(l, "topics").filter(|t| array(t)).ok_or("a log without its topics")?;
            let topics = elements(t).into_iter().map(word32).collect::<Option<Vec<_>>>().ok_or("a log's topic does not read")?;
            let mut bytes = Vec::new();
            if !shard_base::put::unhex(member(l, "data").ok_or("a log without its data")?.trim_matches('"').as_bytes(), &mut bytes) {
                return Err("a log's data does not read".into());
            }
            logs.push((a, topics, bytes));
        }
        let status = n("status")?;
        if status > 1 {
            return Err(format!("a receipt whose status is {status}"));
        }
        Ok(Some(Receipt {
            ok: status == 1,
            gas: n("gasUsed")?,
            price: n("effectiveGasPrice")?,
            block: n("blockNumber")? as u64,
            block_hash: word32(need("blockHash")?).ok_or("a receipt whose block hash does not read")?,
            logs,
        }))
    }
}

fn topic(sig: &str) -> [u8; 32] {
    keccak256(sig.as_bytes())
}

/// A mint's receipt: the manager's IncreaseLiquidity -- the NFT, its liquidity, the tokens it took.
fn minted(r: &Receipt) -> Option<(u128, u128, u128, u128)> {
    let (inc, npm) = (topic("IncreaseLiquidity(uint256,uint128,uint256,uint256)"), unhex::<20>(NPM).unwrap());
    let (_, t, d) = r.logs.iter().find(|(a, t, _)| *a == npm && t.first() == Some(&inc))?;
    let id = small(t.get(1)?).filter(|id| *id > 0)?;
    Some((id, uint_at(d, 0)?, uint_at(d, 1)?, uint_at(d, 2)?))
}

/// What a node's own JSON-RPC error to a send says: Some(false) it has the transaction already (sent); Some(true) a
/// refusal that means it never left (checked before anything is passed on: funds, gas, fee, the signature); None
/// anything else -- "nonce too low" and "underpriced" too, which a relay that passed it on and tried again can say of a
/// transaction already in a block.
fn refusal(e: &str) -> Option<bool> {
    member(e, "code")?;
    let msg = member(e, "message")?.trim_matches('"').to_ascii_lowercase();
    if msg.contains("already known") || msg.starts_with("known transaction") || msg.contains("already imported") {
        return Some(false);
    }
    const NEVER: [&str; 6] = ["insufficient funds", "intrinsic gas too low", "less than block base fee", "fee cap less than", "exceeds block gas limit", "invalid sender"];
    NEVER.iter().any(|n| msg.contains(n)).then_some(true)
}

// ------------------------------------------------------------------------------------------------- the pool

/// What the keeper trades, read from the pool and checked against the factory.
#[derive(Clone, Debug)]
struct Pool {
    addr: [u8; 20],
    t0: [u8; 20],
    t1: [u8; 20],
    fee: u32,
    spacing: i32,
    d0: u32,
    d1: u32,
}

fn pool_of(c: &Chain, addr: [u8; 20]) -> Result<Pool, String> {
    let factory = unhex::<20>(FACTORY).unwrap();
    for (name, at) in [("the position manager", NPM), ("the router", ROUTER)] {
        if addr_at(&c.view(&unhex::<20>(at).unwrap(), &data("factory()", &[]), None)?, 0) != Some(factory) {
            return Err(format!("{name} (0x{at}) is not Uniswap v3's here"));
        }
    }
    let ask = |d: &str| c.view(&addr, &data(d, &[]), None);
    let t0 = addr_at(&ask("token0()")?, 0).ok_or("token0 does not read")?;
    let t1 = addr_at(&ask("token1()")?, 0).ok_or("token1 does not read")?;
    let fee = uint_at(&ask("fee()")?, 0).filter(|f| *f < 1_000_000).ok_or("fee does not read")? as u32;
    let spacing = int_at(&ask("tickSpacing()")?, 0).ok_or("tickSpacing does not read")? as i32;
    let theirs = addr_at(&c.view(&factory, &data("getPool(address,address,uint24)", &[w_a(&t0), w_a(&t1), w_u(fee as u128)]), None)?, 0).ok_or("the factory's answer does not read")?;
    if theirs != addr {
        return Err(format!("0x{} is not the factory's pool for its tokens and fee (0x{})", hex(&addr), hex(&theirs)));
    }
    if spacing <= 0 || spacing > 16_384 {
        return Err(format!("a tick spacing of {spacing}"));
    }
    let dec = |t: &[u8; 20]| -> Result<u32, String> { uint_at(&c.view(t, &data("decimals()", &[]), None)?, 0).map(|d| d as u32).filter(|d| *d <= 30).ok_or_else(|| "decimals do not read".into()) };
    Ok(Pool { addr, t0, t1, fee, spacing, d0: dec(&t0)?, d1: dec(&t1)? })
}

/// The pool at one block: its price, tick, and (with a range) that range's fee growth inside.
#[derive(Clone, Debug)]
struct Snap {
    number: u64,
    time: u64,
    hash: [u8; 32],
    parent: [u8; 32],
    /// The pool's root of the price (Q64.96, exact), and its float.
    sqrt: W,
    root: f64,
    tick: i32,
    inside: Option<([u8; 32], [u8; 32])>,
}

fn slot(n: u128) -> [u8; 32] {
    w_u(n)
}

fn plus(base: &[u8; 32], k: u8) -> [u8; 32] {
    let mut s = *base;
    let mut carry = k as u16;
    for b in s.iter_mut().rev() {
        let v = *b as u16 + carry;
        *b = v as u8;
        carry = v >> 8;
        if carry == 0 {
            break;
        }
    }
    s
}

fn now_s() -> u64 {
    shard_base::now_ns() / 1_000_000_000
}

/// A snapshot: every word at one block -- the state endpoint's head, which the RPC holds under the same hash before
/// and after the reads, no older than `stale` seconds when they are done. Asked again (three times) when the head
/// moves between the reads.
fn snapshot(c: &Chain, p: &Pool, range: Option<(i32, i32)>, stale: u64) -> Result<Snap, String> {
    let mut last = String::new();
    for _ in 0..3 {
        let at = Chain::block(&c.state, "latest")?;
        let same = || -> Result<bool, String> { Ok(Chain::block(&c.rpc, &format!("0x{:x}", at.number))?.hash == at.hash) };
        // the state endpoint's own block again (the door answers only its head: one that moved on is not this one)
        let state_same = || Chain::block(&c.state, &format!("0x{:x}", at.number)).map(|b| b.hash == at.hash).unwrap_or(false);
        if !same()? {
            last = format!("block {}: the state's and the RPC's are not one block", at.number);
            std::thread::sleep(Duration::from_millis(400));
            continue;
        }
        let read = || -> Result<Snap, String> {
            let s0 = c.storage(&p.addr, &slot(0), at.number)?;
            let sqrt = W::from_be(&s0[12..]);
            if sqrt.is_zero() {
                return Err("a pool whose price is not set".into());
            }
            let tick = i32::from_be_bytes([s0[9], s0[10], s0[11], 0]) >> 8;
            // its price inside its tick by this tick math (at a tick's root from above, the pool's tick is the one under)
            let inside_tick = sqrt >= v3math::min_sqrt() && sqrt < v3math::max_sqrt() && tick < v3math::MAX_TICK && v3math::sqrt_at(tick).is_some_and(|lo| lo <= sqrt) && v3math::sqrt_at(tick + 1).is_some_and(|hi| sqrt <= hi);
            if !inside_tick {
                return Err(format!("the pool's price is not inside its tick {tick} by this tick math"));
            }
            let inside = match range {
                None => None,
                Some((tl, tu)) => {
                    let (g0, g1) = (c.storage(&p.addr, &slot(1), at.number)?, c.storage(&p.addr, &slot(2), at.number)?);
                    let out = |t: i32| -> Result<([u8; 32], [u8; 32]), String> {
                        let base = keccak256(&[w_i(t as i128), slot(5)].concat());
                        Ok((c.storage(&p.addr, &plus(&base, 1), at.number)?, c.storage(&p.addr, &plus(&base, 2), at.number)?))
                    };
                    let (lo, hi) = (out(tl)?, out(tu)?);
                    let f = |g: &[u8; 32], l: &[u8; 32], h: &[u8; 32]| {
                        let below = if tick >= tl { *l } else { sub(g, l) };
                        let above = if tick < tu { *h } else { sub(g, h) };
                        sub(&sub(g, &below), &above)
                    };
                    Some((f(&g0, &lo.0, &hi.0), f(&g1, &lo.1, &hi.1)))
                }
            };
            Ok(Snap { number: at.number, time: at.time, hash: at.hash, parent: at.parent, sqrt, root: v3math::root_f(sqrt), tick, inside })
        };
        match read() {
            Ok(s) if !same()? || !state_same() => last = format!("block {}: taken back (or passed) while it was read", s.number),
            Ok(s) => {
                let age = now_s().saturating_sub(s.time);
                if age > stale {
                    return Err(format!("the head (block {}) is {age} s old", s.number));
                }
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(format!("no snapshot at one block: {last}"))
}

/// The tokens (raw) a position's liquidity is worth at a root of the price.
fn amounts(liq: f64, root: f64, tl: i32, tu: i32) -> (f64, f64) {
    let (sa, sb) = (root_at(tl), root_at(tu));
    if root <= sa {
        (liq * (sb - sa) / (sa * sb), 0.0)
    } else if root >= sb {
        (0.0, liq * (sb - sa))
    } else {
        (liq * (sb - root) / (root * sb), liq * (root - sa))
    }
}

/// The least each token can be, as the pool computes it (its own integers), anywhere from a price `tol` lower to one `tol`
/// higher: of a mint of the desired amounts `d`, or of a burn of `liq`. A mint's liquidity there is at least the least the
/// manager makes at the interval's two ends (it rises then falls with the price) less a unit; at that liquidity token0
/// is least at the highest price and token1 at the lowest, the pool rounding down. Then a unit under. None where an
/// amount does not fit.
fn minimums(d: Option<(u128, u128)>, liq: u128, sqrt: W, tl: i32, tu: i32, tol: f64) -> Option<(u128, u128)> {
    let (a, b) = (v3math::sqrt_at(tl)?, v3math::sqrt_at(tu)?);
    // the tolerance's ends, put out a hair (a float's square root is not the bound's exact one)
    let (up, down) = (v3math::scaled(sqrt, (1.0 + tol * (1.0 + 1e-6)).sqrt()), v3math::scaled(sqrt, (1.0 - tol * (1.0 + 1e-6)).sqrt()));
    let l = match d {
        Some((d0, d1)) => v3math::liquidity_for(up, a, b, d0, d1)?.min(v3math::liquidity_for(down, a, b, d0, d1)?).min(v3math::liquidity_for(sqrt, a, b, d0, d1)?).checked_sub(1)?,
        None => liq,
    };
    let (x_up, _) = v3math::amounts_at(up, a, b, l, false)?;
    let (_, y_down) = v3math::amounts_at(down, a, b, l, false)?;
    let (x_now, y_now) = v3math::amounts_at(sqrt, a, b, l, false)?;
    Some((x_up.min(x_now).saturating_sub(1), y_down.min(y_now).saturating_sub(1)))
}

/// What a burn of a position's liquidity gives at a snapshot, as the pool computes it.
fn burnt(p: &Pos, s: &Snap) -> Option<(u128, u128)> {
    v3math::amounts_at(s.sqrt, v3math::sqrt_at(p.tl)?, v3math::sqrt_at(p.tu)?, p.liquidity, false)
}

/// The ticks a price `bp` lower is from a price (the farther side: a lower bound `bp` under the price is farther in
/// ticks than an upper one `bp` over it).
fn ticks_for(bp: u32) -> i32 {
    (-(1.0 - bp as f64 / 1e4).ln() / 1.0001f64.ln()).ceil() as i32
}

/// A range of whole spacings around a tick: at least `half` ticks either side, within the ticks v3 allows.
fn range_of(tick: i32, half: i32, spacing: i32) -> Result<(i32, i32), String> {
    let center = tick.div_euclid(spacing) * spacing;
    let k = ((half + spacing - 1) / spacing).max(1);
    let far = |n: i32| n.checked_mul(spacing).ok_or_else(|| "a range past the ticks".to_string());
    let tl = center.checked_sub(far(k)?).ok_or("a range past the ticks")?;
    let tu = center.checked_add(far(k + 1)?).ok_or("a range past the ticks")?;
    let lim = MAX_TICK / spacing * spacing;
    if tl < -lim || tu > lim {
        return Err(format!("[{tl}, {tu}) passes the ticks a pool allows"));
    }
    Ok((tl, tu))
}

/// An amount ("1000", "1000.5") in raw units of a token of `decimals`; nothing else is read.
fn raw_of(s: &str, decimals: u32) -> Option<u128> {
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) || frac.len() > decimals as usize {
        return None;
    }
    let scale = 10u128.checked_pow(decimals)?;
    let w = whole.parse::<u128>().ok()?.checked_mul(scale)?;
    let f = if frac.is_empty() { 0 } else { frac.parse::<u128>().ok()?.checked_mul(10u128.pow(decimals - frac.len() as u32))? };
    w.checked_add(f)
}

// ------------------------------------------------------------------------------------------------- the book

/// A transaction sent and not yet settled: its nonce, hash, what it is, and what it was counted to bring (a close's
/// fees, "fees0/fees1").
#[derive(Clone, Debug, PartialEq)]
struct Pending {
    nonce: u64,
    hash: [u8; 32],
    what: String,
    extra: String,
}

/// What a pending transaction may be.
const WHATS: [&str; 6] = ["approve", "approve_zero", "swap0to1", "swap1to0", "mint", "close"];

/// Whether a text is one object: its outermost braces close only at its end (two books one after the other are not).
pub(crate) fn one_object(s: &str) -> bool {
    let (mut depth, mut in_str, mut esc) = (0i64, false, false);
    let n = s.chars().count();
    for (i, ch) in s.chars().enumerate() {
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
                if depth == 0 && i + 1 != n {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

/// The commas between a list's own items (not those inside them).
fn top_commas(list: &str) -> usize {
    let (mut depth, mut in_str, mut esc, mut n) = (0i64, false, false, 0);
    for ch in list.chars() {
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
            '}' | ']' => depth -= 1,
            ',' if depth == 1 => n += 1,
            _ => {}
        }
    }
    n
}

/// What the keeper remembers across starts.
#[derive(Clone, Debug, Default, PartialEq)]
struct Book {
    chain: u64,
    pool: [u8; 20],
    me: [u8; 20],
    /// The tokens it began with (raw), and the root of the price then.
    begun0: u128,
    begun1: u128,
    begun_root: f64,
    gas_wei: u128,
    /// The block of its last settled transaction: nothing older is read after it.
    acted_at: u64,
    /// The nonce its next transaction takes (another there is a transaction no book names).
    next_nonce: Option<u64>,
    position: Option<u128>,
    /// Its day stop reached: it closes what it holds and opens nothing again (a new book to trade again).
    stopped: bool,
    pending: Vec<Pending>,
}

impl Book {
    fn text(&self) -> String {
        let pend: Vec<String> = self.pending.iter().map(|p| format!("{{\"nonce\":{},\"hash\":\"0x{}\",\"what\":\"{}\",\"extra\":\"{}\"}}", p.nonce, hex(&p.hash), clean(&p.what), clean(&p.extra))).collect();
        format!(
            "{{\"chain\":{},\"pool\":\"0x{}\",\"me\":\"0x{}\",\"begun0\":\"{}\",\"begun1\":\"{}\",\"begun_root\":{:e},\"gas_wei\":\"{}\",\"acted_at\":{},\"next_nonce\":{},\"position\":{},\"stopped\":{},\"pending\":[{}]}}\n",
            self.chain,
            hex(&self.pool),
            hex(&self.me),
            self.begun0,
            self.begun1,
            self.begun_root,
            self.gas_wei,
            self.acted_at,
            self.next_nonce.map_or("null".to_string(), |n| n.to_string()),
            self.position.map_or("null".to_string(), |p| format!("\"{p}\"")),
            self.stopped,
            pend.join(",")
        )
    }

    /// A book read back: one whole object, every field there and readable, or none.
    fn read(text: &str) -> Option<Book> {
        let text = text.trim();
        if !crate::lp::json_whole(text) || !one_object(text) {
            return None;
        }
        // each field once
        const FIELDS: [&str; 12] = ["chain", "pool", "me", "begun0", "begun1", "begun_root", "gas_wei", "acted_at", "next_nonce", "position", "stopped", "pending"];
        if FIELDS.iter().any(|k| text.matches(&format!("\"{k}\":")).count() != 1) {
            return None;
        }
        let s = |k: &str| member(text, k).map(|x| x.trim_matches('"').to_string());
        let mut pending: Vec<Pending> = Vec::new();
        let list = member(text, "pending").filter(|l| l.trim_start().starts_with('['))?;
        // a list of objects, every one read: as many as its commas between them say
        let inner = list.trim().trim_start_matches('[').trim_end_matches(']').trim();
        let items = elements(list);
        if !inner.is_empty() && (!inner.starts_with('{') || items.len() != top_commas(list) + 1) {
            return None;
        }
        for p in items {
            let t = |k: &str| member(p, k).map(|x| x.trim_matches('"').to_string());
            let what = t("what").filter(|w| WHATS.contains(&w.as_str()))?;
            let one = Pending { nonce: t("nonce")?.parse().ok()?, hash: unhex::<32>(&t("hash")?)?, what, extra: t("extra")? };
            if pending.iter().any(|q| q.hash == one.hash || q.nonce == one.nonce) {
                return None;
            }
            pending.push(one);
        }
        Some(Book {
            chain: s("chain")?.parse().ok()?,
            pool: unhex::<20>(&s("pool")?)?,
            me: unhex::<20>(&s("me")?)?,
            begun0: s("begun0")?.parse().ok()?,
            begun1: s("begun1")?.parse().ok()?,
            begun_root: s("begun_root")?.parse().ok().filter(|r: &f64| r.is_finite() && *r > 0.0)?,
            gas_wei: s("gas_wei")?.parse().ok()?,
            acted_at: s("acted_at")?.parse().ok()?,
            next_nonce: match s("next_nonce")?.as_str() {
                "null" => None,
                x => Some(x.parse().ok()?),
            },
            position: match s("position")?.as_str() {
                "null" => None,
                x => Some(x.parse().ok()?),
            },
            stopped: s("stopped")?.parse().ok()?,
            pending,
        })
    }

    /// Written to a new file of its own beside it (never through a link, never over another), synced, moved in, and
    /// the move synced: a machine that stops a moment later still has it.
    fn save(&self, path: &str) -> Result<(), String> {
        use std::os::unix::fs::OpenOptionsExt;
        // a name no file has: tried until one is made new (nothing there is ever removed or written over)
        let mut made = None;
        for i in 0..16u32 {
            let tmp = format!("{path}.{}.{}.{i}.tmp", std::process::id(), shard_base::now_ns());
            match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&tmp) {
                Ok(f) => {
                    made = Some((tmp, f));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{tmp}: {e}")),
            }
        }
        let (tmp, mut f) = made.ok_or_else(|| format!("{path}: no new name beside it"))?;
        if let Err(e) = f.write_all(self.text().as_bytes()).and_then(|_| f.sync_all()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{tmp}: {e}"));
        }
        std::fs::rename(&tmp, path).map_err(|e| format!("{path}: {e}"))?;
        let dir = std::path::Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
        std::fs::File::open(dir).and_then(|d| d.sync_all()).map_err(|e| format!("{}: {e}", dir.display()))
    }
}

// ------------------------------------------------------------------------------------------------- the keeper

/// Where it stands, in token1 (raw): its worth (tokens, position, what it would collect, less gas), what holding its
/// first tokens would be worth, and how far it is behind that (from each token's change, valued).
struct Standing {
    worth: f64,
    held: f64,
    behind: f64,
}

/// A position as the manager holds it at a block.
#[derive(Clone, Debug)]
struct Pos {
    id: u128,
    tl: i32,
    tu: i32,
    liquidity: u128,
    /// The manager's fee-growth checkpoint, and what it already owes.
    last: ([u8; 32], [u8; 32]),
    owed: (u128, u128),
}

impl Pos {
    fn empty(&self) -> bool {
        self.liquidity == 0 && self.owed == (0, 0)
    }

    /// What it would collect at a snapshot of its range: earned since the checkpoint, as the pool computes it
    /// (floored), and owed. None where a count does not fit 128 bits (no count).
    fn due(&self, inside: &([u8; 32], [u8; 32])) -> (Option<u128>, Option<u128>) {
        let e = |g: &[u8; 32], last: &[u8; 32], owed: u128| small(&times(&sub(g, last), self.liquidity)).and_then(|e| e.checked_add(owed));
        (e(&inside.0, &self.last.0, self.owed.0), e(&inside.1, &self.last.1, self.owed.1))
    }
}

/// What stopped the keeper: an error; a step not taken (it would revert, or it reverted: nothing changed but gas);
/// something left out there (a transaction not yet settled, a position no book names).
#[derive(Debug)]
enum Halt {
    Error(String),
    Refused(String),
    Unresolved(String),
}

impl From<String> for Halt {
    fn from(e: String) -> Halt {
        Halt::Error(e)
    }
}

impl From<&str> for Halt {
    fn from(e: &str) -> Halt {
        Halt::Error(e.to_string())
    }
}

struct Keeper {
    c: Chain,
    chain: u64,
    key: SecretKey,
    me: [u8; 20],
    pool: Pool,
    /// Ticks either side.
    half: i32,
    size1: u128,
    tol: f64,
    stop_bp: f64,
    eth_in1: f64,
    send: bool,
    tip: u128,
    max_fee: u128,
    max_gas: u64,
    max_tx_wei: u128,
    stale: u64,
    log: std::fs::File,
    book: Book,
    book_path: String,
    /// The book's position and its range (a position's range never changes).
    nft: Option<(u128, i32, i32)>,
    /// The last block looked at: its number and hash.
    last_block: u64,
    last_hash: [u8; 32],
}

impl Keeper {
    fn note(&mut self, what: &str, fields: &str) {
        let at = shard_base::now_ns() / 1_000_000;
        let _ = writeln!(self.log, "{{\"at_ms\":{at},\"event\":\"{what}\"{}{fields}}}", if fields.is_empty() { "" } else { "," });
        let _ = writeln!(std::io::stdout(), "keep: {what} {fields}");
    }

    /// A line of the log whose writing must not fail unseen (a close's accounting).
    fn note_checked(&mut self, what: &str, fields: &str) -> Result<(), String> {
        let at = shard_base::now_ns() / 1_000_000;
        writeln!(self.log, "{{\"at_ms\":{at},\"event\":\"{what}\",{fields}}}").map_err(|e| format!("the log: {e}"))?;
        let _ = writeln!(std::io::stdout(), "keep: {what} {fields}");
        Ok(())
    }

    /// A change of the book: made on a copy, written (when sending), and only then the book's.
    fn commit(&mut self, change: impl FnOnce(&mut Book)) -> Result<(), String> {
        let mut next = self.book.clone();
        change(&mut next);
        if self.send {
            next.save(&self.book_path)?;
        }
        self.book = next;
        Ok(())
    }

    /// A snapshot still the chain's (its block's hash at the RPC) and still fresh, after what was read at it.
    fn still(&self, s: &Snap) -> Result<(), Halt> {
        if Chain::block(&self.c.rpc, &format!("0x{:x}", s.number))?.hash != s.hash {
            return Err(Halt::Refused(format!("block {} was taken back while it was read", s.number)));
        }
        let age = now_s().saturating_sub(s.time);
        if age > self.stale {
            return Err(Halt::Refused(format!("block {} is {age} s old once read", s.number)));
        }
        Ok(())
    }

    fn npm() -> [u8; 20] {
        unhex::<20>(NPM).unwrap()
    }

    /// The book written -- only when sending: a run that sends nothing changes nothing.
    fn save(&self) -> Result<(), String> {
        if self.send {
            self.book.save(&self.book_path)?;
        }
        Ok(())
    }

    /// What the stop is a part of: what was put at risk, at most what it began with (token1, raw).
    fn base(&self) -> f64 {
        (self.book.begun0 as f64 * self.book.begun_root * self.book.begun_root + self.book.begun1 as f64).min(self.size1 as f64).max(1.0)
    }

    /// The manager's record of a position at a block: its tokens and fee, and the position.
    fn position_at(&self, id: u128, block: Option<u64>) -> Result<(Pos, [u8; 20], [u8; 20], u32), String> {
        let r = self.c.view(&Keeper::npm(), &data("positions(uint256)", &[w_u(id)]), block)?;
        let bad = |what: &str| format!("positions({id}): its {what} does not read");
        let t0 = addr_at(&r, 2).ok_or_else(|| bad("token0"))?;
        let t1 = addr_at(&r, 3).ok_or_else(|| bad("token1"))?;
        let fee = uint_at(&r, 4).ok_or_else(|| bad("fee"))? as u32;
        let tl = int_at(&r, 5).ok_or_else(|| bad("lower tick"))? as i32;
        let tu = int_at(&r, 6).ok_or_else(|| bad("upper tick"))? as i32;
        let liquidity = uint_at(&r, 7).ok_or_else(|| bad("liquidity"))?;
        let last = (word_at(&r, 8).ok_or_else(|| bad("fee growth"))?, word_at(&r, 9).ok_or_else(|| bad("fee growth"))?);
        let owed = (uint_at(&r, 10).ok_or_else(|| bad("tokens owed"))?, uint_at(&r, 11).ok_or_else(|| bad("tokens owed"))?);
        Ok((Pos { id, tl, tu, liquidity, last, owed }, t0, t1, fee))
    }

    /// The live positions of this pool this key holds (with liquidity or something owed): all of them, or an error.
    fn nfts(&self) -> Result<u128, String> {
        uint_at(&self.c.view(&Keeper::npm(), &data("balanceOf(address)", &[w_a(&self.me)]), None)?, 0).ok_or_else(|| "balanceOf does not read".into())
    }

    fn live(&self) -> Result<Vec<u128>, Halt> {
        let npm = Keeper::npm();
        let n = self.nfts()?;
        if n > 200 {
            return Err(Halt::Unresolved(format!("this key holds {n} of the manager's NFTs: past 200 they are not all looked at (a fresh key)")));
        }
        let mut out = Vec::new();
        for i in 0..n {
            let id = uint_at(&self.c.view(&npm, &data("tokenOfOwnerByIndex(address,uint256)", &[w_a(&self.me), w_u(i)]), None)?, 0).ok_or("tokenOfOwnerByIndex does not read")?;
            let (p, t0, t1, fee) = self.position_at(id, None)?;
            if (t0, t1, fee) == (self.pool.t0, self.pool.t1, self.pool.fee) && !p.empty() {
                out.push(id);
            }
        }
        Ok(out)
    }

    /// A snapshot no older than its own last transaction (the state endpoint may trail the RPC by a block or two),
    /// asked again on any failure for 30 s.
    fn fresh(&self, range: Option<(i32, i32)>) -> Result<Snap, String> {
        let mut last = String::new();
        for _ in 0..30 {
            match snapshot(&self.c, &self.pool, range, self.stale) {
                Ok(s) if s.number >= self.book.acted_at => return Ok(s),
                Ok(s) => last = format!("block {} is older than its last transaction's ({})", s.number, self.book.acted_at),
                Err(e) => last = e,
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        Err(format!("no snapshot in 30 s: {last}"))
    }

    /// A transaction's receipt once it is CONFIRM blocks deep and its block is still the chain's at its height; none
    /// while it is not (yet).
    fn confirmed(&self, hash: &[u8; 32]) -> Result<Option<Receipt>, String> {
        let r = match self.c.receipt(hash) {
            Ok(Some(r)) => r,
            Ok(None) => return Ok(None),
            Err(e) => {
                eprintln!("keep: 0x{}: its receipt: {e}", hex(hash));
                return Ok(None);
            }
        };
        if self.c.head()?.number < r.block + CONFIRM || Chain::block(&self.c.rpc, &format!("0x{:x}", r.block))?.hash != r.block_hash {
            return Ok(None);
        }
        Ok(self.c.receipt(hash).ok().flatten().filter(|again| again.block_hash == r.block_hash))
    }

    /// A settled transaction written into the book, in one write: its gas, its block, a mint's NFT (a mint in a block
    /// whose receipt names no NFT is left pending: exit 3).
    fn settled(&mut self, r: &Receipt, p: &Pending) -> Result<(), Halt> {
        let mut minted_id = None;
        if r.ok && p.what == "mint" {
            let Some((id, ..)) = minted(r) else {
                return Err(Halt::Unresolved(format!("mint 0x{}: in a block, its receipt names no NFT", hex(&p.hash))));
            };
            minted_id = Some(id);
        }
        if r.ok && p.what == "close" {
            // its accounting written (and synced) before the book lets the transaction go: a crash between them writes
            // it again at a start
            let Some(id) = self.book.position else {
                return Err(Halt::Unresolved(format!("close 0x{}: settled with no position in the book", hex(&p.hash))));
            };
            let mut it = p.extra.splitn(4, '/');
            let n = |x: Option<&str>| x.and_then(|v| v.parse::<u128>().ok());
            let counted = (n(it.next()), n(it.next()));
            let decreased = it.next() == Some("1");
            match self.account(r, id, counted, decreased, it.next().unwrap_or("")) {
                Ok(true) => {}
                Ok(false) => return Err(Halt::Unresolved(format!("close 0x{}: its receipt names no Collect{} of NFT {id}", hex(&p.hash), if decreased { " or DecreaseLiquidity" } else { "" }))),
                Err(e) => return Err(Halt::Unresolved(format!("close 0x{}: its accounting could not be written: {e}", hex(&p.hash)))),
            }
        }
        let (gas, block, hash, nonce) = (r.gas.saturating_mul(r.price), r.block, p.hash, p.nonce);
        self.commit(|b| {
            if minted_id.is_some() {
                b.position = minted_id;
            }
            b.gas_wei = b.gas_wei.saturating_add(gas);
            b.acted_at = b.acted_at.max(block);
            b.pending.retain(|q| q.hash != hash);
            b.next_nonce = Some(b.next_nonce.unwrap_or(0).max(nonce + 1));
        })
        .map_err(|e| Halt::Unresolved(format!("{} 0x{} settled, and the book could not be written: {e}", p.what, hex(&p.hash))))
    }

    /// A transaction: simulated (a revert: refused), then -- sending -- checked (gas within bounds, a transaction's
    /// worth of ETH left for the way out, a fresh head just before it is signed), written into the book, signed, sent,
    /// and waited for until settled. Not sending: said, nothing sent. A revert is refused; a transaction not settled in
    /// 5 minutes is left in the book, unresolved.
    fn act(&mut self, what: &str, to: [u8; 20], data: Vec<u8>, extra: &str, deadline: Option<u64>) -> Result<Option<Receipt>, Halt> {
        let sim = self.c.eth_call(&self.me, &to, &data, None);
        if !self.send {
            let said = match &sim {
                Ok(_) => "ok".to_string(),
                Err(e) => format!("reverts: {}", clean(e)),
            };
            self.note("would_send", &format!("\"what\":\"{what}\",\"to\":\"0x{}\",\"bytes\":{},\"simulated\":\"{said}\"", hex(&to), data.len()));
            return Ok(None);
        }
        sim.map_err(|e| Halt::Refused(format!("{what}: it would revert: {e}")))?;
        let est = self.c.estimate(&self.me, &to, &data).map_err(|e| Halt::Refused(format!("{what}: no gas estimate: {e}")))?;
        if est > self.max_gas {
            return Err(format!("{what}: it needs {est} gas, past --max-gas").into());
        }
        let gas = (est as u128 * 13 / 10 + 10_000).min(self.max_gas as u128) as u64;
        // its nonce: the one it expects, with nothing of this key's waiting that no book names
        let (nonce, waiting) = (self.c.nonce(&self.me, "latest")?, self.c.nonce(&self.me, "pending")?);
        if waiting != nonce || self.book.next_nonce.is_some_and(|n| n != nonce) {
            return Err(Halt::Unresolved(format!("{what}: this key's nonce is {nonce} ({waiting} with those waiting), not the {:?} its book expects: a transaction no book names", self.book.next_nonce)));
        }
        let eth = self.c.eth_balance(&self.me)?;
        // the head just before signing: fresh, its base fee there and within bounds
        let head = self.c.head()?;
        let age = now_s().saturating_sub(head.time);
        if age > self.stale {
            return Err(format!("{what}: the head is {age} s old").into());
        }
        let base_fee = head.base_fee.ok_or_else(|| format!("{what}: a head without its base fee"))?;
        // its own deadline (in the call) not near: a minute left at least, or it is built again
        if let Some(d) = deadline {
            if head.time + 60 > d {
                return Err(Halt::Refused(format!("{what}: its deadline ({d}) is near at the head's time ({}): built again", head.time)));
            }
        }
        if base_fee > self.max_fee {
            return Err(format!("{what}: the base fee ({} gwei) is past --max-fee-gwei", base_fee / 1_000_000_000).into());
        }
        let max_fee = base_fee.saturating_mul(2).saturating_add(self.tip).min(self.max_fee);
        let cost = (gas as u128).saturating_mul(max_fee);
        if cost > self.max_tx_wei {
            return Err(format!("{what}: it could cost {cost} wei, past --max-tx-eth").into());
        }
        // ETH for itself; and, but for a close, a close's worth kept for the way out
        let need = if what == "close" { cost } else { cost.saturating_add(self.max_tx_wei) };
        if eth < need {
            return Err(format!("{what}: {eth} wei of ETH, {need} needed (itself{})", if what == "close" { "" } else { ", and a close's at --max-tx-eth kept" }).into());
        }
        let tx = Tx { chain: self.chain, nonce, tip: self.tip.min(max_fee), max_fee, gas, to, value: 0, data };
        let (raw, hash) = tx.signed(&self.key)?;
        // in the book before it leaves: a start after a crash knows what may be out there
        let pending = Pending { nonce, hash, what: what.to_string(), extra: extra.to_string() };
        let entry = pending.clone();
        self.commit(|b| b.pending.push(entry)).map_err(|e| format!("{what}: the book could not be written, so nothing was sent: {e}"))?;
        match self.c.send(&raw) {
            Ok(h) if h == hash => {}
            Ok(h) => return Err(Halt::Unresolved(format!("{what}: the node named 0x{} for 0x{}", hex(&h), hex(&hash)))),
            // the node has it already: sent
            Err(Failure::Rpc(e)) if refusal(&e) == Some(false) => {}
            // the node's own refusal, of a kind that means it never left
            Err(Failure::Rpc(e)) if refusal(&e) == Some(true) => {
                self.commit(|b| b.pending.retain(|q| q.hash != hash)).map_err(|w| Halt::Unresolved(format!("{what}: refused by the node ({e}), and the book could not be written: {w}")))?;
                return Err(Halt::Refused(format!("{what}: the node refused it: {e}")));
            }
            // anything else: it may have left
            Err(Failure::Rpc(e) | Failure::Other(e)) => return Err(Halt::Unresolved(format!("{what}: sent? {e} (0x{}, nonce {nonce})", hex(&hash)))),
        }
        let t = Instant::now();
        loop {
            match self.confirmed(&hash) {
                Ok(Some(r)) => {
                    self.settled(&r, &pending)?;
                    self.note("sent", &format!("\"what\":\"{what}\",\"tx\":\"0x{}\",\"block\":{},\"ok\":{},\"gas\":{},\"price_wei\":{}", hex(&hash), r.block, r.ok, r.gas, r.price));
                    if !r.ok {
                        return Err(Halt::Refused(format!("{what}: reverted (0x{})", hex(&hash))));
                    }
                    return Ok(Some(r));
                }
                Ok(None) => {}
                Err(e) => eprintln!("keep: {what}: its receipt: {e}"),
            }
            if t.elapsed() > Duration::from_secs(300) {
                return Err(Halt::Unresolved(format!("{what}: not settled after 5 minutes (0x{}, nonce {nonce})", hex(&hash))));
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Each token approved to the manager and the router (as good as unlimited; a token that wants its allowance set to
    /// zero first gets that), and the allowance read back.
    fn approved(&mut self) -> Result<(), Halt> {
        let (npm, router) = (Keeper::npm(), unhex::<20>(ROUTER).unwrap());
        for t in [self.pool.t0, self.pool.t1] {
            for s in [npm, router] {
                let allowance = |k: &Keeper| k.c.view(&t, &data("allowance(address,address)", &[w_a(&k.me), w_a(&s)]), None);
                let now = allowance(self)?;
                if ample(&now) {
                    continue;
                }
                if now.iter().any(|b| *b != 0) {
                    self.act("approve_zero", t, data("approve(address,uint256)", &[w_a(&s), w_u(0)]), "", None)?;
                }
                self.act("approve", t, data("approve(address,uint256)", &[w_a(&s), MAX]), "", None)?;
                if self.send && !ample(&allowance(self)?) {
                    return Err(format!("0x{}: its allowance did not take", hex(&t)).into());
                }
            }
        }
        Ok(())
    }

    /// A step tried again (three times in all, a few seconds apart) after an error or a refusal (a reading that
    /// failed, a price moved past the tolerance between the reading and the block); never after something unresolved.
    fn again(&mut self, what: &str, mut step: impl FnMut(&mut Keeper) -> Result<(), Halt>) -> Result<(), Halt> {
        let mut tries = 0;
        loop {
            match step(self) {
                Err(Halt::Refused(e) | Halt::Error(e)) if tries < 2 => {
                    tries += 1;
                    self.note("again", &format!("\"what\":\"{what}\",\"why\":\"{}\"", clean(&e)));
                    std::thread::sleep(Duration::from_secs(3));
                }
                r => return r,
            }
        }
    }

    fn open(&mut self) -> Result<(), Halt> {
        self.again("open", |k| k.open_once())
    }

    fn close(&mut self, why: &str) -> Result<(), Halt> {
        self.again("close", |k| k.close_once(why))
    }

    /// Behind holding, in bp of the size, with nothing open (the wallet only); and so stopped, if past the stop.
    fn stop_reached(&mut self) -> Result<bool, Halt> {
        let s = self.fresh(None)?;
        let st = self.standing(&s, None)?;
        // what was read at it still the chain's before the book is changed by it
        self.still(&s)?;
        let behind = st.behind / self.base() * 1e4;
        if behind > self.stop_bp {
            self.commit(|b| b.stopped = true)?;
            self.note("stopped", &format!("\"why\":\"the day stop\",\"block\":{},\"behind_bp\":{behind:.2}", s.number));
        }
        Ok(self.book.stopped)
    }

    /// The position opened around the price: the stop looked at first; the tokens approved; the token held too much of
    /// swapped into the other (inside a deadline, its floor `tol` under the pool's price), the pool read again, then
    /// minted -- at most `size1` at the price, its minimums those of a price moved `tol`.
    fn open_once(&mut self) -> Result<(), Halt> {
        if self.stop_reached()? {
            return Ok(());
        }
        self.approved()?;
        // a new NFT only while every one this key holds is looked at, at a start
        if self.nfts()? >= 200 {
            return Err(Halt::Unresolved("this key holds 200 of the manager's NFTs: a new one would not be looked at (a fresh key)".into()));
        }
        let (p, me) = (self.pool.clone(), self.me);
        let cap = self.size1 as f64 * (1.0 - MARGIN);
        let s = self.fresh(None)?;
        let (tl, tu) = range_of(s.tick, self.half, p.spacing)?;
        let price = s.root * s.root;
        let (b0, b1) = (self.c.balance(&p.t0, &me, Some(s.number))?, self.c.balance(&p.t1, &me, Some(s.number))?);
        self.still(&s)?;
        let worth = (b0 as f64 * price + b1 as f64).min(cap);
        let (u0, u1) = amounts(1.0, s.root, tl, tu);
        let unit = u0 * price + u1;
        if unit <= 0.0 || worth < 1.0 {
            return Err("nothing to put in".into());
        }
        let (want0, want1) = (u0 * worth / unit, u1 * worth / unit);
        let router = unhex::<20>(ROUTER).unwrap();
        let deadline = s.time as u128 + 120;
        let swap = |t_in: &[u8; 20], t_out: &[u8; 20], amount: u128, min_out: u128| {
            let one = data("exactInputSingle((address,address,uint24,address,uint256,uint256,uint160))", &[w_a(t_in), w_a(t_out), w_u(p.fee as u128), w_a(&me), w_u(amount), w_u(min_out), w_u(0)]);
            multicall_by(deadline, &[one])
        };
        let kept = 1.0 - p.fee as f64 / 1e6;
        let mut step = None;
        if b1 as f64 > want1 * 1.001 && (b0 as f64) < want0 {
            let amount = ((b1 as f64 - want1).min((want0 - b0 as f64) * price * 1.01).floor() as u128).min(b1);
            step = Some(("swap1to0", amount, (amount as f64 / price * kept * (1.0 - self.tol)).floor() as u128, p.t1, p.t0));
        } else if b0 as f64 > want0 * 1.001 && (b1 as f64) < want1 {
            let amount = ((b0 as f64 - want0).min((want1 - b1 as f64) / price * 1.01).floor() as u128).min(b0);
            step = Some(("swap0to1", amount, (amount as f64 * price * kept * (1.0 - self.tol)).floor() as u128, p.t0, p.t1));
        }
        if let Some((what, amount, min_out, t_in, t_out)) = step {
            if amount >= 1 << 120 || min_out >= 1 << 120 {
                return Err(format!("{what}: amounts past what is read here ({amount}, {min_out})").into());
            }
            if amount > 0 {
                if min_out == 0 {
                    return Err(format!("{what}: {amount} raw is too little to swap with a floor: nothing done").into());
                }
                self.act(what, router, swap(&t_in, &t_out, amount, min_out), "", Some(deadline as u64))?;
            }
        }
        // after the swap: the stop again (its fee and gas counted), and the NFT count
        if self.send && self.stop_reached()? {
            return Ok(());
        }
        if self.nfts()? >= 200 {
            return Err(Halt::Unresolved("this key holds 200 of the manager's NFTs: a new one would not be looked at (a fresh key)".into()));
        }
        // the pool after the swap: the range and the split from its price; the size kept in whole units
        let s = if self.send { self.fresh(None)? } else { s };
        let (tl, tu) = range_of(s.tick, self.half, p.spacing)?;
        let price = s.root * s.root;
        // (not sending, the swap was not done: what it would have left)
        let (b0, b1) = if self.send { (self.c.balance(&p.t0, &me, Some(s.number))?, self.c.balance(&p.t1, &me, Some(s.number))?) } else { (want0 as u128, want1 as u128) };
        if self.send {
            self.still(&s)?;
        }
        let (u0, u1) = amounts(1.0, s.root, tl, tu);
        let unit = u0 * price + u1;
        let worth = (b0 as f64 * price + b1 as f64).min(cap);
        let (mut d0, mut d1) = (((u0 * worth / unit).floor() as u128).min(b0), ((u1 * worth / unit).floor() as u128).min(b1));
        // what the mint takes of them, as the pool computes it, kept under the size
        let (ra, rb) = (v3math::sqrt_at(tl).ok_or("a range past the ticks")?, v3math::sqrt_at(tu).ok_or("a range past the ticks")?);
        // its worth at the highest price its minimums admit (token0 then dearest), the mint taking at most what is given
        // (and a unit)
        for _ in 0..8 {
            let value = (d0 as f64 + 1.0) * price * (1.0 + self.tol) + d1 as f64 + 1.0;
            if value <= cap {
                break;
            }
            let k = cap / value * (1.0 - 1e-6);
            (d0, d1) = ((d0 as f64 * k).floor() as u128, (d1 as f64 * k).floor() as u128);
        }
        if (d0 as f64 + 1.0) * price * (1.0 + self.tol) + d1 as f64 + 1.0 > cap {
            return Err("a mint whose worth cannot be kept under the size".into());
        }
        // its liquidity's burn read anywhere in its range (all token0 at its foot, all token1 at its top)
        let liq = v3math::liquidity_for(s.sqrt, ra, rb, d0, d1).ok_or("a mint's liquidity past what is read here")?;
        if v3math::amounts_at(ra, ra, rb, liq, false).is_none() || v3math::amounts_at(rb, ra, rb, liq, false).is_none() {
            return Err("a position whose burn would not be read at its range's ends".into());
        }
        if d0 == 0 || d1 == 0 {
            return Err(format!("amounts {d0} and {d1}: no position in range of both tokens to mint").into());
        }
        let (m0, m1) = minimums(Some((d0, d1)), 0, s.sqrt, tl, tu, self.tol).ok_or("a mint's minimums that do not fit")?;
        // both tokens held to a minimum: a mint of one only (the price moved past the range meanwhile) reverts
        if m0 == 0 || m1 == 0 {
            return Err(format!("minimums {m0} and {m1}: too little to mint with both held").into());
        }
        let d = data(
            "mint((address,address,uint24,int24,int24,uint256,uint256,uint256,uint256,address,uint256))",
            &[w_a(&p.t0), w_a(&p.t1), w_u(p.fee as u128), w_i(tl as i128), w_i(tu as i128), w_u(d0), w_u(d1), w_u(m0), w_u(m1), w_a(&me), w_u(s.time as u128 + 120)],
        );
        let Some(r) = self.act("mint", Keeper::npm(), d, "", Some(s.time + 120))? else {
            self.note("would_open", &format!("\"tick\":{},\"tick_lower\":{tl},\"tick_upper\":{tu},\"amount0\":{d0},\"amount1\":{d1},\"min0\":{m0},\"min1\":{m1}", s.tick));
            return Ok(());
        };
        let (id, liq, a0, a1) = minted(&r).ok_or_else(|| Halt::Unresolved("a mint whose receipt names no IncreaseLiquidity".into()))?;
        self.nft = Some((id, tl, tu));
        self.note("opened", &format!("\"id\":{id},\"tick\":{},\"tick_lower\":{tl},\"tick_upper\":{tu},\"liquidity\":{liq},\"amount0\":{a0},\"amount1\":{a1},\"min0\":{m0},\"min1\":{m1}", s.tick));
        Ok(())
    }

    /// A close's receipt set against what was counted: the principal (the manager's DecreaseLiquidity), what came in
    /// (the tokens' own transfers to this key), the fees paid beyond the principal beside those counted.
    fn account(&mut self, r: &Receipt, id: u128, counted: (Option<u128>, Option<u128>), decreased: bool, why: &str) -> Result<bool, String> {
        let (dec, transfer, npm, me) = (topic("DecreaseLiquidity(uint256,uint128,uint256,uint256)"), topic("Transfer(address,address,uint256)"), Keeper::npm(), self.me);
        let collect = topic("Collect(uint256,address,uint256,uint256)");
        if !r.logs.iter().any(|(a, t, _)| *a == npm && t.first() == Some(&collect) && t.get(1) == Some(&w_u(id))) {
            return Ok(false);
        }
        let principal = r.logs.iter().find(|(a, t, _)| *a == npm && t.first() == Some(&dec) && t.get(1) == Some(&w_u(id))).and_then(|(_, _, d)| Some((uint_at(d, 1)?, uint_at(d, 2)?)));
        if decreased && principal.is_none() {
            return Ok(false);
        }
        let (p0, p1) = principal.unwrap_or((0, 0));
        let came = |token: &[u8; 20]| -> u128 { r.logs.iter().filter(|(a, t, _)| a == token && t.first() == Some(&transfer) && t.get(2) == Some(&w_a(&me))).filter_map(|(_, _, d)| uint_at(d, 0)).sum() };
        let (in0, in1) = (came(&self.pool.t0), came(&self.pool.t1));
        let (f0, f1) = (in0.saturating_sub(p0), in1.saturating_sub(p1));
        self.note_checked(
            "closed",
            &format!("\"why\":\"{}\",\"id\":{id},\"block\":{},\"principal0\":{p0},\"principal1\":{p1},\"came0\":{in0},\"came1\":{in1},\"fees0_paid\":{f0},\"fees1_paid\":{f1},\"fees0_counted\":{},\"fees1_counted\":{}", clean(why), r.block, opt(counted.0), opt(counted.1)),
        )?;
        if (Some(f0), Some(f1)) != counted || in0 < p0 || in1 < p1 {
            self.note_checked("fees_differ", &format!("\"id\":{id},\"fees0_paid\":{f0},\"fees0_counted\":{},\"fees1_paid\":{f1},\"fees1_counted\":{}", opt(counted.0), opt(counted.1)))?;
        }
        self.log.sync_data().map_err(|e| format!("the log: {e}"))?;
        Ok(true)
    }

    /// The book's position let go, once it is empty at the RPC's head (a lagging state endpoint's older block is not
    /// enough); found not empty there, nothing older than that head is read after it, and it is refused (kept).
    fn let_go_if_empty(&mut self, id: u128) -> Result<(), Halt> {
        let head = self.c.head()?.number;
        let (now, ..) = self.position_at(id, Some(head))?;
        if !now.empty() {
            self.commit(|b| b.acted_at = b.acted_at.max(head)).map_err(|e| Halt::Unresolved(format!("NFT {id} not empty at block {head}, and the book could not be written: {e}")))?;
            return Err(Halt::Refused(format!("NFT {id} is not empty at block {head} (liquidity {})", now.liquidity)));
        }
        self.commit(|b| b.position = None)?;
        self.nft = None;
        self.note("let_go", &format!("\"id\":{id},\"block\":{head}"));
        Ok(())
    }

    /// Its liquidity taken out and everything owed collected (one transaction; the NFT kept), the minimums those of a
    /// price moved `tol`; what came in set against what the counters said it earned; the NFT read again: let go only
    /// when it is empty (one added to meanwhile is closed again).
    fn close_once(&mut self, why: &str) -> Result<(), Halt> {
        let Some((id, tl, tu)) = self.nft else { return Ok(()) };
        let s = self.fresh(Some((tl, tu)))?;
        let (pos, ..) = self.position_at(id, Some(s.number))?;
        self.still(&s)?;
        if pos.empty() {
            return self.let_go_if_empty(id);
        }
        let counted = pos.due(&s.inside.ok_or("no growth inside read")?);
        // the manager adds the principal to what it owes in 128 bits, unchecked: a sum past them would be lost
        let (x, y) = burnt(&pos, &s).ok_or("a close's amounts that do not fit")?;
        let fits = |p: u128, c: Option<u128>| c.and_then(|c| p.checked_add(c)).and_then(|v| v.checked_add(p / 100)).is_some();
        if !fits(x, counted.0) || !fits(y, counted.1) {
            return Err(Halt::Unresolved(format!("NFT {id}: its principal and fees near 128 bits: not closed in one transaction (a person)")));
        }
        let (m0, m1) = minimums(None, pos.liquidity, s.sqrt, tl, tu, self.tol).ok_or("a close's minimums that do not fit")?;
        let mut calls = Vec::new();
        if pos.liquidity > 0 {
            calls.push(data("decreaseLiquidity((uint256,uint128,uint256,uint256,uint256))", &[w_u(id), w_u(pos.liquidity), w_u(m0), w_u(m1), w_u(s.time as u128 + 120)]));
        }
        calls.push(data("collect((uint256,address,uint128,uint128))", &[w_u(id), w_a(&self.me), w_u(u128::MAX), w_u(u128::MAX)]));
        let extra = format!("{}/{}/{}/{}", opt(counted.0), opt(counted.1), u8::from(pos.liquidity > 0), clean(why).replace('/', " "));
        if self.act("close", Keeper::npm(), multicall(&calls), &extra, Some(s.time + 120))?.is_none() {
            return Ok(());
        }
        // empty now (one added to meanwhile is refused, and closed again)
        self.let_go_if_empty(id)
    }

    /// Where it stands at a snapshot: the wallet's tokens, the position's and what it would collect, at the pool's
    /// price, less gas; and what holding its first tokens would be worth there. Both in token1 (raw), read at the
    /// snapshot's block.
    fn standing(&self, s: &Snap, pos: Option<&Pos>) -> Result<Standing, String> {
        let price = s.root * s.root;
        let at = Some(s.number);
        let (mut t0, mut t1) = (self.c.balance(&self.pool.t0, &self.me, at)?, self.c.balance(&self.pool.t1, &self.me, at)?);
        if let Some(p) = pos {
            let (x, y) = burnt(p, s).ok_or("a position's amounts that do not fit")?;
            let (f0, f1) = p.due(&s.inside.ok_or("no growth inside read")?);
            let add = |a: u128, b: u128, c: u128| a.checked_add(b).and_then(|v| v.checked_add(c)).ok_or_else(|| "tokens past 128 bits".to_string());
            (t0, t1) = (add(t0, x, f0.unwrap_or(0))?, add(t1, y, f1.unwrap_or(0))?);
        }
        // each token's change from what it began with, in integers (a small loss is not lost in two large floats)
        let d = |now: u128, begun: u128| -> Result<f64, String> { Ok((i128::try_from(now).map_err(|_| "tokens past 127 bits")? - i128::try_from(begun).map_err(|_| "tokens past 127 bits")?) as f64) };
        let (d0, d1) = (d(t0, self.book.begun0)?, d(t1, self.book.begun1)?);
        let gas = self.book.gas_wei as f64 * self.eth_in1;
        let held = self.book.begun0 as f64 * price + self.book.begun1 as f64;
        Ok(Standing { worth: held + d0 * price + d1 - gas, held, behind: gas - (d0 * price + d1) })
    }

    /// A pending transaction settled at a start: in a block and settled (a close's accounting written, with what it
    /// was counted to bring); its nonce taken by another and itself nowhere for a minute, or out there (exit 3: a person looks).
    fn settle(&mut self, p: Pending) -> Result<(), Halt> {
        let (began, mut unseen) = (Instant::now(), Instant::now());
        loop {
            if let Some(r) = self.confirmed(&p.hash)? {
                self.note("settled", &format!("\"what\":\"{}\",\"tx\":\"0x{}\",\"ok\":{}", clean(&p.what), hex(&p.hash), r.ok));
                return self.settled(&r, &p);
            }
            // a receipt that does not read is one seen: it is not taken as the transaction's absence
            let seen = !matches!(self.c.receipt(&p.hash), Ok(None));
            if seen {
                unseen = Instant::now();
            }
            if !seen && p.nonce >= self.c.nonce(&self.me, "latest")? {
                return Err(Halt::Unresolved(format!("{} (0x{}, nonce {}) is not in a block: it may still come (if it never left, take it out of {})", p.what, hex(&p.hash), p.nonce, self.book_path)));
            }
            if seen && began.elapsed() > Duration::from_secs(300) {
                return Err(Halt::Unresolved(format!("{} (0x{}) is in a block not settled in 5 minutes", p.what, hex(&p.hash))));
            }
            // its nonce taken, and no receipt for a minute: never dropped here (another transaction of this key's may
            // have taken its place, or the node may not have its receipt yet) -- said, for a person to look
            if unseen.elapsed() > Duration::from_secs(60) {
                return Err(Halt::Unresolved(format!("{} (0x{}, nonce {}): its nonce is taken and it has no receipt: look it up, and if another took its place take it out of {} and set next_nonce there to {}", p.what, hex(&p.hash), p.nonce, self.book_path, p.nonce + 1)));
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    /// The book read back and its transactions settled, or a new one begun -- never over a position it does not name,
    /// nor beside transactions of this key no book names.
    fn start(&mut self, adopt: bool) -> Result<(), Halt> {
        let mut new = false;
        match std::fs::read_to_string(&self.book_path) {
            Ok(text) => {
                let b = Book::read(&text).ok_or_else(|| format!("{}: not a whole book", self.book_path))?;
                if (b.chain, b.pool, b.me) != (self.chain, self.pool.addr, self.me) {
                    return Err(format!("{}: another chain's, pool's or key's book", self.book_path).into());
                }
                self.book = b;
                for p in self.book.pending.clone() {
                    self.settle(p)?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => new = true,
            Err(e) => return Err(format!("{}: {e}", self.book_path).into()),
        }
        let (pending, latest) = (self.c.nonce(&self.me, "pending")?, self.c.nonce(&self.me, "latest")?);
        if pending > latest {
            return Err(Halt::Unresolved(format!("this key has {} transaction(s) waiting no book names", pending - latest)));
        }
        if let Some(n) = self.book.next_nonce.filter(|n| *n != latest) {
            return Err(Halt::Unresolved(format!("this key's nonce is {latest}, its book expects {n}: a transaction no book names")));
        }
        let live = self.live()?;
        let unbooked: Vec<u128> = live.iter().copied().filter(|id| Some(*id) != self.book.position).collect();
        let mut adopted = None;
        if let Some(id) = unbooked.first() {
            if !adopt || self.book.position.is_some() || unbooked.len() > 1 {
                let hint = if self.book.position.is_none() && unbooked.len() == 1 { ": --adopt takes it up" } else { "" };
                return Err(Halt::Unresolved(format!("this key holds positions of this pool the book does not name ({unbooked:?}){hint}")));
            }
            adopted = Some(*id);
            self.book.position = Some(*id);
            self.note("adopted", &format!("\"id\":{id}"));
        }
        if new {
            // what it begins with, all read at one block: the wallet, and an adopted position's tokens and what it would
            // collect (theirs are of what it began with)
            let range = match adopted {
                Some(id) => {
                    let (p, ..) = self.position_at(id, None)?;
                    Some((p.tl, p.tu))
                }
                None => None,
            };
            let s = snapshot(&self.c, &self.pool, range, self.stale)?;
            let at = Some(s.number);
            let (mut b0, mut b1) = (self.c.balance(&self.pool.t0, &self.me, at)?, self.c.balance(&self.pool.t1, &self.me, at)?);
            if let Some(id) = adopted {
                let (p, ..) = self.position_at(id, at)?;
                let (x, y) = burnt(&p, &s).ok_or("a position's amounts that do not fit")?;
                let (f0, f1) = p.due(&s.inside.ok_or("no growth inside read")?);
                let add = |a: u128, b: u128, c: u128| a.checked_add(b).and_then(|v| v.checked_add(c)).ok_or("tokens past 128 bits");
                (b0, b1) = (add(b0, x, f0.unwrap_or(0))?, add(b1, y, f1.unwrap_or(0))?);
            }
            self.still(&s)?;
            self.book = Book { chain: self.chain, pool: self.pool.addr, me: self.me, begun0: b0, begun1: b1, begun_root: s.root, position: self.book.position, ..Book::default() };
        }
        self.book.next_nonce = Some(latest);
        if self.book.begun0 as f64 * self.book.begun_root * self.book.begun_root + self.book.begun1 as f64 <= 0.0 {
            return Err("nothing to begin with: the wallet holds neither token (a book is begun once it does)".into());
        }
        self.save()?;
        if let Some(id) = self.book.position {
            let (p, t0, t1, fee) = self.position_at(id, None)?;
            let owner = addr_at(&self.c.view(&Keeper::npm(), &data("ownerOf(uint256)", &[w_u(id)]), None)?, 0).ok_or("ownerOf does not read")?;
            if owner != self.me || (t0, t1, fee) != (self.pool.t0, self.pool.t1, self.pool.fee) {
                return Err(Halt::Unresolved(format!("NFT {id} of the book is not this key's, or not of this pool")));
            }
            self.nft = Some((id, p.tl, p.tu));
            if p.empty() {
                match self.let_go_if_empty(id) {
                    Ok(()) | Err(Halt::Refused(_)) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }

    /// Block by block: the stop, then the end of the blocks given, then a move.
    fn watch(&mut self, blocks: u64, after: u32) -> Result<(), Halt> {
        if self.book.stopped {
            self.note("stopped", "\"why\":\"the book is stopped (its day stop): what it holds is closed, nothing opened (a new book to trade again)\"");
            return self.close("the book is stopped");
        }
        let (mut seen, mut out_for, mut failing) = (0u64, 0u32, 0u32);
        loop {
            let looked = (|| -> Result<Option<(Option<Pos>, Snap, Standing)>, String> {
                let s = snapshot(&self.c, &self.pool, self.nft.map(|n| (n.1, n.2)), self.stale)?;
                if s.number < self.last_block || (s.number == self.last_block && s.hash == self.last_hash) || s.number < self.book.acted_at {
                    return Ok(None);
                }
                let pos = match self.nft {
                    Some((id, ..)) => Some(self.position_at(id, Some(s.number))?.0),
                    None => None,
                };
                let st = self.standing(&s, pos.as_ref())?;
                // the block still the chain's, and fresh, after the position and the balances were read at it
                if Chain::block(&self.c.rpc, &format!("0x{:x}", s.number))?.hash != s.hash || now_s().saturating_sub(s.time) > self.stale {
                    return Ok(None);
                }
                Ok(Some((pos, s, st)))
            })();
            let (pos, s, st) = match looked {
                Ok(Some(x)) => {
                    failing = 0;
                    x
                }
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
                Err(e) => {
                    failing += 1;
                    self.note("no_reading", &format!("\"why\":\"{}\",\"in_a_row\":{failing}", clean(&e)));
                    if failing >= 60 {
                        return Err(Halt::Unresolved(format!("the chain could not be read 60 times in a row: {e}")));
                    }
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            };
            // out of range counted over blocks in a row only (each the child of the last): a block passed over, or one
            // put in another's place, begins the count again
            let contiguous = s.number == self.last_block + 1 && s.parent == self.last_hash;
            (self.last_block, self.last_hash) = (s.number, s.hash);
            seen += 1;
            // the stop, at every look: open or not
            let (behind, worth, held) = (st.behind / self.base() * 1e4, st.worth, st.held);
            if behind > self.stop_bp {
                // stopped in the book before any close leaves: a start after a crash opens nothing
                self.commit(|b| b.stopped = true)?;
                self.note("stopped", &format!("\"why\":\"the day stop\",\"block\":{},\"behind_bp\":{behind:.2}", s.number));
                return self.close("the day stop");
            }
            let p = match pos {
                Some(p) if p.empty() => {
                    match self.let_go_if_empty(p.id) {
                        Ok(()) | Err(Halt::Refused(_)) => {}
                        Err(e) => return Err(e),
                    }
                    continue;
                }
                Some(p) => p,
                None => {
                    if seen > 1 && seen >= blocks {
                        return Ok(());
                    }
                    self.open()?;
                    if !self.send || self.book.stopped {
                        return Ok(());
                    }
                    out_for = 0;
                    continue;
                }
            };
            let inr = p.tl <= s.tick && s.tick < p.tu;
            out_for = if inr {
                0
            } else if contiguous {
                out_for + 1
            } else {
                1
            };
            self.note("status", &format!("\"block\":{},\"tick\":{},\"in_range\":{inr},\"out_for\":{out_for},\"worth1\":{worth:.0},\"held1\":{held:.0},\"behind_bp\":{behind:.2}", s.number, s.tick));
            if seen >= blocks {
                return self.close("the blocks given ran out");
            }
            if out_for >= after {
                self.close("out of range")?;
                if !self.send {
                    return Ok(());
                }
                self.open()?;
                if self.book.stopped {
                    return Ok(());
                }
                out_for = 0;
            }
        }
    }
}

/// The signing key, from a regular file this user owns and only it can read: opened once (not through a link), the
/// opened file's own metadata checked; and its file's identity (device, inode), that nothing else is written over it.
fn key_from(path: &str) -> Result<(SecretKey, (u64, u64)), String> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let mut f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path).map_err(|e| format!("{path}: {e}"))?;
    let m = f.metadata().map_err(|e| format!("{path}: {e}"))?;
    // SAFETY: getuid has no preconditions and cannot fail
    let uid = unsafe { libc::getuid() };
    if !m.is_file() || m.uid() != uid || m.permissions().mode() & 0o077 != 0 {
        return Err(format!("{path}: not a regular file of this user's that only it can read (chmod 600)"));
    }
    let mut text = String::new();
    f.read_to_string(&mut text).map_err(|e| format!("{path}: {e}"))?;
    let key = unhex::<32>(text.trim().trim_start_matches("0x")).and_then(|k| SecretKey::from_slice(&k).ok()).ok_or_else(|| format!("{path}: not a key"))?;
    Ok((key, (m.dev(), m.ino())))
}

/// The keeper's flags: those that take a value, and the switches.
const VALUED: [&str; 21] = [
    "--pool", "--chain-id", "--key", "--book", "--rpc", "--state", "--send-to", "--half-width", "--size", "--max-size", "--tol-bp", "--recenter-after", "--stop-bp", "--eth-in1", "--blocks", "--log", "--tip-gwei", "--max-fee-gwei", "--max-gas", "--max-tx-eth", "--stale",
];
const SWITCHES: [&str; 2] = ["--send", "--adopt"];

/// Every flag one the keeper knows; a value flag given once (or always the same), with a value; a switch without one.
fn flags_ok(a: &Args) -> Result<(), String> {
    for name in a.names() {
        if SWITCHES.contains(&name) {
            if a.valued(name) {
                return Err(format!("{name} takes no value: give it, or leave it out"));
            }
        } else if VALUED.contains(&name) {
            let all = a.all(name);
            if all.iter().any(|v| v.is_empty() || *v != all[0]) {
                return Err(format!("{name}: one value, given once"));
            }
        } else {
            return Err(format!("{name}: not a flag of keep's (docs/keep.md)"));
        }
    }
    Ok(())
}

/// `evm-shard keep --pool 0xPOOL --chain-id N --key FILE --book FILE --rpc URL [--state URL] [--send-to URL]
/// [--half-width 150] [--size 1000] [--max-size 1000] [--tol-bp 30] [--recenter-after 5] [--stop-bp 300] [--eth-in1 X]
/// [--blocks N] [--log FILE] [--tip-gwei 0.05] [--max-fee-gwei 30] [--max-gas 900000] [--max-tx-eth 0.01] [--stale 60]
/// [--adopt] [--send]` -- exit 0 done, 2 an error or a step refused, 3 something left out there (said).
pub fn run(a: &Args) {
    std::process::exit(match keep(a) {
        Ok(()) => 0,
        Err(Halt::Error(e)) => {
            eprintln!("keep: {e}");
            2
        }
        Err(Halt::Refused(e)) => {
            eprintln!("keep: refused: {e}");
            2
        }
        Err(Halt::Unresolved(e)) => {
            eprintln!("keep: UNRESOLVED: {e}");
            3
        }
    })
}

fn keep(a: &Args) -> Result<(), Halt> {
    flags_ok(a)?;
    let number = |k: &str, d: f64| -> Result<f64, String> {
        match a.get(k) {
            None => Ok(d),
            Some(v) => v.parse::<f64>().ok().filter(|x| x.is_finite() && *x >= 0.0 && *x < 1e30).ok_or_else(|| format!("{k} {v}: a number, not below zero")),
        }
    };
    let rpc = a.get("--rpc").ok_or("--rpc HOST:PORT: the chain's JSON-RPC (on a fork: the fork)")?.to_string();
    let state = a.get("--state").unwrap_or(&rpc).to_string();
    let send_to = a.get("--send-to").unwrap_or(&rpc).to_string();
    let c = Chain { state, rpc, send_to };
    let want: u64 = a.get("--chain-id").and_then(|v| v.parse().ok()).ok_or("--chain-id N: the chain the transactions are for")?;
    let chain = c.chain_id()?;
    if chain != want {
        return Err(format!("the RPC's chain is {chain}, not {want}").into());
    }
    // the relay's chain too (a relay that does not answer it is not sent to)
    if c.send_to != c.rpc {
        let theirs = call(&c.send_to, "eth_chainId", &[]).ok().and_then(|r| num_of(&r));
        if theirs != Some(want as u128) {
            return Err(format!("--send-to {}: its chain is {theirs:?}, not {want}", crate::web::shown(&c.send_to)).into());
        }
    }
    let pool = pool_of(&c, unhex::<20>(a.get("--pool").ok_or("--pool 0xPOOL")?).ok_or("--pool: an address")?)?;
    let key_path = a.get("--key").ok_or("--key FILE: the signing key (hex), a file only its owner reads")?;
    let (key, key_id) = key_from(key_path)?;
    let me = address_of(&key);
    let size1 = raw_of(a.get("--size").unwrap_or("1000"), pool.d1).filter(|x| *x > 0).ok_or("--size: an amount of token1 above zero, in whole units (a point allowed)")?;
    let max1 = raw_of(a.get("--max-size").unwrap_or("1000"), pool.d1).filter(|x| *x > 0).ok_or("--max-size: an amount of token1 above zero, in whole units")?;
    let half_bp = a.get("--half-width").map_or(Some(150u32), |v| v.parse().ok()).filter(|h| (1..=5_000).contains(h)).ok_or("--half-width: 1 to 5000 bp")?;
    let tol = number("--tol-bp", 30.0)? / 1e4;
    if !(0.0001..=0.05).contains(&tol) {
        return Err("--tol-bp: 1 to 500".into());
    }
    // a price moved by the tolerance stays inside the range: a mint's minimums of both tokens are there
    if tol * 1e4 * 2.0 > half_bp as f64 {
        return Err(format!("--tol-bp {} past half of --half-width {half_bp}: a mint's minimums would not hold both tokens", tol * 1e4).into());
    }
    let stop_bp = number("--stop-bp", 300.0)?;
    let after = a.get("--recenter-after").map_or(Some(5u32), |v| v.parse().ok()).filter(|x| *x >= 1).ok_or("--recenter-after: 1 or more blocks")?;
    let blocks = a.get("--blocks").map_or(Some(u64::MAX), |v| v.parse().ok()).filter(|b| *b >= 1).ok_or("--blocks: 1 or more")?;
    let wei = |k: &str, d: f64, unit: f64| -> Result<u128, String> { Ok((number(k, d)? * unit) as u128) };
    let (tip, max_fee, max_tx_wei) = (wei("--tip-gwei", 0.05, 1e9)?, wei("--max-fee-gwei", 30.0, 1e9)?, wei("--max-tx-eth", 0.01, 1e18)?);
    let max_gas = a.get("--max-gas").map_or(Some(900_000u64), |v| v.parse().ok()).filter(|g| (21_000..=30_000_000).contains(g)).ok_or("--max-gas: 21000 to 30000000")?;
    let stale = a.get("--stale").map_or(Some(60u64), |v| v.parse().ok()).filter(|s| *s >= 1).ok_or("--stale: seconds, 1 or more")?;
    let send = a.has("--send");
    // what a wei of gas is worth in token1's raw units, for the stop (USDC and ETH at $3,000: 3e-9)
    let eth_in1 = number("--eth-in1", 0.0)?;
    if send && eth_in1 <= 0.0 {
        return Err("--eth-in1 X: what a wei of gas is worth in token1's raw units (the stop counts gas): needed with --send".into());
    }
    let book_path = a.get("--book").ok_or("--book FILE: what the keeper remembers across starts")?.to_string();
    let log_path = a.get("--log").unwrap_or("keep.log").to_string();
    // the files it writes: each its own, and none of them the key's (by name, and by the file a name is)
    let lock_path = format!("{book_path}.lock");
    use std::os::unix::fs::MetadataExt;
    let id_of = |p: &str| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    // a path as its folder (resolved) and its name: one for a file that is not there yet too
    let canon = |p: &str| {
        let path = std::path::Path::new(p);
        let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
        Some(std::fs::canonicalize(dir).ok()?.join(path.file_name()?))
    };
    if let Ok(m) = std::fs::symlink_metadata(&book_path) {
        if m.file_type().is_symlink() || m.nlink() > 1 {
            return Err(format!("{book_path}: a link (or a file of more than one name): the book is one file of one name").into());
        }
    }
    let files = [key_path, book_path.as_str(), log_path.as_str(), lock_path.as_str()];
    for (i, x) in files.iter().enumerate() {
        for y in &files[i + 1..] {
            let same_file = (id_of(x).is_some() && id_of(x) == id_of(y)) || (canon(x).is_some() && canon(x) == canon(y));
            if x == y || same_file || (i == 0 && id_of(y) == Some(key_id)) {
                return Err(format!("{x} and {y}: one file (the key, the book, the log and the lock are four)").into());
            }
        }
    }
    // one keeper a book, for its whole run
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path).map_err(|e| format!("{lock_path}: {e}"))?;
    use std::os::unix::io::AsRawFd;
    // SAFETY: the descriptor is the lock file's, open for the call
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!("{lock_path}: another keeper keeps this book").into());
    }
    let log = std::fs::OpenOptions::new().create(true).append(true).open(&log_path).map_err(|e| format!("{log_path}: {e}"))?;
    let mut k = Keeper {
        c,
        chain,
        key,
        me,
        pool: pool.clone(),
        half: ticks_for(half_bp),
        size1: size1.min(max1),
        tol,
        stop_bp,
        eth_in1,
        send,
        tip,
        max_fee,
        max_gas,
        max_tx_wei,
        stale,
        log,
        book: Book::default(),
        book_path,
        nft: None,
        last_block: 0,
        last_hash: [0; 32],
    };
    let mode = if send { "sending" } else { "not sending (no --send): nothing sent, the book not written" };
    k.note(
        "begun",
        &format!(
            "\"me\":\"0x{}\",\"chain\":{chain},\"pool\":\"0x{}\",\"token0\":\"0x{}\",\"token1\":\"0x{}\",\"decimals\":[{},{}],\"fee\":{},\"spacing\":{},\"half_width_bp\":{half_bp},\"half_ticks\":{},\"size1\":{},\"tol_bp\":{},\"stop_bp\":{stop_bp},\"mode\":\"{mode}\"",
            hex(&me),
            hex(&pool.addr),
            hex(&pool.t0),
            hex(&pool.t1),
            pool.d0,
            pool.d1,
            pool.fee,
            pool.spacing,
            k.half,
            k.size1,
            tol * 1e4
        ),
    );
    let r = k.start(a.has("--adopt")).and_then(|_| k.watch(blocks, after));
    if r.is_err() {
        if let Some(id) = k.book.position {
            eprintln!("keep: NFT {id} is open: {} names it, and a start takes it up", k.book_path);
        }
    }
    let (g, n, st) = (k.book.gas_wei, opt(k.book.position), k.book.stopped);
    k.note("ended", &format!("\"gas_wei\":{g},\"position\":{n},\"stopped\":{st},\"ok\":{}", r.is_ok()));
    drop(lock);
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};

    #[test]
    fn a_transaction_is_signed_so_that_its_signer_is_recovered() {
        // Hardhat's and anvil's first test key (known to all: test chains only)
        let key = SecretKey::from_slice(&unhex::<32>("ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80").unwrap()).unwrap();
        assert_eq!(hex(&address_of(&key)), "f39fd6e51aad88f6f4ce6ab8827279cfffb92266");
        let tx = Tx { chain: 1, nonce: 7, tip: 50_000_000, max_fee: 2_000_000_000, gas: 210_000, to: [0x11; 20], value: 0, data: vec![1, 2, 3] };
        let (raw, hash) = tx.signed(&key).unwrap();
        assert_eq!((raw[0], keccak256(&raw)), (0x02, hash));
        let (it, rest) = rlp::item(&raw[1..]).unwrap();
        assert!(it.list && rest.is_empty());
        let mut f = it.body;
        let items: Vec<rlp::Item> = std::iter::from_fn(|| rlp::take(&mut f)).collect();
        assert_eq!(items.len(), 12);
        assert_eq!((items[0].uint(), items[1].uint(), items[4].uint()), (Some(1), Some(7), Some(210_000)));
        let parity = items[9].uint().unwrap() as i32;
        assert!(parity <= 1);
        let mut sig = [0u8; 64];
        let (r, s) = (items[10].bytes().unwrap(), items[11].bytes().unwrap());
        sig[32 - r.len()..32].copy_from_slice(r);
        sig[64 - s.len()..].copy_from_slice(s);
        let rs = RecoverableSignature::from_compact(&sig, RecoveryId::from_i32(parity).unwrap()).unwrap();
        let pk = Secp256k1::verification_only().recover_ecdsa(&Message::from_digest(tx.signing_hash()), &rs).unwrap();
        assert_eq!(keccak256(&pk.serialize_uncompressed()[1..])[12..], address_of(&key));
    }

    #[test]
    fn calls_are_written_as_the_abi_writes_them() {
        let d = data("approve(address,uint256)", &[w_a(&[0x22; 20]), MAX]);
        assert_eq!((hex(&d[..4]), d.len()), ("095ea7b3".to_string(), 68));
        assert_eq!(hex(&w_i(-60)[..]), format!("{}{}", "f".repeat(62), "c4"));
        let m = multicall(&[vec![0xaa; 4], vec![0xbb; 36]]);
        assert_eq!(hex(&m[..4]), "ac9650d8");
        let w = |i: usize| u128::from_be_bytes(m[4 + 32 * i + 16..4 + 32 * i + 32].try_into().unwrap());
        assert_eq!((w(0), w(1), w(2), w(3)), (32, 2, 64, 128));
        assert_eq!((w(4), m.len()), (4, 4 + 32 * 4 + 32 + 32 + 32 + 64));
        // the router's: the deadline first, the array at 64
        let r = multicall_by(1_797_000_000, &[vec![0xcc; 4]]);
        assert_eq!(hex(&r[..4]), "5ae401dc");
        let w = |i: usize| u128::from_be_bytes(r[4 + 32 * i + 16..4 + 32 * i + 32].try_into().unwrap());
        assert_eq!((w(0), w(1), w(2), w(3), w(4)), (1_797_000_000, 64, 1, 32, 4));
        // an allowance as good as unlimited: 2^95 and up
        let mut a = [0u8; 32];
        a[20] = 0x80;
        assert!(ample(&a) && ample(&MAX) && !ample(&w_u(u64::MAX as u128)) && !ample(&a[..31]));
        // a quantity is hex with its 0x
        assert_eq!((num_of("\"0x1f\""), num_of("\"1f\""), num_of("0x")), (Some(31), None, None));
    }

    #[test]
    fn a_range_its_tokens_and_its_minimums() {
        assert_eq!(range_of(61_267, 60, 60).unwrap(), (61_200, 61_380));
        assert!(range_of(887_200, 150, 60).is_err() && range_of(-887_200, 150, 60).is_err());
        assert_eq!(range_of(-1, 1, 1).unwrap(), (-2, 1));
        // 150 bp under a price is 152 ticks (151.1, up); 60 bp is 61 (60.2)
        assert_eq!((ticks_for(150), ticks_for(60), ticks_for(1)), (152, 61, 2));
        let (x, y) = amounts(1e6, root_at(-700), -600, 600);
        assert!(x > 0.0 && y == 0.0);
        let (x, y) = amounts(1e6, 1.0, -600, 600);
        assert!((x - y).abs() / y < 1e-6);
        // a mint's minimums: what is used at a price 30 bp either way, never more than what is given
        let at = |t: i32| v3math::sqrt_at(t).unwrap();
        let (d0, d1) = v3math::amounts_at(at(0), at(-600), at(600), 1_000_000_000_000, true).unwrap();
        let (m0, m1) = minimums(Some((d0, d1)), 0, at(0), -600, 600, 0.003).unwrap();
        assert!(m0 < d0 && m1 < d1 && m0 > d0 / 100 * 85 && m1 > d1 / 100 * 85, "{m0} {m1} {d0} {d1}");
        // a withdrawal all in token1 (above the range): its token1 kept to a unit, token0 none
        let (_, y) = v3math::amounts_at(at(700), at(-600), at(600), 1_000_000_000, false).unwrap();
        assert_eq!(minimums(None, 1_000_000_000, at(700), -600, 600, 0.003), Some((0, y - 1)));
        // one just above its range: a price back inside it gives less token1, and the minimum allows that
        let (_, y) = v3math::amounts_at(at(605), at(-600), at(600), 1_000_000_000, false).unwrap();
        let (_, w1) = minimums(None, 1_000_000_000, at(605), -600, 600, 0.003).unwrap();
        assert!(w1 < y / 1000 * 999 && w1 > 0);
        // near the lowest ticks (Codex's case): the pool's burn gives 999,999,999; the minimum is under it
        let (_, w1) = minimums(None, 856_638_512_245_342_133_263_217_205_532, at(-886_460), -886_980, -886_560, 0.003).unwrap();
        assert_eq!(w1, 999_999_998);
        // a full-range position at price 1: its token0 still held to a minimum (Codex's case)
        let (m0, _) = minimums(None, 1_000_000_000_000, at(0), -887_220, 887_220, 0.003).unwrap();
        assert!(m0 > 998_000_000_000, "{m0}");
    }

    #[test]
    fn the_book_reads_back_whole_or_not_at_all() {
        assert_eq!((raw_of("1000", 6), raw_of("1000.5", 6), raw_of("0.000001", 6)), (Some(1_000_000_000), Some(1_000_500_000), Some(1)));
        assert_eq!((raw_of("1_0", 6), raw_of("NaN", 6), raw_of("-1", 6), raw_of("1.0000001", 6), raw_of("", 6), raw_of("1e3", 6)), (None, None, None, None, None, None));
        let b = Book {
            chain: 1,
            pool: [7; 20],
            me: [9; 20],
            begun0: 5,
            begun1: 1_000_000_000,
            begun_root: 1.25e-3,
            gas_wei: 77,
            acted_at: 26_650_388,
            next_nonce: Some(41),
            position: Some(1_424_396),
            stopped: true,
            pending: vec![Pending { nonce: 3, hash: [0xab; 32], what: "close".into(), extra: "12/null/1/out of range".into() }],
        };
        let text = b.text();
        assert_eq!(Book::read(&text), Some(b.clone()));
        let none = Book { position: None, pending: vec![], stopped: false, ..b };
        assert_eq!(Book::read(&none.text()), Some(none.clone()));
        // cut anywhere: no book
        for cut in [text.len() / 3, text.find("\"pending\":[").unwrap() + 11, text.len() - 4] {
            assert_eq!(Book::read(&text[..cut]), None, "{}", &text[..cut]);
        }
        assert_eq!(Book::read("{\"chain\":1}"), None);
        // two books in one file, or a pending list that is not one: no book
        assert_eq!(Book::read(&format!("{}{}", none.text().trim(), text.trim())), None);
        assert_eq!(Book::read(&none.text().replace("\"pending\":[]", "\"pending\":null")), None);
        assert_eq!(Book::read(&text.replace("\"what\":\"close\"", "\"what\":\"transfer\"")), None);
        assert_eq!(Book::read(&text.replace("\"pending\":[{", "\"pending\":[,{")), None);
        assert_eq!(Book::read(&text.replace("\"stopped\":true", "\"stopped\":false,\"stopped\":true")), None);
        // written and read back through its file
        let p = std::env::temp_dir().join(format!("evm-shard-book-{}", std::process::id()));
        b.save(p.to_str().unwrap()).unwrap();
        assert_eq!(Book::read(&std::fs::read_to_string(&p).unwrap()), Some(b));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn only_its_own_flags_and_switches_without_values() {
        let a = |w: &str| Args::of(w.split_whitespace().map(str::to_string));
        assert!(flags_ok(&a("keep --pool 0x1 --send")).is_ok());
        assert!(flags_ok(&a("keep --send false")).is_err());
        assert!(flags_ok(&a("keep --size=10")).is_err());
        assert!(flags_ok(&a("keep --size 10 --size 20")).is_err());
        assert!(flags_ok(&a("keep --size 10 --size 10")).is_ok());
        assert!(flags_ok(&a("keep --size")).is_err());
        let empty = Args::of(["keep", "--send", ""].into_iter().map(str::to_string));
        assert!(flags_ok(&empty).is_err(), "--send \"\" is a value given");
    }
}
