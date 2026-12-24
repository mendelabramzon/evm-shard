//! The `snap` protocol's messages (ethereum/network-specs `execution/snap.md`), and `eth/71`'s access lists.
//!
//! Ids here are the protocol's own; on the wire they follow `eth`'s (see [`crate::peer`]). Every request is
//! `[request-id, ..]`: the functions below write what follows the id, the session puts the id before it.
//!
//! * `GetAccountRange` 0x00 `[id, root, origin, limit, bytes]` -> `AccountRange` 0x01 `[id, [[hash, body]..], [node..]]`
//! * `GetStorageRanges` 0x02 `[id, root, [account..], origin, limit, bytes]` -> `StorageRanges` 0x03
//!   `[id, [[[hash, value]..]..], [node..]]` (the proof is of the last account's run, when that run is not whole)
//! * `GetByteCodes` 0x04 `[id, [hash..], bytes]` -> `ByteCodes` 0x05 `[id, [code..]]`
//! * `GetTrieNodes` 0x06 `[id, root, [[account-path, slot-path..]..], bytes]` -> `TrieNodes` 0x07 `[id, [node..]]`
//!   (`snap/1` only; `snap/2`, EIP-8189, takes them away)
//! * `GetBlockAccessLists` 0x08 `[id, [block-hash..], bytes]` -> `BlockAccessLists` 0x09 `[id, [list..]]` (`snap/2`)

use shard_base::rlp;

pub const GET_ACCOUNT_RANGE: u64 = 0x00;
pub const ACCOUNT_RANGE: u64 = 0x01;
pub const GET_STORAGE_RANGES: u64 = 0x02;
pub const STORAGE_RANGES: u64 = 0x03;
pub const GET_BYTE_CODES: u64 = 0x04;
pub const BYTE_CODES: u64 = 0x05;
pub const GET_TRIE_NODES: u64 = 0x06;
pub const TRIE_NODES: u64 = 0x07;
pub const GET_ACCESS_LISTS: u64 = 0x08;
pub const ACCESS_LISTS: u64 = 0x09;

fn hashes(list: &[[u8; 32]], out: &mut Vec<u8>) {
    let mut items = Vec::with_capacity(33 * list.len());
    for h in list {
        rlp::put_bytes(h, &mut items);
    }
    rlp::put_list(&items, out);
}

pub fn get_account_range(root: &[u8; 32], origin: &[u8; 32], limit: &[u8; 32], bytes: u64) -> Vec<u8> {
    let mut o = Vec::with_capacity(110);
    rlp::put_bytes(root, &mut o);
    rlp::put_bytes(origin, &mut o);
    rlp::put_bytes(limit, &mut o);
    rlp::put_num(bytes, &mut o);
    o
}

pub fn get_storage_ranges(root: &[u8; 32], accounts: &[[u8; 32]], origin: &[u8; 32], limit: &[u8; 32], bytes: u64) -> Vec<u8> {
    let mut o = Vec::with_capacity(110 + 33 * accounts.len());
    rlp::put_bytes(root, &mut o);
    hashes(accounts, &mut o);
    rlp::put_bytes(origin, &mut o);
    rlp::put_bytes(limit, &mut o);
    rlp::put_num(bytes, &mut o);
    o
}

pub fn get_byte_codes(codes: &[[u8; 32]], bytes: u64) -> Vec<u8> {
    let mut o = Vec::new();
    hashes(codes, &mut o);
    rlp::put_num(bytes, &mut o);
    o
}

/// `paths`: for each account, its place (the 32 bytes of its hash when slots follow; else a compact path in the
/// account trie) and the compact paths of the nodes wanted in its storage trie.
pub fn get_trie_nodes(root: &[u8; 32], paths: &[Vec<Vec<u8>>], bytes: u64) -> Vec<u8> {
    let (mut o, mut sets) = (Vec::new(), Vec::new());
    rlp::put_bytes(root, &mut o);
    for set in paths {
        let mut items = Vec::new();
        for p in set {
            rlp::put_bytes(p, &mut items);
        }
        rlp::put_list(&items, &mut sets);
    }
    rlp::put_list(&sets, &mut o);
    rlp::put_num(bytes, &mut o);
    o
}

