//! What is held, kept in a file: a restart begins from it instead of from the network.
//!
//! The file is one state: every held contract as of one block -- its account, its code, every slot. However old it
//! is when read back, it is brought to the chain's head by the same walk that follows blocks, which needs nothing but
//! the two roots: what changed since is asked for, the rest is already here.
//!
//! ```text
//! "EVMSHARD1\n" | chain u64 | number u64 | hash [32] | state_root [32] | contracts u32
//! a contract:  address [20] | nonce u64 | balance_len u8 | balance | storage_root [32] | code_hash [32]
//!              | code_len u32 | code | slots u64 | slots x ( key [32] | value_len u8 | value )
//! at the end:  Keccak-256 of all that came before
//! ```
//! Little endian. A slot's key and value are the trie's own (the hash of its number; its value's RLP). The file is
//! written beside its place and moved there whole; one that does not end in its own hash is not read, and a contract
//! whose slots do not make its storage root is left out (it is taken from the network again).

use crate::chain::Block;
use shard_base::keccak::{keccak256, Keccak};
use shard_state::{Account, Contract};
use std::io::{BufReader, Read, Write};

const MAGIC: &[u8; 10] = b"EVMSHARD1\n";

/// The state as its file has it, but for the hash at its end: `contracts` as of `head`; and how many slots they have. It is copied out
/// in one go, some hundred milliseconds for some millions of slots: what takes seconds after that, the hash and the disk
/// ([`write`]), may be done while the next blocks are followed already.
pub fn copy<'a>(chain: u64, head: &Block, contracts: impl Iterator<Item = &'a Contract> + Clone, count: usize) -> (Vec<u8>, u64) {
    let size = |c: &Contract| 150 + c.code.len() + c.storage.len() * (32 + 1 + 33);
    let mut f = Vec::with_capacity(100 + contracts.clone().map(size).sum::<usize>());
    f.extend_from_slice(MAGIC);
    f.extend_from_slice(&chain.to_le_bytes());
    f.extend_from_slice(&head.number.to_le_bytes());
    f.extend_from_slice(&head.hash);
    f.extend_from_slice(&head.state_root);
    f.extend_from_slice(&(count as u32).to_le_bytes());
    let mut slots = 0u64;
    for c in contracts {
        f.extend_from_slice(&c.address);
        f.extend_from_slice(&c.account.nonce.to_le_bytes());
        f.push(c.account.balance.len() as u8);
        f.extend_from_slice(&c.account.balance);
        f.extend_from_slice(&c.account.storage_root);
        f.extend_from_slice(&c.account.code_hash);
        f.extend_from_slice(&(c.code.len() as u32).to_le_bytes());
        f.extend_from_slice(&c.code);
        f.extend_from_slice(&(c.storage.len() as u64).to_le_bytes());
        c.storage.each(&mut |k, v| {
            f.extend_from_slice(k);
            f.push(v.len() as u8);
            f.extend_from_slice(v);
        });
        slots += c.storage.len() as u64;
    }
    (f, slots)
}

