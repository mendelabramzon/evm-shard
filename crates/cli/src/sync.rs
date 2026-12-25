//! A contract taken from the network: its account with the proof of it, every slot of its storage in proved runs,
//! its code by its hash. Nothing is kept that did not check against the state root asked for.

use shard_base::keccak::keccak256;
use shard_net::{Fail, Peer};
use shard_state::{Account, Contract};
use shard_trie::{proof, range, Leaf, Trie, EMPTY_ROOT};
use std::time::Duration;

/// Why a piece was not had.
#[derive(Clone, Debug, PartialEq)]
pub enum Miss {
    /// The session failed or ended: another node is asked.
    Peer(Fail),
    /// The node answered that it does not hold that state (it keeps the last 128 blocks' or so).
    NoState,
    /// The node's answer did not check.
    Bad(&'static str),
}

impl From<Fail> for Miss {
    fn from(f: Fail) -> Miss {
        Miss::Peer(f)
    }
}

impl std::fmt::Display for Miss {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Miss::Peer(x) => write!(f, "the session: {x}"),
            Miss::NoState => write!(f, "the node does not hold that state"),
            Miss::Bad(w) => write!(f, "refused: {w}"),
        }
    }
}

pub const WAIT: Duration = Duration::from_secs(15);

/// The account at `key` in the state under `root`, proved (`None`: proved to be no account), and the bytes of its
/// proof.
pub fn account(p: &mut Peer, root: &[u8; 32], key: &[u8; 32]) -> Result<(Option<Account>, usize), Miss> {
    let run = p.account_range(root, key, key, 4096, WAIT)?;
    account_in(root, key, &run)
}

/// What an `AccountRange` asked for one account (`key`) proves of it in the state under `root`.
pub fn account_in(root: &[u8; 32], key: &[u8; 32], run: &shard_net::snap::Run) -> Result<(Option<Account>, usize), Miss> {
    if run.proof.is_empty() {
        return Err(Miss::NoState);
    }
    let bytes = run.proof.iter().map(Vec::len).sum();
    match proof::get(root, key, &run.proof) {
        Ok(Some(v)) => Ok((Some(Account::read(&v).ok_or(Miss::Bad("an account that does not read"))?), bytes)),
        Ok(None) => Ok((None, bytes)),
        Err(_) => Err(Miss::Bad("an account's proof does not hold")),
    }
}

/// The accounts at `keys` in the state under `root`, each proved, and with them (`list`: a block's hash and what
/// its header says its access list hashes to) that block's access list -- all asked at once: one round trip.
#[allow(clippy::type_complexity)]
pub fn block(p: &mut Peer, root: &[u8; 32], keys: &[[u8; 32]], list: Option<([u8; 32], [u8; 32])>) -> Result<(Vec<(Option<Account>, usize)>, Option<Vec<u8>>), Miss> {
    let answers = ask_block(p, root, keys, list.map(|(b, _)| b))?;
    read_block(root, keys, list, answers)
}

/// [`block`]'s questions, asked and their answers waited for, as they came: what a session runs.
pub fn ask_block(p: &mut Peer, root: &[u8; 32], keys: &[[u8; 32]], list: Option<[u8; 32]>) -> Result<Vec<Vec<u8>>, Fail> {
    let mut pending = Vec::with_capacity(keys.len() + 1);
    if let Some(block) = &list {
        pending.push(p.begin_access_lists(&[*block])?);
    }
    for key in keys {
        pending.push(p.begin_account_range(root, key, key, 4096)?);
    }
    p.finish(&pending, WAIT)
}

