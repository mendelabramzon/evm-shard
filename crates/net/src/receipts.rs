//! A block's receipts as the nodes of its network hand them out, and as they are hashed: the root of them is in the block's
//! header, so whoever has the header knows whether what a stranger says of a block is so.
//!
//! They travel without their blooms (`eth/69` on, EIP-7642: `[type, status, gas, logs]`), which whoever asks makes again;
//! since `eth/70` (EIP-7975) an answer says whether it has all of the last block's. An OP Stack chain's deposits (0x7e) have
//! two fields more, the depositor's nonce and the form's version. What follows the logs, whatever a chain puts there, goes
//! into the hash as it came.

use shard_base::keccak::keccak256;
use shard_base::rlp::{self, Item};

/// Transactions in a block at the most: a body that has more is not read. The gas of a block allows far fewer. (One may be a byte
/// long, and some memory is taken for each: anybody can put millions of such into one answer.)
const TRANSACTIONS: usize = 1 << 17;

/// What a contract said while a transaction ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Log<'a> {
    pub address: &'a [u8; 20],
    pub topics: Vec<&'a [u8; 32]>,
    pub data: &'a [u8],
}

/// What became of one transaction, read in place.
#[derive(Clone, Debug)]
pub struct Receipt<'a> {
    /// The transaction's type (0: one of the old form).
    pub kind: u8,
    pub ok: bool,
    /// The gas that the block's transactions used up to and with this one.
    pub gas: u64,
    pub logs: Vec<Log<'a>>,
    /// As they were written: the status and the gas, the logs, and what follows them.
    head: &'a [u8],
    said: &'a [u8],
    rest: &'a [u8],
}

impl<'a> Log<'a> {
    fn read(it: Item<'a>) -> Option<Log<'a>> {
        let mut f = it.list.then_some(it.body)?;
        let address = rlp::take(&mut f)?.bytes()?.try_into().ok()?;
        let list = rlp::take(&mut f)?;
        let (mut t, mut topics) = (list.list.then_some(list.body)?, Vec::new());
        while !t.is_empty() {
            topics.push(rlp::take(&mut t)?.bytes()?.try_into().ok()?);
        }
        let data = rlp::take(&mut f)?.bytes()?;
        (f.is_empty() && topics.len() <= 4).then_some(Log { address, topics, data })
    }
}

impl<'a> Receipt<'a> {
    fn read(it: Item<'a>) -> Option<Receipt<'a>> {
        let mut f = it.list.then_some(it.body)?;
        let kind = rlp::take(&mut f)?.uint()?.try_into().ok()?;
        let all = f;
        let (status, gas) = (rlp::take(&mut f)?.bytes()?, rlp::take(&mut f)?.uint()?);
        let head = &all[..all.len() - f.len()];
        let said = rlp::take(&mut f)?;
        let (mut l, mut logs) = (said.list.then_some(said.body)?, Vec::new());
        while !l.is_empty() {
            logs.push(Log::read(rlp::take(&mut l)?)?);
        }
        Some(Receipt { kind, ok: status == [1], gas, logs, head, said: said.raw, rest: f })
    }

    /// Its bytes as the block's `receiptsRoot` is made of them: with the bloom of its logs, and a new form's type before it.
    pub fn hashed(&self) -> Vec<u8> {
        let mut bloom = [0u8; 256];
        for l in &self.logs {
            Mark::of(l.address).set(&mut bloom);
            l.topics.iter().for_each(|t| Mark::of(*t).set(&mut bloom));
        }
        let (mut items, mut out) = (Vec::with_capacity(self.said.len() + 300), Vec::with_capacity(self.said.len() + 310));
        items.extend_from_slice(self.head);
        rlp::put_bytes(&bloom, &mut items);
        items.extend_from_slice(self.said);
        items.extend_from_slice(self.rest);
        out.extend((self.kind != 0).then_some(self.kind));
        rlp::put_list(&items, &mut out);
        out
    }
}

/// The receipts of one block, as [`crate::Peer::receipts`] gives them.
pub fn read(mut list: &[u8]) -> Option<Vec<Receipt<'_>>> {
    let mut out = Vec::new();
    while !list.is_empty() {
        out.push(Receipt::read(rlp::take(&mut list)?)?);
    }
    Some(out)
}

/// How many there are: nothing is kept of them for that. (One of five bytes is made to three hundred where it is held to the block's
/// root: so they are counted first, by whoever knows how many transactions the block has.)
pub fn count(mut list: &[u8]) -> Option<u64> {
    let mut n = 0;
    while !list.is_empty() {
        rlp::take(&mut list)?;
        n += 1;
    }
    Some(n)
}

/// What one address or one topic is in a bloom: three of its 2,048 bits. A bloom that lacks one of them is of no log that has
/// it; one that has all three may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark([u16; 3]);

impl Mark {
    pub fn of(what: &[u8]) -> Mark {
        let h = keccak256(what);
        Mark([0, 2, 4].map(|i| u16::from_be_bytes([h[i], h[i + 1]]) & 2047))
    }

