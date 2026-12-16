//! A watched contract: its account, and every slot of its storage.
//!
//! The storage is kept as the chain keeps it -- a trie whose keys are Keccak-256 of the slots and whose values are
//! the slots' values as RLP numbers -- because that is the form its root is computed from, and the form the `snap`
//! protocol delivers. A slot is asked for by its number all the same: the number is hashed, the value found.
//! (What the hashes are hashes OF is not known for slots that came from a peer; nothing here needs to know.)
//!
//! After a block: what the block's access list says of the contract is applied, and the trie's root is what the
//! account in the new state must name. Equal: every slot held is the chain's, proved. Not equal: the copy is wrong
//! and says so.

use crate::account::Account;
use crate::bal::Changes;
use shard_base::keccak::keccak256;
use shard_base::rlp;
use shard_trie::Trie;

pub struct Contract {
    pub address: [u8; 20],
    /// Keccak-256 of the address: where the account lies in the state trie.
    pub key: [u8; 32],
    /// The account as last proved, or as the blocks since have left it.
    pub account: Account,
    /// Every slot: Keccak-256 of its number -> its value's RLP.
    pub storage: Trie,
    pub code: Vec<u8>,
}

/// What a block's access list did to a contract.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// Slots set to a value that is not zero, slots cleared, and slots written with the value they had.
    pub set: u32,
    pub cleared: u32,
    pub same: u32,
}

/// A slot's value as the trie holds it: the RLP of the number, `value` being its bytes without leading zeros.
pub fn slot_rlp(value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len() + 1);
    rlp::put_bytes(value, &mut out);
    out
}

/// The number a trie's value stands for, as 32 bytes. `None`: not the RLP of a number of 32 bytes at the most.
pub fn slot_word(value: &[u8]) -> Option<[u8; 32]> {
    let (it, rest) = rlp::item(value)?;
    let n = it.num(32)?;
    rest.is_empty().then(|| crate::bal::word(n))
}

impl Contract {
    pub fn new(address: [u8; 20]) -> Contract {
        Contract { address, key: keccak256(&address), account: Account::default(), storage: Trie::new(), code: Vec::new() }
    }

    /// A slot's value (zero where the storage holds nothing).
    pub fn slot(&self, slot: &[u8; 32]) -> [u8; 32] {
        self.storage.get(&keccak256(slot)).and_then(slot_word).unwrap_or([0; 32])
    }

    /// Sets a slot (`value`: big-endian, leading zeros or not; zero clears it). Returns whether the storage changed.
    pub fn set_slot(&mut self, slot: &[u8; 32], value: &[u8]) -> bool {
        let (key, skip) = (keccak256(slot), value.iter().take_while(|b| **b == 0).count());
        if skip == value.len() {
            self.storage.remove(&key)
        } else {
            self.storage.insert(&key, &slot_rlp(&value[skip..]))
        }
    }

    /// What a block's access list says of this account, applied: its slots, balance, nonce and code after the block.
    /// The storage root the account names is set to the storage's own afterwards ([`Contract::root`]).
    pub fn apply(&mut self, changes: &Changes) -> Applied {
        self.apply_told(changes, &mut |_, _| {})
    }

    /// [`Contract::apply`], and every slot that changed is told: its key as the chain keys it (the hash of its
    /// number) and its value after (empty: cleared).
    pub fn apply_told(&mut self, changes: &Changes, each: &mut dyn FnMut([u8; 32], &[u8])) -> Applied {
        let mut a = Applied::default();
        for (slot, value) in changes.writes() {
            let changed = self.set_slot(&slot, value);
            if changed {
                each(keccak256(&slot), value);
            }
            match (changed, value.is_empty()) {
                (false, _) => a.same += 1,
                (true, true) => a.cleared += 1,
                (true, false) => a.set += 1,
            }
        }
        if let Some(b) = changes.balance() {
            self.account.balance = b.to_vec();
        }
        if let Some(n) = changes.nonce() {
            self.account.nonce = n;
        }
        if let Some(code) = changes.code() {
            self.code = code.to_vec();
            self.account.code_hash = keccak256(code);
        }
        self.account.storage_root = self.storage.root();
        a
    }

