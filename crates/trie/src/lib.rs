//! Ethereum's Merkle Patricia trie, as much of it as a node that keeps PART of the state needs.
//!
//! A chain commits to all of its state with one hash (the header's state root): the root of a trie of accounts, each
//! account holding the root of a trie of its own storage. Whoever has a root can check any piece of what is under it
//! without the rest:
//!
//! * [`proof`]: one key -- the nodes from the root down to it say what it holds, or that it holds nothing.
//! * [`range`]: a run of consecutive keys -- the same for both ends of the run, and the run itself must rebuild
//!   what lies between them: nothing can be left out of it or slipped into it. This is how the `snap` protocol hands
//!   over a contract's whole storage, a piece at a time, each piece checked alone.
//! * [`trie`]: a whole trie held in memory (a watched contract's storage), changed slot by slot; its root is
//!   rehashed only along what changed, and is compared with the root the chain commits to.
//! * [`part`]: chosen keys of a trie, held without the rest of it, and brought from root to root by proofs.
//!
//! Keys of one trie have one length (the state's are 32 bytes: Keccak-256 of an address or of a slot), so no key is
//! the beginning of another and a branch never holds a value of its own.

pub mod nibbles;
pub mod node;
pub mod part;
pub mod proof;
pub mod range;
pub mod trie;

pub use node::{root_of, subtree, Leaf, Link};
pub use part::Part;
pub use trie::Trie;

/// The root of a trie that holds nothing: Keccak-256 of the empty string's RLP (0x80).
pub const EMPTY_ROOT: [u8; 32] = [
    0x56, 0xe8, 0x1f, 0x17, 0x1b, 0xcc, 0x55, 0xa6, 0xff, 0x83, 0x45, 0xe6, 0x92, 0xc0, 0xf8, 0x6e, 0x5b, 0x48, 0xe0, 0x1b, 0x99, 0x6c, 0xad, 0xc0, 0x01, 0x62, 0x2f, 0xb5, 0xe3, 0x63, 0xb4, 0x21,
];

/// Why a proof was not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bad {
    /// A node on the way is not among the proof's.
    MissingNode,
    /// A node does not read as one, or is one no trie of such keys has.
    BadNode,
    /// The keys handed in are not in order, not of one length, lie before the range's start, or one has no value.
    BadLeaves,
    /// A key was handed in where the trie has none.
    ExtraLeaf,
    /// What the proof and the keys rebuild is not the root.
    RootMismatch,
}

#[cfg(test)]
pub(crate) mod testing {
    use shard_base::keccak::keccak256;

    /// Numbers that look random and are the same every run.
    pub struct Rng(pub u64);

    impl Rng {
        pub fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        pub fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
        /// A key as the state has them: the hash of something.
        pub fn key(&mut self) -> [u8; 32] {
            keccak256(&self.next().to_le_bytes())
        }
        /// A value of 1 to 33 bytes (a slot's RLP is no longer).
        pub fn value(&mut self) -> Vec<u8> {
            let n = 1 + self.below(33);
            (0..n).map(|_| self.next() as u8).collect()
        }
    }

    pub fn unhex(s: &str) -> Vec<u8> {
        (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
    }
}