    pub fn is_in(&self, bloom: &[u8; 256]) -> bool {
        self.0.iter().all(|b| bloom[255 - (b >> 3) as usize] >> (b & 7) & 1 == 1)
    }

    pub fn set(&self, bloom: &mut [u8; 256]) {
        self.0.iter().for_each(|b| bloom[255 - (b >> 3) as usize] |= 1 << (b & 7));
    }
}

/// What asks for the receipts of blocks: from the one with this number on of the first of them (0 before `eth/70`, which knows
/// no such thing), and all of the others.
pub(crate) fn asks(eth: u64, first: u64, blocks: &[[u8; 32]]) -> Vec<u8> {
    let (mut hashes, mut out) = (Vec::with_capacity(33 * blocks.len()), Vec::new());
    blocks.iter().for_each(|h| rlp::put_bytes(h, &mut hashes));
    if eth >= 70 {
        rlp::put_num(first, &mut out);
    }
    rlp::put_list(&hashes, &mut out);
    out
}

/// The answer to it: the receipts of each block, one after another as they came, and whether those of the last are all. Fewer
/// blocks than were asked for: the node has not the next one. (`most`: so many were asked for; what comes after these is not looked at.)
pub(crate) fn answers(msg: &[u8], eth: u64, most: usize) -> Option<(Vec<&[u8]>, bool)> {
    let (outer, _) = rlp::item(msg)?;
    let mut f = outer.list.then_some(outer.body)?;
    rlp::take(&mut f)?.uint()?;
    let whole = eth < 70 || rlp::take(&mut f)?.uint()? == 0;
    let lists = rlp::take(&mut f)?;
    let (mut l, mut out) = (lists.list.then_some(lists.body)?, Vec::new());
    while !l.is_empty() && out.len() < most {
        let of_one = rlp::take(&mut l)?;
        out.push(of_one.list.then_some(of_one.body)?);
    }
    Some((out, whole))
}

/// The transactions of a block's body (`[transactions, ommers, ..]`, as [`crate::Peer::body`] gives it), each as it is hashed, where
/// it lies: whoever wants to keep them holds them to the root in the block's header first. None: that is no body.
pub fn transactions(body: &[u8]) -> Option<Vec<&[u8]>> {
    let (it, _) = rlp::item(body)?;
    let list = rlp::take(&mut it.list.then_some(it.body)?)?;
    let (mut t, mut out) = (list.list.then_some(list.body)?, Vec::new());
    while !t.is_empty() {
        let tx = rlp::take(&mut t)?;
        if out.len() == TRANSACTIONS {
            return None;
        }
        out.push(if tx.list { tx.raw } else { tx.body });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        rlp::put_list(items, &mut o);
        o
    }

    /// A receipt as it travels.
    fn travels(kind: u64, ok: bool, gas: u64, logs: &[([u8; 20], &[[u8; 32]], &[u8])], rest: &[u64]) -> Vec<u8> {
        let (mut f, mut all) = (Vec::new(), Vec::new());
        rlp::put_num(kind, &mut f);
        rlp::put_num(ok as u64, &mut f);
        rlp::put_num(gas, &mut f);
        for (address, topics, data) in logs {
            let (mut l, mut t) = (Vec::new(), Vec::new());
            rlp::put_bytes(address, &mut l);
            topics.iter().for_each(|x| rlp::put_bytes(x, &mut t));
            rlp::put_list(&t, &mut l);
            rlp::put_bytes(data, &mut l);
            rlp::put_list(&l, &mut all);
        }
        rlp::put_list(&all, &mut f);
        rest.iter().for_each(|n| rlp::put_num(*n, &mut f));
        list(&f)
    }

    #[test]
    fn a_receipt_is_read_as_it_travels_and_written_as_it_is_hashed() {
        let topics = [[1; 32], [2; 32]];
        let logs = [([7; 20], &topics[..], &b"data"[..]), ([8; 20], &[][..], &[][..])];
        let all = [travels(0, true, 21_000, &logs, &[]), travels(2, false, 50_000, &[], &[]), travels(0x7e, true, 90_000, &logs[1..], &[5, 1])].concat();
        let r = read(&all).unwrap();
        assert_eq!(r.iter().map(|r| (r.kind, r.ok, r.gas, r.logs.len())).collect::<Vec<_>>(), [(0, true, 21_000, 2), (2, false, 50_000, 0), (0x7e, true, 90_000, 1)]);
        assert_eq!(r[0].logs[0], Log { address: &[7; 20], topics: vec![&[1; 32], &[2; 32]], data: b"data" });
        // hashed: the bloom between the gas and the logs, a new form's type before it all, a deposit's two fields after them
        let forms: Vec<Vec<u8>> = r.iter().map(|r| r.hashed()).collect();
        let of = |b: &[u8]| -> Vec<Vec<u8>> {
            let (it, rest) = rlp::item(b).unwrap();
            assert!(rest.is_empty() && it.list);
            let (mut f, mut out) = (it.body, Vec::new());
            while !f.is_empty() {
                out.push(rlp::take(&mut f).unwrap().body.to_vec());
            }
            out
        };
        assert_eq!((forms[0][0] >= 0xc0, forms[1][0], forms[2][0]), (true, 2, 0x7e));
        let (a, b, c) = (of(&forms[0]), of(&forms[1][1..]), of(&forms[2][1..]));
        assert_eq!((a.len(), b.len(), c.len()), (4, 4, 6));
        assert_eq!((&b[0], &b[2], &b[3]), (&vec![], &vec![0; 256], &vec![]));
        assert_eq!((&c[4], &c[5]), (&vec![5], &vec![1]));
        let bloom: [u8; 256] = a[2].clone().try_into().unwrap();
        for (what, is) in [(&[7u8; 20][..], true), (&[8; 20], true), (&[1; 32], true), (&[2; 32], true), (&[9; 20], false), (&[3; 32], false)] {
            assert_eq!(Mark::of(what).is_in(&bloom), is, "{what:?}");
        }
        // what is no receipt
        for cut in 1..all.len() {
            assert!(read(&all[..cut]).is_none_or(|r| r.len() < 3), "cut at {cut}");
        }
        assert!(read(&list(&[1, 1, 1])).is_none() && read(&[0x05]).is_none());
        assert_eq!((count(&all), count(&[]), count(&all[..all.len() - 1])), (Some(3), Some(0), None));
    }

    #[test]
    fn what_is_asked_and_answered_is_each_versions() {
        let hashes = [[1u8; 32], [2; 32]];
        let mut h = Vec::new();
        hashes.iter().for_each(|x| rlp::put_bytes(x, &mut h));
        assert_eq!(asks(69, 0, &hashes), list(&h));
        assert_eq!(asks(71, 5, &hashes), [vec![5], list(&h)].concat());
        let one = travels(2, true, 21_000, &[], &[]);
        let lists = list(&[list(&one), list(&[])].concat());
        let answer = |before: &[u8]| list(&[&[9], before, &lists[..]].concat());
        assert_eq!(answers(&answer(&[]), 69, 2), Some((vec![&one[..], &[][..]], true)));
        assert_eq!(answers(&answer(&[0x80]), 70, 2), Some((vec![&one[..], &[][..]], true)));
        assert_eq!(answers(&answer(&[0x01]), 71, 2), Some((vec![&one[..], &[][..]], false)));
        assert_eq!(answers(&answer(&[]), 71, 2), None);
        assert_eq!(answers(&answer(&[]), 69, 1), Some((vec![&one[..]], true)), "no more than were asked for");
        // a body's transactions: one of the old form is a list, one of a new form a string of its bytes
        let (old, new) = (vec![0xc2u8, 1, 2], vec![2u8, 0xc1, 7]);
        let mut txs = old.clone();
        rlp::put_bytes(&new, &mut txs);
        assert_eq!(transactions(&list(&[list(&txs), vec![0xc0, 0xc0]].concat())), Some(vec![&old[..], &new[..]]));
        assert_eq!(transactions(&[0xc0]), None);
        // (no block has so many, however short they are)
        let many = |n: usize| list(&list(&vec![1; n]));
        assert_eq!((transactions(&many(TRANSACTIONS)).map(|t| t.len()), transactions(&many(TRANSACTIONS + 1))), (Some(TRANSACTIONS), None));
    }
}