/// `snap/2`'s request; `eth/71`'s is the same without the bytes ([`eth_get_access_lists`]).
pub fn get_access_lists(blocks: &[[u8; 32]], bytes: u64) -> Vec<u8> {
    let mut o = Vec::new();
    hashes(blocks, &mut o);
    rlp::put_num(bytes, &mut o);
    o
}

pub fn eth_get_access_lists(blocks: &[[u8; 32]]) -> Vec<u8> {
    let mut o = Vec::new();
    hashes(blocks, &mut o);
    o
}

/// The items after the request id of an answer.
fn after_id(msg: &[u8]) -> Option<&[u8]> {
    let (outer, _) = rlp::item(msg)?;
    let mut f = outer.list.then_some(outer.body)?;
    rlp::take(&mut f)?.uint()?;
    Some(f)
}

/// Nodes of a proof at the most: it leads to both ends of a run, and a way there has a node for each half byte of a key.
const PROOF: usize = 256;

/// Takes the items of a list one after the other, `most` at the most: one that has more does not read. (An item may be a byte
/// long, and what is kept of each is dozens: whoever answers with more of them than he was asked for would have this side hold
/// many times what he sent.)
fn each(it: rlp::Item, most: usize, mut take: impl FnMut(rlp::Item) -> Option<()>) -> Option<()> {
    let mut f = it.list.then_some(it.body)?;
    for _ in 0..most {
        if f.is_empty() {
            return Some(());
        }
        take(rlp::take(&mut f)?)?;
    }
    f.is_empty().then_some(())
}

/// A list of byte strings.
fn strings(it: rlp::Item, most: usize) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    each(it, most, |s| {
        out.push(s.bytes()?.to_vec());
        Some(())
    })?;
    Some(out)
}

/// A list of `[hash, value]`.
fn pairs(it: rlp::Item) -> Option<Vec<([u8; 32], Vec<u8>)>> {
    let (mut f, mut out) = (it.list.then_some(it.body)?, Vec::new());
    while !f.is_empty() {
        let pair = rlp::take(&mut f)?;
        let mut g = pair.list.then_some(pair.body)?;
        let hash: [u8; 32] = rlp::take(&mut g)?.bytes()?.try_into().ok()?;
        // an account's body is a list (the account, slim); a slot's is a string (its value's RLP): both as they came
        let v = rlp::take(&mut g)?;
        out.push((hash, if v.list { v.raw.to_vec() } else { v.body.to_vec() }));
    }
    Some(out)
}

/// What an `AccountRange` or one account's `StorageRanges` holds: the run, and its proof.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Run {
    pub items: Vec<([u8; 32], Vec<u8>)>,
    pub proof: Vec<Vec<u8>>,
}

pub fn read_account_range(msg: &[u8]) -> Option<Run> {
    let mut f = after_id(msg)?;
    Some(Run { items: pairs(rlp::take(&mut f)?)?, proof: strings(rlp::take(&mut f)?, PROOF)? })
}

/// `StorageRanges`: a run for each of the `asked` accounts (fewer when the answer was cut), and the proof of the last.
pub fn read_storage_ranges(msg: &[u8], asked: usize) -> Option<(Vec<Vec<([u8; 32], Vec<u8>)>>, Vec<Vec<u8>>)> {
    let (mut f, mut runs) = (after_id(msg)?, Vec::new());
    each(rlp::take(&mut f)?, asked, |run| {
        runs.push(pairs(run)?);
        Some(())
    })?;
    Some((runs, strings(rlp::take(&mut f)?, PROOF)?))
}

/// `ByteCodes` and `TrieNodes`: the strings, in the order asked (those the peer lacks left out, or empty). `asked`: how many
/// were asked for.
pub fn read_strings(msg: &[u8], asked: usize) -> Option<Vec<Vec<u8>>> {
    let mut f = after_id(msg)?;
    strings(rlp::take(&mut f)?, asked)
}