/// [`block`]'s answers checked: what the asker does with what a session brought.
#[allow(clippy::type_complexity)]
pub fn read_block(root: &[u8; 32], keys: &[[u8; 32]], list: Option<([u8; 32], [u8; 32])>, answers: Vec<Vec<u8>>) -> Result<(Vec<(Option<Account>, usize)>, Option<Vec<u8>>), Miss> {
    if answers.len() != keys.len() + list.is_some() as usize {
        return Err(Miss::Bad("answers that are not the questions"));
    }
    let mut answers = answers.into_iter();
    let raw = match &list {
        None => None,
        Some((_, want)) => {
            let lists = shard_net::snap::read_access_lists(&answers.next().unwrap(), 1).ok_or(Miss::Bad("access lists that do not read"))?;
            match lists.into_iter().next().flatten() {
                Some(raw) if keccak256(&raw) == *want => Some(raw),
                Some(_) => return Err(Miss::Bad("an access list that is not the header's")),
                None => return Err(Miss::NoState),
            }
        }
    };
    let mut accounts = Vec::with_capacity(keys.len());
    for (key, answer) in keys.iter().zip(answers) {
        let run = shard_net::snap::read_account_range(&answer).ok_or(Miss::Bad("an account range that does not read"))?;
        if run.proof.is_empty() {
            return Err(Miss::NoState);
        }
        let bytes = run.proof.iter().map(Vec::len).sum();
        accounts.push(match proof::get(root, key, &run.proof) {
            Ok(Some(v)) => (Some(Account::read(&v).ok_or(Miss::Bad("an account that does not read"))?), bytes),
            Ok(None) => (None, bytes),
            Err(_) => return Err(Miss::Bad("an account's proof does not hold")),
        });
    }
    Ok((accounts, raw))
}

/// What a download took.
#[derive(Clone, Copy, Debug, Default)]
pub struct Fetched {
    pub requests: u32,
    pub bytes: u64,
}

/// The key after `k` (`None`: `k` is the last there is).
pub fn after(k: &[u8; 32]) -> Option<[u8; 32]> {
    let mut n = *k;
    for b in n.iter_mut().rev() {
        *b = b.wrapping_add(1);
        if *b != 0 {
            return Some(n);
        }
    }
    None
}

/// Every slot of `c`'s storage as the state under `root` has it (`c.account` is that state's, proved): runs of
/// `chunk` bytes asked from `cursor` on, each checked against the account's storage root before it is kept. `cursor`
/// moves as runs are kept, so that after a session's failure another node goes on from it (all zeros: begin, the
/// storage emptied first). At the end the slots together must be the storage root.
pub fn storage(p: &mut Peer, root: &[u8; 32], c: &mut Contract, cursor: &mut [u8; 32], chunk: u64, each: &mut dyn FnMut(usize)) -> Result<Fetched, Miss> {
    let (want, before, mut requests) = (c.account.storage_root, p.received, 0);
    if *cursor == [0u8; 32] {
        c.storage = Trie::new();
    }
    while want != EMPTY_ROOT {
        let run = p.storage_range(root, &c.key, cursor, chunk, WAIT)?;
        requests += 1;
        if run.items.is_empty() && run.proof.is_empty() {
            return Err(Miss::NoState);
        }
        let leaves: Vec<Leaf> = run.items.iter().map(|(k, v)| Leaf { key: k, value: v }).collect();
        let more = range::verify(&want, cursor, &leaves, &run.proof).map_err(|_| Miss::Bad("a run of slots does not hold"))?;
        for (k, v) in &run.items {
            c.storage.insert(k, v);
        }
        each(c.storage.len());
        match (more, run.items.last().and_then(|(k, _)| after(k))) {
            (true, Some(next)) => *cursor = next,
            _ => break,
        }
    }
    if c.storage.root() != want {
        return Err(Miss::Bad("the slots together are not the storage"));
    }
    Ok(Fetched { requests, bytes: p.received - before })
}

/// The contract's code, by the hash its account names.
pub fn code(p: &mut Peer, c: &mut Contract) -> Result<(), Miss> {
    if !c.account.has_code() {
        c.code.clear();
        return Ok(());
    }
    let codes = p.codes(&[c.account.code_hash], WAIT)?;
    match codes.into_iter().find(|code| keccak256(code) == c.account.code_hash) {
        Some(code) => {
            c.code = code;
            Ok(())
        }
        None => Err(Miss::NoState),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_after_a_key() {
        let mut k = [0u8; 32];
        k[31] = 0xff;
        let mut n = [0u8; 32];
        n[30] = 1;
        assert_eq!(after(&k), Some(n));
        assert_eq!(after(&[0xff; 32]), None);
        assert_eq!(after(&[0u8; 32]).unwrap()[31], 1);
    }
}
