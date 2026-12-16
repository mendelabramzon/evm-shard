//! A block's access list (EIP-7928), read in place.
//!
//! ```text
//! block-access-list = [account-changes, ..]                      in the order of the addresses, each once
//! account-changes   = [address, storage-changes, storage-reads, balance-changes, nonce-changes, code-changes]
//! storage-changes   = [[slot, [[index, value], ..]], ..]         slots in order; a slot's changes by index
//! storage-reads     = [slot, ..]                                 read (or written back as it was), never changed
//! balance-changes   = [[index, balance], ..]      nonce-changes = [[index, nonce], ..]
//! code-changes      = [[index, code], ..]
//! ```
//!
//! `index` says when in the block: 0 before the transactions (system calls), 1..n the transactions, n+1 after them
//! (withdrawals, system calls). Every value is the one AFTER that point. Numbers -- slots, values, balances -- are
//! written without leading zeros (zero is the empty string): another spelling is another hash.
//!
//! The header's `block-access-list-hash` is Keccak-256 of the list's RLP: [`Bal::hash`]. A block whose list does not
//! say exactly what its execution did is invalid, so a list that hashes to the header's field of a block the chain
//! took is complete: an account that is not in it was not touched, a slot not under `storage-changes` kept its value.

use cochain_core::keccak::keccak256;
use cochain_evm::rlp;

/// A block's access list, known to be well formed all the way down.
#[derive(Clone, Copy, Debug)]
pub struct Bal<'a> {
    raw: &'a [u8],
    body: &'a [u8],
}

/// What a block did to one account.
#[derive(Clone, Copy, Debug)]
pub struct Changes<'a> {
    pub address: [u8; 20],
    storage_changes: &'a [u8],
    storage_reads: &'a [u8],
    balance_changes: &'a [u8],
    nonce_changes: &'a [u8],
    code_changes: &'a [u8],
}

/// A number of 32 bytes at the most, as 32 bytes.
pub fn word(n: &[u8]) -> [u8; 32] {
    let mut w = [0u8; 32];
    w[32 - n.len()..].copy_from_slice(n);
    w
}

fn list<'a>(it: rlp::Item<'a>) -> Option<&'a [u8]> {
    it.list.then_some(it.body)
}

/// `[index, x]`: the index and the item beside it.
fn indexed<'a>(it: rlp::Item<'a>) -> Option<(u64, rlp::Item<'a>)> {
    let mut f = list(it)?;
    let (index, x) = (rlp::take(&mut f)?.uint()?, rlp::take(&mut f)?);
    f.is_empty().then_some((index, x))
}

/// The item beside the highest index of a list of `[index, x]`: what holds after the block.
fn last<'a>(mut changes: &'a [u8]) -> Option<rlp::Item<'a>> {
    let mut best: Option<(u64, rlp::Item)> = None;
    while !changes.is_empty() {
        let (index, x) = indexed(rlp::take(&mut changes)?)?;
        if best.is_none_or(|(b, _)| index >= b) {
            best = Some((index, x));
        }
    }
    best.map(|(_, x)| x)
}

impl<'a> Changes<'a> {
    fn read(it: rlp::Item<'a>) -> Option<Changes<'a>> {
        let mut f = list(it)?;
        let address: [u8; 20] = rlp::take(&mut f)?.bytes()?.try_into().ok()?;
        let c = Changes {
            address,
            storage_changes: list(rlp::take(&mut f)?)?,
            storage_reads: list(rlp::take(&mut f)?)?,
            balance_changes: list(rlp::take(&mut f)?)?,
            nonce_changes: list(rlp::take(&mut f)?)?,
            code_changes: list(rlp::take(&mut f)?)?,
        };
        if !f.is_empty() {
            return None;
        }
        // everything below, read once: what the readers further down take for granted
        let mut s = c.storage_changes;
        while !s.is_empty() {
            let mut slot = list(rlp::take(&mut s)?)?;
            rlp::take(&mut slot)?.num(32)?;
            let mut changes = list(rlp::take(&mut slot)?)?;
            if !slot.is_empty() || changes.is_empty() {
                return None;
            }
            while !changes.is_empty() {
                indexed(rlp::take(&mut changes)?)?.1.num(32)?;
            }
        }
        let mut r = c.storage_reads;
        while !r.is_empty() {
            rlp::take(&mut r)?.num(32)?;
        }
        for (mut l, number) in [(c.balance_changes, Some(32)), (c.nonce_changes, Some(8)), (c.code_changes, None)] {
            while !l.is_empty() {
                let (_, x) = indexed(rlp::take(&mut l)?)?;
                match number {
                    Some(max) => x.num(max).map(|_| ())?,
                    None => x.bytes().map(|_| ())?,
                }
            }
        }
        Some(c)
    }

    /// Every slot the block changed, with its value after the block (big-endian, without leading zeros; empty: zero),
    /// in the order of the slots.
    pub fn writes(&self) -> impl Iterator<Item = ([u8; 32], &'a [u8])> + 'a {
        let mut s = self.storage_changes;
        std::iter::from_fn(move || {
            let mut slot = list(rlp::take(&mut s)?)?;
            let key = word(rlp::take(&mut slot)?.body);
            Some((key, last(list(rlp::take(&mut slot)?)?)?.body))
        })
    }

    /// Every slot the block read and did not change.
    pub fn reads(&self) -> impl Iterator<Item = [u8; 32]> + 'a {
        let mut r = self.storage_reads;
        std::iter::from_fn(move || Some(word(rlp::take(&mut r)?.body)))
    }

    /// The balance after the block, if the block changed it (big-endian, without leading zeros).
    pub fn balance(&self) -> Option<&'a [u8]> {
        last(self.balance_changes).map(|x| x.body)
    }