/// Writes a state ([`copy`]) with its hash at its end, beside its place, and moves it there whole.
pub fn write(path: &str, state: &[u8]) -> std::io::Result<()> {
    let tmp = format!("{path}.tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(state)?;
    f.write_all(&keccak256(state))?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

struct Reading<R: Read> {
    r: R,
    h: Keccak,
}

impl<R: Read> Reading<R> {
    fn take(&mut self, n: usize) -> std::io::Result<Vec<u8>> {
        let mut b = vec![0u8; n];
        self.r.read_exact(&mut b)?;
        self.h.update(&b);
        Ok(b)
    }
    fn arr<const N: usize>(&mut self) -> std::io::Result<[u8; N]> {
        Ok(self.take(N)?.try_into().unwrap())
    }
    fn u64(&mut self) -> std::io::Result<u64> {
        Ok(u64::from_le_bytes(self.arr()?))
    }
}

/// What a file held: the block it was written at (number, hash, state root) and its contracts.
pub struct Loaded {
    pub number: u64,
    pub hash: [u8; 32],
    pub state_root: [u8; 32],
    pub contracts: Vec<Contract>,
    /// Contracts whose slots did not make their storage root: left out.
    pub broken: usize,
}

fn bad(why: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, why.to_string())
}

/// Reads the state a file holds (of `chain`). Every contract's storage is rebuilt and held to its own root: the
/// slots read first, the file's own hash checked, then the tries built at once and hashed on threads (the largest
/// contracts' subtrees on threads of their own).
pub fn load(path: &str, chain: u64) -> std::io::Result<Loaded> {
    let mut f = Reading { r: BufReader::with_capacity(1 << 20, std::fs::File::open(path)?), h: Keccak::new() };
    if f.take(MAGIC.len())? != MAGIC {
        return Err(bad("not a state of evm-shard's"));
    }
    if f.u64()? != chain {
        return Err(bad("the state of another chain"));
    }
    let (number, hash, state_root, n) = (f.u64()?, f.arr()?, f.arr()?, u32::from_le_bytes(f.arr()?));
    type Leaves = Vec<(Box<[u8]>, Box<[u8]>)>;
    let mut read: Vec<(Contract, Leaves)> = Vec::with_capacity((n as usize).min(4096));
    for _ in 0..n {
        let mut c = Contract::new(f.arr()?);
        let nonce = f.u64()?;
        let len = f.arr::<1>()?[0] as usize;
        let balance = f.take(len)?;
        c.account = Account { nonce, balance, storage_root: f.arr()?, code_hash: f.arr()? };
        let code_len = u32::from_le_bytes(f.arr()?) as usize;
        if code_len > 1 << 24 {
            return Err(bad("a contract's code larger than any"));
        }
        c.code = f.take(code_len)?;
        let count = f.u64()?;
        if count > 1 << 32 {
            return Err(bad("more slots than any contract has"));
        }
        let mut leaves: Leaves = Vec::with_capacity((count as usize).min(1 << 16));
        for _ in 0..count {
            let key = f.take(32)?.into_boxed_slice();
            let len = f.arr::<1>()?[0] as usize;
            leaves.push((key, f.take(len)?.into_boxed_slice()));
        }
        read.push((c, leaves));
    }
    let digest = f.h.digest();
    let mut said = [0u8; 32];
    f.r.read_exact(&mut said)?;
    if said != digest {
        return Err(bad("the file does not end in its own hash: cut short, or changed"));
    }
    let mut more = [0u8; 1];
    if f.r.read(&mut more)? != 0 {
        return Err(bad("something after the file's hash"));
    }
    // the tries: the largest first, each on whichever thread is free (and then back in the file's order)
    let mut read: Vec<(usize, (Contract, Leaves))> = read.into_iter().enumerate().collect();
    read.sort_by_key(|(_, (_, l))| std::cmp::Reverse(l.len()));
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).min(8);
    let (next, out) = (std::sync::atomic::AtomicUsize::new(0), std::sync::Mutex::new(Vec::with_capacity(read.len())));
    let work: Vec<std::sync::Mutex<Option<(usize, (Contract, Leaves))>>> = read.into_iter().map(|x| std::sync::Mutex::new(Some(x))).collect();
    let build = || loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(slot) = work.get(i) else { break };
                let (at, (mut c, leaves)) = slot.lock().unwrap().take().unwrap();
                // its code must be the code its account names, its slots the storage its account names
                let code_ok = if c.code.is_empty() { !c.account.has_code() } else { keccak256(&c.code) == c.account.code_hash };
                let held = code_ok
                    && match shard_trie::Trie::from_sorted(leaves) {
                        Some(mut t) => {
                            let ok = t.root_parallel(4) == c.account.storage_root;
                            c.storage = t;
                            ok
                        }
                        None => false,
                    };
                out.lock().unwrap().push((at, c, held));
    };
    std::thread::scope(|s| {
        for _ in 1..threads {
            let _ = std::thread::Builder::new().spawn_scoped(s, build);
        }
        build();
    });
    let (mut contracts, mut broken, mut out) = (Vec::new(), 0, out.into_inner().unwrap());
    out.sort_by_key(|(at, _, _)| *at);
    for (_, c, held) in out {
        if held {
            contracts.push(c);
        } else {
            broken += 1;
        }
    }
    Ok(Loaded { number, hash, state_root, contracts, broken })
}

