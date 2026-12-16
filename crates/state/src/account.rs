//! An account as the state trie holds it: `[nonce, balance, storage root, code hash]`.
//!
//! The `snap` protocol sends it "slim": an empty storage root and the hash of no code are written as empty strings.
//! Both forms are read here; the full one is written (what the trie's hash covers).

use cochain_evm::rlp;
use shard_trie::EMPTY_ROOT;

/// Keccak-256 of no bytes: the code hash of an account without code.
pub const NO_CODE: [u8; 32] = [
    0xc5, 0xd2, 0x46, 0x01, 0x86, 0xf7, 0x23, 0x3c, 0x92, 0x7e, 0x7d, 0xb2, 0xdc, 0xc7, 0x03, 0xc0, 0xe5, 0x00, 0xb6, 0x53, 0xca, 0x82, 0x27, 0x3b, 0x7b, 0xfa, 0xd8, 0x04, 0x5d, 0x85, 0xa4, 0x70,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub nonce: u64,
    /// Wei, big-endian, without leading zeros (empty: none).
    pub balance: Vec<u8>,
    pub storage_root: [u8; 32],
    pub code_hash: [u8; 32],
}

impl Default for Account {
    fn default() -> Self {
        Account { nonce: 0, balance: Vec::new(), storage_root: EMPTY_ROOT, code_hash: NO_CODE }
    }
}

impl Account {
    /// The account `raw` is, full or slim.
    pub fn read(raw: &[u8]) -> Option<Account> {
        let (list, rest) = rlp::item(raw)?;
        if !list.list || !rest.is_empty() {
            return None;
        }
        let mut f = list.body;
        let nonce = rlp::take(&mut f)?.uint()?;
        let balance = rlp::take(&mut f)?.num(32)?.to_vec();
        let hash = |it: rlp::Item, empty: [u8; 32]| match it.bytes()? {
            [] => Some(empty),
            b => b.try_into().ok(),
        };
        let storage_root = hash(rlp::take(&mut f)?, EMPTY_ROOT)?;
        let code_hash = hash(rlp::take(&mut f)?, NO_CODE)?;
        f.is_empty().then_some(Account { nonce, balance, storage_root, code_hash })
    }

    /// As the trie holds it.
    pub fn rlp(&self) -> Vec<u8> {
        let (mut items, mut out) = (Vec::with_capacity(110), Vec::with_capacity(112));
        rlp::put_num(self.nonce, &mut items);
        rlp::put_bytes(&self.balance, &mut items);
        rlp::put_bytes(&self.storage_root, &mut items);
        rlp::put_bytes(&self.code_hash, &mut items);
        rlp::put_list(&items, &mut out);
        out
    }

    pub fn has_code(&self) -> bool {
        self.code_hash != NO_CODE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cochain_core::keccak::keccak256;

    #[test]
    fn an_account_is_read_full_or_slim_and_written_full() {
        assert_eq!(keccak256(&[]), NO_CODE);
        let a = Account { nonce: 7, balance: vec![0x0d, 0xe0, 0xb6, 0xb3, 0xa7, 0x64, 0x00, 0x00], storage_root: [0x11; 32], code_hash: [0x22; 32] };
        assert_eq!(Account::read(&a.rlp()), Some(a.clone()));
        assert_eq!(a.rlp().len(), 2 + 1 + 9 + 33 + 33);
        // slim: no storage, no code
        let slim = [0xc4, 0x01, 0x80, 0x80, 0x80];
        let b = Account::read(&slim).unwrap();
        assert_eq!(b, Account { nonce: 1, ..Account::default() });
        assert!(!b.has_code() && a.has_code());
        assert_eq!(Account::read(&b.rlp()), Some(b));
        // not accounts: three fields, five, a root of 31 bytes, a balance with a leading zero, something after
        assert_eq!(Account::read(&[0xc3, 0x01, 0x80, 0x80]), None);
        assert_eq!(Account::read(&[0xc5, 0x01, 0x80, 0x80, 0x80, 0x80]), None);
        let mut short = vec![0xe3, 0x01, 0x80, 0x9f];
        short.extend_from_slice(&[7u8; 31]);
        short.push(0x80);
        assert_eq!(Account::read(&short), None);
        assert_eq!(Account::read(&[0xc6, 0x01, 0x82, 0x00, 0x01, 0x80, 0x80]), None);
        assert_eq!(Account::read(&[0xc4, 0x01, 0x80, 0x80, 0x80, 0x00]), None);
    }
}