/// `BlockAccessLists` (of `eth/71` or `snap/2`): for each of the `asked` blocks its access list as it is hashed -- the RLP of
/// the list -- or `None` where the peer has none (an empty string in its place).
pub fn read_access_lists(msg: &[u8], asked: usize) -> Option<Vec<Option<Vec<u8>>>> {
    let (mut f, mut out) = (after_id(msg)?, Vec::new());
    each(rlp::take(&mut f)?, asked, |it| {
        // the list itself, or (a client that wraps it) a string holding the list's RLP
        out.push(if it.list {
            Some(it.raw.to_vec())
        } else if it.body.is_empty() {
            None
        } else {
            Some(it.body.to_vec())
        });
        Some(())
    })?;
    Some(out)
}

/// The answers of one who has nothing, for what a peer asks of this side: the items after the request id.
pub fn empty_answer(request: u64) -> Option<(u64, &'static [u8])> {
    match request {
        GET_ACCOUNT_RANGE => Some((ACCOUNT_RANGE, &[0xc0, 0xc0])),
        GET_STORAGE_RANGES => Some((STORAGE_RANGES, &[0xc0, 0xc0])),
        GET_BYTE_CODES => Some((BYTE_CODES, &[0xc0])),
        GET_TRIE_NODES => Some((TRIE_NODES, &[0xc0])),
        GET_ACCESS_LISTS => Some((ACCESS_LISTS, &[0xc0])),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_id(id: u64, rest: &[u8]) -> Vec<u8> {
        let (mut items, mut out) = (Vec::new(), Vec::new());
        rlp::put_num(id, &mut items);
        items.extend_from_slice(rest);
        rlp::put_list(&items, &mut out);
        out
    }

    fn list(items: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        rlp::put_list(items, &mut o);
        o
    }

    #[test]
    fn requests_are_written_and_answers_read() {
        let (root, a, b) = ([0x11u8; 32], [0x22u8; 32], [0xffu8; 32]);
        // a request is its fields in order: the root, where from, where to, how much
        let req = with_id(7, &get_account_range(&root, &a, &b, 4096));
        let (outer, _) = rlp::item(&req).unwrap();
        assert_eq!(outer.count(), Some(5));
        let req = with_id(7, &get_storage_ranges(&root, &[a], &[0u8; 32], &b, 1 << 20));
        assert_eq!(rlp::item(&req).unwrap().0.count(), Some(6));
        let req = with_id(7, &get_trie_nodes(&root, &[vec![a.to_vec(), vec![0x00], vec![0x11]], vec![vec![0x00]]], 1 << 20));
        assert_eq!(rlp::item(&req).unwrap().0.count(), Some(4));
        assert_eq!(rlp::item(&with_id(7, &get_byte_codes(&[a, b], 1 << 20))).unwrap().0.count(), Some(3));
        assert_eq!(rlp::item(&with_id(7, &get_access_lists(&[a], 1 << 20))).unwrap().0.count(), Some(3));
        assert_eq!(rlp::item(&with_id(7, &eth_get_access_lists(&[a]))).unwrap().0.count(), Some(2));

        // an account range: one account (its slim body a list), two nodes of proof
        let (mut pair, mut accounts, mut proof, mut rest) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        rlp::put_bytes(&a, &mut pair);
        pair.extend_from_slice(&[0xc4, 0x01, 0x02, 0x80, 0x80]);
        rlp::put_list(&pair, &mut accounts);
        rlp::put_bytes(&[0xaa; 40], &mut proof);
        rlp::put_bytes(&[0xbb; 50], &mut proof);
        rlp::put_list(&accounts, &mut rest);
        rlp::put_list(&proof, &mut rest);
        let run = read_account_range(&with_id(7, &rest)).unwrap();
        assert_eq!(run.items, [(a, vec![0xc4, 0x01, 0x02, 0x80, 0x80])]);
        assert_eq!(run.proof, [vec![0xaa; 40], vec![0xbb; 50]]);
        // nothing: no accounts, no proof
        assert_eq!(read_account_range(&with_id(7, &[0xc0, 0xc0])), Some(Run::default()));
        assert_eq!(read_account_range(&with_id(7, &[0xc0])), None);

        // storage: two accounts' runs, a slot's value a string
        let (mut slot, mut run1, mut runs, mut rest) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        rlp::put_bytes(&b, &mut slot);
        rlp::put_bytes(&[0x83, 0x01, 0x02, 0x03], &mut slot);
        rlp::put_list(&slot, &mut run1);
        rlp::put_list(&run1, &mut runs);
        rlp::put_list(&[], &mut runs);
        rlp::put_list(&runs, &mut rest);
        rest.push(0xc0);
        let (got, proof) = read_storage_ranges(&with_id(9, &rest), 2).unwrap();
        assert_eq!(got, [vec![(b, vec![0x83, 0x01, 0x02, 0x03])], vec![]]);
        assert!(proof.is_empty());
        assert_eq!(read_storage_ranges(&with_id(9, &rest), 1), None, "two accounts' where one's was asked for");

        // strings; access lists -- a list as it is, a wrapped one unwrapped, a missing one
        let mut codes = Vec::new();
        rlp::put_bytes(&[0x60, 0x80], &mut codes);
        rlp::put_bytes(&[], &mut codes);
        assert_eq!(read_strings(&with_id(1, &list(&codes)), 2), Some(vec![vec![0x60, 0x80], vec![]]));
        let bal = list(&list(&[0x94; 21]));
        let mut lists = bal.clone();
        rlp::put_bytes(&bal, &mut lists);
        lists.push(0x80);
        assert_eq!(read_access_lists(&with_id(1, &list(&lists)), 3), Some(vec![Some(bal.clone()), Some(bal), None]));
        for r in [GET_ACCOUNT_RANGE, GET_STORAGE_RANGES, GET_BYTE_CODES, GET_TRIE_NODES, GET_ACCESS_LISTS] {
            let (answer, rest) = empty_answer(r).unwrap();
            assert_eq!(answer, r + 1);
            assert!(rlp::item(&with_id(3, rest)).unwrap().0.count().is_some());
        }
        assert_eq!(empty_answer(ACCOUNT_RANGE), None);
    }

    /// (Found by a review: sixteen megabytes of one-byte items became nine hundred here before anybody looked at them.)
    #[test]
    fn an_answer_of_more_than_was_asked_for_is_none() {
        let ones = |n: usize| list(&vec![0x01; n]);
        let with = |parts: &[Vec<u8>]| with_id(1, &parts.concat());
        assert_eq!([2, 3].map(|n| read_strings(&with(&[ones(n)]), 2).map(|x| x.len())), [Some(2), None]);
        assert_eq!([2, 3].map(|n| read_access_lists(&with(&[ones(n)]), 2).map(|x| x.len())), [Some(2), None]);
        let nothing = |n: usize| list(&vec![0xc0; n]);
        assert_eq!([2, 3].map(|n| read_storage_ranges(&with(&[nothing(n), ones(1)]), 2).map(|x| (x.0.len(), x.1.len()))), [Some((2, 1)), None]);
        // a proof is no longer than two ways to a leaf are
        for (n, reads) in [(130, true), (PROOF, true), (PROOF + 1, false)] {
            assert_eq!((read_account_range(&with(&[nothing(0), ones(n)])).is_some(), read_storage_ranges(&with(&[nothing(0), ones(n)]), 1).is_some()), (reads, reads), "{n}");
        }
        // it is known before the first that is too many is taken, however many follow
        let (long, mut taken) = (ones(1 << 20), 0);
        let all = each(rlp::item(&long).unwrap().0, 100, |_| {
            taken += 1;
            Some(())
        });
        assert_eq!((all, taken), (None, 100));
    }
}
