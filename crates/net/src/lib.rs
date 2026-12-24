//! A peer of a chain's execution network that asks for pieces of its state and keeps no chain.
//!
//! The transport is cochain's (`cochain-devp2p`: the RLPx handshake, frames, the `eth` protocol's wire). What is added
//! here is the asking: a session ([`peer`]) offers `eth` and `snap`, says the peer's own Status back to it (the same
//! chain, the same fork, by construction), and then sends requests and waits for their answers --
//!
//! * `eth`: headers (the state root a block commits to), a block's receipts ([`receipts`]: what its transactions logged) and
//!   transactions, and since `eth/71` its access list (EIP-7928: every account and slot the block wrote, with the values
//!   after it);
//! * `snap` ([`snap`]): an account with the nodes that prove it, a contract's storage as runs of consecutive slots
//!   each with its proof, contract code by its hash, trie nodes by their place (`snap/1`), access lists (`snap/2`).
//!
//! Nothing an answer says is taken on the peer's word: every piece is checked against a hash already held
//! (`shard-trie`), by whoever asked. A peer can refuse, stall or lie; it cannot make a wrong value pass.
//!
//! On a chain whose nodes still tell each other of blocks a session can have an [`Ear`] for them.
//!
//! Candidates come from the public DNS node lists or a file of `enode://` URLs ([`find`]), or from a walk of the discovery that
//! asks everybody which chain it is on ([`roam`]).

pub mod find;
pub mod peer;
pub mod receipts;
pub mod roam;
pub mod snap;

pub use peer::{Ear, Fail, Peer};
