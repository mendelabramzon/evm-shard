//! `evm-shard pools`: which Uniswap v3 and v4 pools trade two tokens of a list against each other -- found in the
//! exchanges' own storage, proved, with no indexer and no event read.
//!
//! * **v3**: the factory keeps `getPool[token][token][fee] -> pool`. The factory's whole storage is taken (150,000
//!   slots, half a second) and every pair of the list is looked up under every fee the factory has enabled (the
//!   enabled fees are found by asking the copy about every fee there can be). Complete: a v3 pool exists only if
//!   the factory made it.
//! * **v4**: one contract, the PoolManager, holds every pool under `pools[id]`, the id being the hash of the pool's
//!   key (the two tokens, the fee, the tick spacing, a hooks contract). Its whole storage is taken (1.8M slots) and
//!   every pair is tried under a grid of fees and tick spacings WITHOUT hooks. Not complete: a pool with a hooks
//!   contract, or with a fee off the grid, cannot be found without knowing its key -- that takes the exchange's
//!   `Initialize` events once, from any source: a key that is claimed is checked here against the proved storage.
//!
//! Where the mappings lie in each contract's storage is not taken on trust either: it is found by looking for a pool
//! everybody knows (USDC/WETH 0.05% on v3; ETH/USDC 0.05% on v4).
//!
//! `--tokens FILE`: a line a token -- symbol, address, then anything. Tokens that are no contract on this chain are
//! left out (proved). `--out FILE`: the pools as `watch --contracts` takes them.

use crate::args::Args;
use crate::hex::{hex, unhex};
use crate::peers::head_of;
use crate::pool::Pool;
use crate::sync::{self, Miss};
use crate::watch::{whole, with, Watched};
use shard_base::keccak::keccak256;
use shard_net::Peer;
use shard_state::bal::word;
use shard_state::Contract;
use std::io::Write;

pub const V3_FACTORY: &str = "1f98431c8ad98523631ae4a59f267346ea31f984";
pub const V4_POOL_MANAGER: &str = "000000000004444c5dc75cb358380d2e3de08a90";
const USDC: &str = "a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
const WETH: &str = "c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
const V3_USDC_WETH_500: &str = "88e6a0c2ddd26feeb64f039a2c41296fcb3f5640";

fn num(n: u64) -> [u8; 32] {
    word(&n.to_be_bytes())
}

/// Where `map[key]` lies, for a mapping at `slot`: Keccak-256 of the key and the slot, a word each.
pub fn map_slot(key: &[u8; 32], slot: &[u8; 32]) -> [u8; 32] {
    let mut b = [0u8; 64];
    b[..32].copy_from_slice(key);
    b[32..].copy_from_slice(slot);
    keccak256(&b)
}

/// `getPool[a][b][fee]` of a v3 factory whose mapping is at `slot` (`None`: no such pool).
fn v3_pool(factory: &Contract, slot: u8, a: &[u8; 20], b: &[u8; 20], fee: u32) -> Option<[u8; 20]> {
    let at = map_slot(&num(fee as u64), &map_slot(&word(b), &map_slot(&word(a), &num(slot as u64))));
    let v = factory.slot(&at);
    (v != [0u8; 32]).then(|| v[12..].try_into().unwrap())
}

/// A v4 pool's id: Keccak-256 of its key -- the two tokens in order, the fee, the tick spacing, the hooks contract.
pub fn v4_id(c0: &[u8; 20], c1: &[u8; 20], fee: u32, spacing: u32, hooks: &[u8; 20]) -> [u8; 32] {
    let mut b = [0u8; 160];
    b[12..32].copy_from_slice(c0);
    b[44..64].copy_from_slice(c1);
    b[64..96].copy_from_slice(&num(fee as u64));
    b[96..128].copy_from_slice(&num(spacing as u64));
    b[140..160].copy_from_slice(hooks);
    keccak256(&b)
}

/// Where a v4 pool's state begins in the PoolManager (its first word: price and tick; the liquidity three on).
pub fn v4_state(id: &[u8; 32], slot: u8) -> [u8; 32] {
    map_slot(id, &num(slot as u64))
}

/// The word `n` after `at`.
pub fn after(at: &[u8; 32], n: u8) -> [u8; 32] {
    let mut w = *at;
    let (sum, carry) = w[31].overflowing_add(n);
    w[31] = sum;
    if carry {
        for b in w[..31].iter_mut().rev() {
            *b = b.wrapping_add(1);
            if *b != 0 {
                break;
            }
        }
    }
    w
}