    /// The nonce after the block, if the block changed it.
    pub fn nonce(&self) -> Option<u64> {
        last(self.nonce_changes)?.uint()
    }

    /// The code after the block, if the block set one.
    pub fn code(&self) -> Option<&'a [u8]> {
        last(self.code_changes).map(|x| x.body)
    }

    /// Whether the block changed anything of the account (false: it was only looked at).
    pub fn changed(&self) -> bool {
        !(self.storage_changes.is_empty() && self.balance_changes.is_empty() && self.nonce_changes.is_empty() && self.code_changes.is_empty())
    }

    pub fn written(&self) -> usize {
        self.writes().count()
    }
}

impl<'a> Bal<'a> {
    /// The access list `raw` is (the RLP of the list). `None`: not one.
    pub fn read(raw: &'a [u8]) -> Option<Bal<'a>> {
        let (it, rest) = rlp::item(raw)?;
        if !it.list || !rest.is_empty() {
            return None;
        }
        let mut f = it.body;
        while !f.is_empty() {
            Changes::read(rlp::take(&mut f)?)?;
        }
        Some(Bal { raw, body: it.body })
    }

    /// What the header's `block-access-list-hash` must be.
    pub fn hash(&self) -> [u8; 32] {
        keccak256(self.raw)
    }

    pub fn len(&self) -> usize {
        self.raw.len()
    }

    pub fn is_empty(&self) -> bool {
        self.body.is_empty()
    }

    /// The accounts the block touched, in the order of their addresses.
    pub fn accounts(&self) -> impl Iterator<Item = Changes<'a>> + 'a {
        let mut f = self.body;
        std::iter::from_fn(move || Changes::read(rlp::take(&mut f)?))
    }

    /// What the block did to `address` (`None`: it did not touch it).
    pub fn of(&self, address: &[u8; 20]) -> Option<Changes<'a>> {
        self.accounts().find(|c| c.address == *address)
    }
}

/// An access list written from its parts, as the specification orders them: for tests, and for whoever builds one.
/// `accounts`: address, slots written (slot, changes by index), slots read, balance, nonce and code changes.
pub mod write {
    use cochain_evm::rlp;

    fn num(n: &[u8], out: &mut Vec<u8>) {
        let skip = n.iter().take_while(|b| **b == 0).count();
        rlp::put_bytes(&n[skip..], out);
    }

    fn listed(items: &[u8], out: &mut Vec<u8>) {
        rlp::put_list(items, out);
    }

    fn indexed(changes: &[(u64, Vec<u8>)], number: bool, out: &mut Vec<u8>) {
        let mut all = Vec::new();
        for (index, x) in changes {
            let mut one = Vec::new();
            rlp::put_num(*index, &mut one);
            if number {
                num(x, &mut one);
            } else {
                rlp::put_bytes(x, &mut one);
            }
            listed(&one, &mut all);
        }
        listed(&all, out);
    }

    #[derive(Clone, Debug, Default)]
    pub struct Account {
        pub address: [u8; 20],
        pub writes: Vec<([u8; 32], Vec<(u64, Vec<u8>)>)>,
        pub reads: Vec<[u8; 32]>,
        pub balances: Vec<(u64, Vec<u8>)>,
        pub nonces: Vec<(u64, Vec<u8>)>,
        pub codes: Vec<(u64, Vec<u8>)>,
    }