#[cfg(test)]
mod tests {
    use super::*;
    use shard_state::bal::word;

    fn save(path: &str, chain: u64, head: &Block, contracts: [&Contract; 2]) -> u64 {
        let (state, slots) = copy(chain, head, contracts.into_iter(), 2);
        write(path, &state).unwrap();
        slots
    }

    #[test]
    fn a_state_is_written_and_read_back_whole_or_not_at_all() {
        let path = std::env::temp_dir().join(format!("evm-shard-store-test-{}", std::process::id()));
        let path = path.to_str().unwrap();
        let mut a = Contract::new([0x11; 20]);
        for n in 0..300u16 {
            a.set_slot(&word(&n.to_be_bytes()), &[1 + (n % 200) as u8, 7, 7]);
        }
        a.account = Account { nonce: 3, balance: vec![9, 9], storage_root: a.root(), code_hash: keccak256(&[0x60, 0x80]) };
        a.code = vec![0x60, 0x80];
        let mut b = Contract::new([0x22; 20]);
        b.account = Account::default();
        let head = Block { number: 77, hash: [1; 32], parent: [2; 32], state_root: [3; 32], bal_hash: None, time: 5, gas_used: 0, base_fee: 0, fields: 21, raw: Default::default() };
        assert_eq!(save(path, 1, &head, [&a, &b]), 300);
        let mut got = load(path, 1).unwrap();
        assert_eq!((got.number, got.hash, got.state_root, got.contracts.len(), got.broken), (77, [1; 32], [3; 32], 2, 0));
        let back = &mut got.contracts[0];
        assert_eq!((back.address, back.account.clone(), back.code.clone(), back.storage.len(), back.root()), ([0x11; 20], a.account.clone(), vec![0x60, 0x80], 300, a.account.storage_root));
        assert_eq!(back.slot(&word(&[0, 9])), a.slot(&word(&[0, 9])));
        assert!(load(path, 5).is_err(), "another chain's");
        // one byte changed, or the end cut off: not read
        let mut bytes = std::fs::read(path).unwrap();
        let n = bytes.len();
        bytes[n / 2] ^= 1;
        std::fs::write(path, &bytes).unwrap();
        assert!(load(path, 1).is_err());
        bytes[n / 2] ^= 1;
        std::fs::write(path, &bytes[..n - 40]).unwrap();
        assert!(load(path, 1).is_err());
        // something after the file's hash: not read
        save(path, 1, &head, [&a, &b]);
        let mut bytes = std::fs::read(path).unwrap();
        bytes.push(0);
        std::fs::write(path, &bytes).unwrap();
        assert!(load(path, 1).is_err());
        // a contract whose account names another storage root than its slots make, or other code than it holds: left
        // out, the rest read
        a.account.storage_root = [0xee; 32];
        save(path, 1, &head, [&a, &b]);
        let got = load(path, 1).unwrap();
        assert_eq!((got.contracts.len(), got.broken, got.contracts[0].address), (1, 1, [0x22; 20]));
        a.account.storage_root = a.root();
        a.code = vec![0x60, 0x81];
        save(path, 1, &head, [&a, &b]);
        assert_eq!(load(path, 1).unwrap().broken, 1, "code that is not the account's");
        let _ = std::fs::remove_file(path);
    }
}