/// Fees of a v4 pool that are tried, in hundredths of a basis point: every one up to 0.1%, then every 0.005% up to
/// 1%; and the tick spacings tried with each.
fn v4_grid() -> (Vec<u32>, [u32; 9]) {
    let mut fees: Vec<u32> = (0..=1000).collect();
    fees.extend((1050..=10_000).step_by(50));
    (fees, [1, 2, 5, 10, 20, 50, 60, 100, 200])
}

struct Token {
    symbol: String,
    address: [u8; 20],
    /// One of `--majors`: its pools with every other token are looked for, not only with its own kind.
    major: bool,
}

fn tokens_of(file: &str, major: bool) -> Vec<Token> {
    let text = std::fs::read_to_string(file).unwrap_or_else(|e| crate::die(&format!("{file}: {e}")));
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            Some(Token { symbol: f.next()?.to_string(), address: unhex(f.next()?)?, major })
        })
        .collect()
}

pub fn run(a: &Args) {
    let mut pool = Pool::new(a);
    let file = a.get("--tokens").unwrap_or_else(|| crate::die("--tokens FILE: a line a token, its symbol and its address"));
    // --majors FILE: tokens whose pools with EVERY listed token are looked for. --only-majors: no pair without one
    // (the pairs of --tokens among themselves were found another time)
    let mut listed = tokens_of(file, false);
    if let Some(majors) = a.get("--majors") {
        let majors = tokens_of(majors, true);
        listed.retain(|t| !majors.iter().any(|m| m.address == t.address));
        listed.extend(majors);
    }
    let only_majors = a.has("--only-majors");
    let wanted = |x: &Token, y: &Token| x.major || y.major || !only_majors;
    let good = |p: &Peer| p.snap >= 1;
    let Some(mut peer) = pool.session(&good) else { crate::die(&format!("no node that speaks snap ({})", pool.said())) };
    let head = with(&mut pool, &mut peer, &good, head_of).unwrap_or_else(|m| crate::die(&format!("no head: {m}")));
    let fail = |what: &str, m: Miss, pool: &Pool| -> ! { crate::die(&format!("{what}: {m} ({})", pool.said())) };
    println!("block {}: {} tokens listed", head.number, listed.len());

    // the tokens that are contracts on this chain
    let (root, mut tokens) = (head.state_root, Vec::new());
    for group in listed.chunks(40) {
        let keys: Vec<[u8; 32]> = group.iter().map(|t| keccak256(&t.address)).collect();
        let (accounts, _) = with(&mut pool, &mut peer, &good, |p| sync::block(p, &root, &keys, None)).unwrap_or_else(|m| fail("the tokens' accounts", m, &pool));
        for (t, (acct, _)) in group.iter().zip(accounts) {
            // (the address of all zeros is the chain's own coin: no contract, and v4 trades it)
            if t.address == [0u8; 20] || acct.is_some_and(|x| x.has_code()) {
                tokens.push(Token { symbol: t.symbol.clone(), address: t.address, major: t.major });
            } else {
                println!("  {} 0x{}: no contract at this address on this chain (proved): left out", t.symbol, hex(&t.address));
            }
        }
    }
    tokens.sort_by_key(|t| t.address);
    let pairs = tokens.iter().enumerate().map(|(i, x)| tokens[i + 1..].iter().filter(|y| wanted(x, y)).count()).sum::<usize>();
    println!("{} of them are contracts here (or the chain's coin): {pairs} pairs looked for", tokens.len());
    let chunk = a.num("--chunk", 2 << 20);
    let mut out: Vec<String> = Vec::new();

    // v3: the factory, whole
    let mut factory = Watched::new(unhex(V3_FACTORY).unwrap(), "uniswap-v3-factory");
    whole(&mut pool, &mut peer, &good, &head, &mut factory, chunk).unwrap_or_else(|m| fail("the v3 factory", m, &pool));
    let c = &factory.c;
    let (usdc, weth, known): ([u8; 20], [u8; 20], [u8; 20]) = (unhex(USDC).unwrap(), unhex(WETH).unwrap(), unhex(V3_USDC_WETH_500).unwrap());
    let Some(pools_at) = (0..32u8).find(|s| v3_pool(c, *s, &usdc, &weth, 500) == Some(known)) else { crate::die("the v3 factory's getPool is not where a mapping would be") };
    let Some(fees_at) = (0..32u8).find(|s| c.slot(&map_slot(&num(500), &num(*s as u64))) == num(10)) else { crate::die("the v3 factory's fee table is not where a mapping would be") };
    // every fee there can be (a fee is under a million): those the factory has a tick spacing for
    let fees: Vec<(u32, u64)> = (1..1_000_000u32)
        .filter_map(|fee| {
            let v = c.slot(&map_slot(&num(fee as u64), &num(fees_at as u64)));
            (v != [0u8; 32]).then(|| (fee, u64::from_be_bytes(v[24..].try_into().unwrap())))
        })
        .collect();
    println!("v3: getPool at slot {pools_at}, the fee table at slot {fees_at}; fees enabled (fee: tick spacing): {}", fees.iter().map(|(f, s)| format!("{f}: {s}")).collect::<Vec<_>>().join(", "));
    let mut v3 = 0;
    for (i, t0) in tokens.iter().enumerate() {
        for t1 in tokens[i + 1..].iter().filter(|t1| wanted(t0, t1) && t0.address != [0u8; 20]) {
            for (fee, _) in &fees {
                if let Some(addr) = v3_pool(c, pools_at, &t0.address, &t1.address, *fee) {
                    out.push(format!("0x{}=v3-{}-{}-{fee}", hex(&addr), t0.symbol, t1.symbol));
                    v3 += 1;
                }
            }
        }
    }
    println!("v3: {v3} pools trade two of the tokens");

    // v4: the PoolManager, whole
    let manager_address: [u8; 20] = unhex(V4_POOL_MANAGER).unwrap();
    let mut manager = Watched::new(manager_address, "uniswap-v4");
    whole(&mut pool, &mut peer, &good, &head, &mut manager, chunk).unwrap_or_else(|m| fail("the v4 PoolManager", m, &pool));
    let c = &manager.c;
    let eth_usdc = v4_id(&[0u8; 20], &usdc, 500, 10, &[0u8; 20]);
    let Some(state_at) = (0..32u8).find(|s| c.slot(&v4_state(&eth_usdc, *s)) != [0u8; 32]) else { crate::die("the v4 PoolManager's pools are not where a mapping would be") };
    let ((grid_fees, spacings), mut v4, t0) = (v4_grid(), 0, std::time::Instant::now());
    for (i, a0) in tokens.iter().enumerate() {
        for a1 in tokens[i + 1..].iter().filter(|a1| wanted(a0, a1)) {
            for fee in &grid_fees {
                for spacing in &spacings {
                    let id = v4_id(&a0.address, &a1.address, *fee, *spacing, &[0u8; 20]);
                    if c.slot(&v4_state(&id, state_at)) != [0u8; 32] {
                        out.push(format!("v4:{}=v4-{}-{}-{fee}-{spacing}", hex(&id), a0.symbol, a1.symbol));
                        v4 += 1;
                    }
                }
            }
        }
    }
    println!(
        "v4: pools at slot {state_at}; {v4} pools without hooks trade two of the tokens ({} keys tried in {:.0} s)",
        pairs * grid_fees.len() * spacings.len(),
        t0.elapsed().as_secs_f64()
    );
    if v4 > 0 {
        out.push(format!("0x{}=uniswap-v4", hex(&manager_address)));
    }
    match a.get("--out") {
        Some(path) => {
            let mut f = std::fs::File::create(path).unwrap_or_else(|e| crate::die(&format!("{path}: {e}")));
            writeln!(f, "# pools of two listed tokens, found at block {} in the exchanges' own storage (evm-shard pools)", head.number).and_then(|_| f.write_all((out.join("\n") + "\n").as_bytes())).unwrap_or_else(|e| crate::die(&format!("{path}: {e}")));
            println!("{} lines written to {path}", out.len());
        }
        None => println!("{}", out.join("\n")),
    }
    println!("{}", pool.said());
    peer.leave();
}