    /// The root of the storage as it is held.
    pub fn root(&mut self) -> [u8; 32] {
        self.storage.root()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bal::{word, write, Bal};
    use shard_trie::{root_of, subtree, Leaf, EMPTY_ROOT};

    #[test]
    fn a_blocks_access_list_moves_a_contract_to_the_state_after_the_block() {
        let address = [0x88u8; 20];
        let mut c = Contract::new(address);
        assert_eq!((c.root(), c.slot(&word(&[0])), c.key), (EMPTY_ROOT, [0u8; 32], keccak256(&address)));
        // before: slots 0, 1, 2
        for (n, v) in [(0u8, vec![0x10u8; 32]), (1, vec![0, 0, 0x22]), (2, vec![0x33])] {
            assert!(c.set_slot(&word(&[n]), &v));
        }
        assert_eq!(c.slot(&word(&[1])), word(&[0x22]));
        assert_eq!(c.storage.len(), 3);
        // the block: slot 0 rewritten twice, slot 1 cleared, slot 2 written with what it held, slot 9 new; balance and nonce
        let list = write::list(&[
            write::Account { address: [0x11; 20], writes: vec![(word(&[0]), vec![(1, vec![0xee])])], ..Default::default() },
            write::Account {
                address,
                writes: vec![(word(&[0]), vec![(1, vec![0x44]), (5, vec![0x55, 0x66])]), (word(&[1]), vec![(2, vec![])]), (word(&[2]), vec![(2, vec![0x33])]), (word(&[9]), vec![(6, vec![0x99; 32])])],
                reads: vec![word(&[7])],
                balances: vec![(5, vec![0x01, 0x00])],
                nonces: vec![(5, vec![2])],
                codes: vec![],
            },
        ]);
        let bal = Bal::read(&list).unwrap();
        let applied = c.apply(&bal.of(&address).unwrap());
        assert_eq!(applied, Applied { set: 2, cleared: 1, same: 1 });
        assert_eq!((c.slot(&word(&[0])), c.slot(&word(&[1])), c.slot(&word(&[2])), c.slot(&word(&[9]))), (word(&[0x55, 0x66]), [0u8; 32], word(&[0x33]), [0x99; 32]));
        assert_eq!((c.account.nonce, c.account.balance.clone(), c.account.has_code()), (2, vec![0x01, 0x00], false));
        // its root is the root of a trie of exactly those slots, hashed and written as the chain writes them
        let mut slots: Vec<([u8; 32], Vec<u8>)> = [(0u8, vec![0x55u8, 0x66]), (2, vec![0x33]), (9, vec![0x99; 32])].iter().map(|(n, v)| (keccak256(&word(&[*n])), slot_rlp(v))).collect();
        slots.sort();
        let leaves: Vec<Leaf> = slots.iter().map(|(k, v)| Leaf { key: k, value: v }).collect();
        let root = c.root();
        assert_eq!(root, root_of(&subtree(&leaves, 0)));
        assert_eq!(c.account.storage_root, root);
        // a value is one byte for a small number, the byte itself; 33 bytes for a full word
        assert_eq!((slot_rlp(&[0x33]), slot_rlp(&[0x99; 32]).len(), slot_word(&[0x82, 0x55, 0x66])), (vec![0x33], 33, Some(word(&[0x55, 0x66]))));
        assert_eq!(slot_word(&[0x82, 0x00, 0x66]), None);
        // code set by a block
        let list = write::list(&[write::Account { address, codes: vec![(1, vec![0x60, 0x00])], ..Default::default() }]);
        c.apply(&Bal::read(&list).unwrap().of(&address).unwrap());
        assert_eq!((c.code.clone(), c.account.code_hash), (vec![0x60, 0x00], keccak256(&[0x60, 0x00])));
    }
}