    pub fn list(accounts: &[Account]) -> Vec<u8> {
        let mut all = Vec::new();
        for a in accounts {
            let (mut one, mut writes, mut reads) = (Vec::new(), Vec::new(), Vec::new());
            rlp::put_bytes(&a.address, &mut one);
            for (slot, changes) in &a.writes {
                let mut s = Vec::new();
                num(slot, &mut s);
                indexed(changes, true, &mut s);
                listed(&s, &mut writes);
            }
            listed(&writes, &mut one);
            for slot in &a.reads {
                num(slot, &mut reads);
            }
            listed(&reads, &mut one);
            indexed(&a.balances, true, &mut one);
            indexed(&a.nonces, true, &mut one);
            indexed(&a.codes, false, &mut one);
            listed(&one, &mut all);
        }
        let mut out = Vec::new();
        listed(&all, &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(n: u8) -> [u8; 32] {
        word(&[n])
    }

    #[test]
    fn a_list_is_read_account_by_account_and_says_what_holds_after_the_block() {
        let pool = write::Account {
            address: [0x88; 20],
            // slot 0 written by transactions 3 and 7 (the later holds), slot 4 cleared, slot 0x0100 set
            writes: vec![(slot(0), vec![(3, vec![0xaa; 32]), (7, vec![0x01, 0x02])]), (slot(4), vec![(3, vec![])]), (word(&[1, 0]), vec![(9, vec![0xff])])],
            reads: vec![slot(1), slot(8)],
            balances: vec![(3, vec![0x0d, 0xe0]), (7, vec![])],
            nonces: vec![(1, vec![5])],
            codes: vec![(1, vec![0x60, 0x80, 0x00])],
        };
        let looked_at = write::Account { address: [0x99; 20], ..Default::default() };
        let raw = write::list(&[pool, looked_at]);
        let bal = Bal::read(&raw).unwrap();
        assert_eq!((bal.hash(), bal.len(), bal.is_empty()), (keccak256(&raw), raw.len(), false));
        assert_eq!(bal.accounts().map(|c| c.address).collect::<Vec<_>>(), [[0x88; 20], [0x99; 20]]);
        let c = bal.of(&[0x88; 20]).unwrap();
        assert_eq!(c.writes().collect::<Vec<_>>(), [(slot(0), &[0x01u8, 0x02][..]), (slot(4), &[][..]), (word(&[1, 0]), &[0xff][..])]);
        assert_eq!(c.reads().collect::<Vec<_>>(), [slot(1), slot(8)]);
        assert_eq!((c.balance(), c.nonce(), c.code(), c.changed(), c.written()), (Some(&[][..]), Some(5), Some(&[0x60, 0x80, 0x00][..]), true, 3));
        let seen = bal.of(&[0x99; 20]).unwrap();
        assert_eq!((seen.balance(), seen.nonce(), seen.code(), seen.changed(), seen.written()), (None, None, None, false, 0));
        assert!(bal.of(&[0x77; 20]).is_none());
        // the bytes themselves, for one account that wrote 5 to slot 0 in the first transaction: numbers without their
        // leading zeros (slot 0 is the empty string), the four other lists empty
        let one = write::list(&[write::Account { address: [1; 20], writes: vec![(slot(0), vec![(1, vec![5])])], ..Default::default() }]);
        let mut want = vec![0xe1, 0xe0, 0x94];
        want.extend_from_slice(&[1u8; 20]);
        want.extend_from_slice(&[0xc6, 0xc5, 0x80, 0xc3, 0xc2, 0x01, 0x05, 0xc0, 0xc0, 0xc0, 0xc0]);
        assert_eq!(one, want);
        assert_eq!(Bal::read(&one).unwrap().of(&[1; 20]).unwrap().writes().collect::<Vec<_>>(), [(slot(0), &[5u8][..])]);

        // the empty list, and its hash as the specification gives it
        let empty = Bal::read(&[0xc0]).unwrap();
        assert!(empty.is_empty() && empty.accounts().next().is_none());
        assert_eq!(empty.hash()[..4], [0x1d, 0xcc, 0x4d, 0xe8]);

        // not lists: cut short, something after, an address of 19 bytes, a slot with no change, a value of 33 bytes, a
        // number with a leading zero, a field missing
        assert!(Bal::read(&raw[..raw.len() - 1]).is_none());
        let mut more = raw.clone();
        more.push(0x80);
        assert!(Bal::read(&more).is_none());
        let bad = |a: write::Account| Bal::read(&write::list(&[a])).is_none();
        assert!(!bad(write::Account { address: [1; 20], writes: vec![(slot(1), vec![(1, vec![9])])], ..Default::default() }));
        assert!(bad(write::Account { address: [1; 20], writes: vec![(slot(1), vec![])], ..Default::default() }));
        let mut wide = write::list(&[write::Account { address: [1; 20], writes: vec![(slot(1), vec![(1, vec![9; 32])])], ..Default::default() }]);
        assert!(Bal::read(&wide).is_some());
        let at = wide.iter().position(|b| *b == 0xa0).unwrap();
        wide[at + 1] = 0; // the value's first byte a zero: not the shortest spelling
        assert!(Bal::read(&wide).is_none());
        let (mut one, mut all, mut out) = (Vec::new(), Vec::new(), Vec::new());
        rlp::put_bytes(&[1u8; 19], &mut one);
        one.extend_from_slice(&[0xc0; 5]);
        rlp::put_list(&one, &mut all);
        rlp::put_list(&all, &mut out);
        assert!(Bal::read(&out).is_none());
        let (mut one, mut all, mut out) = (Vec::new(), Vec::new(), Vec::new());
        rlp::put_bytes(&[1u8; 20], &mut one);
        one.extend_from_slice(&[0xc0; 4]);
        rlp::put_list(&one, &mut all);
        rlp::put_list(&all, &mut out);
        assert!(Bal::read(&out).is_none());
    }
}