/// `evm-shard v4-ids --rpc ADDR --ids FILE --tokens FILE [--majors FILE --only-majors] [--known FILE]`: v4 pools whose
/// keys are not on the grid `pools` tries -- a hooks contract, a fee of its own -- found from their ids, which
/// whoever saw them created has (cochain keeps them: a line a pool, `chain id currency0 currency1`). A pool of two
/// listed tokens is taken if the node's door says the PoolManager holds it (its first word is not zero). Its fee is
/// read from that word. Each found is printed as a `v4:ID=name` line (`--out FILE`: written there). The ids file is
/// taken at its word for which two tokens a pool trades (a pool's key cannot be read back from its id); a door that
/// does not answer stops it, and nothing is written.
pub fn v4_ids(a: &Args) {
    let door = a.get("--rpc").unwrap_or("127.0.0.1:8547");
    let file = a.get("--ids").unwrap_or_else(|| crate::die("--ids FILE: v4 pools by id (chain, id, currency0, currency1)"));
    let mut tokens = tokens_of(a.get("--tokens").unwrap_or_else(|| crate::die("--tokens FILE")), false);
    if let Some(majors) = a.get("--majors") {
        let majors = tokens_of(majors, true);
        tokens.retain(|t| !majors.iter().any(|m| m.address == t.address));
        tokens.extend(majors);
    }
    let only_majors = a.has("--only-majors");
    let known = a.get("--known").map(|f| std::fs::read_to_string(f).unwrap_or_else(|e| crate::die(&format!("{f}: {e}")))).unwrap_or_default().to_ascii_lowercase();
    let chain = a.num("--network", 1).to_string();
    let manager = format!("\"0x{V4_POOL_MANAGER}\"");
    let (mut asked, mut found, mut out) = (0, 0, Vec::new());
    let text = std::fs::read_to_string(file).unwrap_or_else(|e| crate::die(&format!("{file}: {e}")));
    for l in text.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 4 || f[0] != chain {
            continue;
        }
        let (Some(id), Some(c0), Some(c1)) = (unhex::<32>(f[1]), unhex::<20>(f[2]), unhex::<20>(f[3])) else { continue };
        let (Some(t0), Some(t1)) = (tokens.iter().find(|t| t.address == c0), tokens.iter().find(|t| t.address == c1)) else { continue };
        if (only_majors && !t0.major && !t1.major) || known.contains(&hex(&id)) {
            continue;
        }
        asked += 1;
        let slot = format!("\"0x{}\"", hex(&v4_state(&id, 6)));
        let word = crate::rpc::call(door, "eth_getStorageAt", &[manager.clone(), slot]).unwrap_or_else(|e| crate::die(&format!("the door: {e}")));
        let Some(w) = unhex::<32>(word.trim_matches('"').trim_start_matches("0x")) else { crate::die(&format!("the door's answer is not a word: {word}")) };
        if w == [0u8; 32] {
            continue;
        }
        found += 1;
        // the first word: price (160 bits), tick (24), the protocol's fee (24), the pool's fee (24)
        let fee = u32::from_be_bytes([0, w[3], w[4], w[5]]);
        out.push(format!("v4:{}=v4-{}-{}-{fee}-k{}", hex(&id), t0.symbol, t1.symbol, hex(&id[..4])));
    }
    println!("{asked} pools of two listed tokens asked of the door; {found} held");
    match a.get("--out") {
        Some(p) => std::fs::write(p, out.join("\n") + "\n").unwrap_or_else(|e| crate::die(&format!("{p}: {e}"))),
        None => println!("{}", out.join("\n")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_a_pool_lies_in_a_factory_and_in_the_pool_manager() {
        let (a, b, pool_addr): ([u8; 20], [u8; 20], [u8; 20]) = ([0x11; 20], [0x22; 20], [0x33; 20]);
        // a factory whose getPool is at slot 5: the pool written under both orders of its tokens, as the factory does
        let mut f = Contract::new([1; 20]);
        for (x, y) in [(&a, &b), (&b, &a)] {
            let at = map_slot(&num(500), &map_slot(&word(y), &map_slot(&word(x), &num(5))));
            f.set_slot(&at, &pool_addr);
        }
        assert_eq!(v3_pool(&f, 5, &a, &b, 500), Some(pool_addr));
        assert_eq!(v3_pool(&f, 5, &b, &a, 500), Some(pool_addr));
        assert_eq!((v3_pool(&f, 5, &a, &b, 3000), v3_pool(&f, 4, &a, &b, 500)), (None, None));
        // a mapping's place: the key, then the slot, hashed
        let mut both = [0u8; 64];
        both[31] = 7;
        both[63] = 5;
        assert_eq!(map_slot(&num(7), &num(5)), keccak256(&both));
        // a v4 key is five words; its id their hash
        let id = v4_id(&a, &b, 100, 1, &[0u8; 20]);
        let mut key = [0u8; 160];
        key[12..32].copy_from_slice(&a);
        key[44..64].copy_from_slice(&b);
        key[95] = 100;
        key[127] = 1;
        assert_eq!(id, keccak256(&key));
        assert_ne!(id, v4_id(&a, &b, 100, 1, &[9u8; 20]));
        // the words after a place, carrying
        let mut w = [0u8; 32];
        w[31] = 0xfe;
        assert_eq!(after(&w, 3)[30..], [1, 1]);
        assert_eq!(after(&num(6), 3), num(9));
        let (fees, spacings) = v4_grid();
        assert!(fees.contains(&100) && fees.contains(&500) && fees.contains(&3000) && fees.contains(&10_000) && spacings.contains(&60));
    }
}
