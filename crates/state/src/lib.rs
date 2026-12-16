//! The part of a chain's state that is kept.
//!
//! * [`account`]: an account as the state trie holds it -- nonce, balance, the root of its storage, the hash of its
//!   code.
//! * [`bal`]: a block's access list (EIP-7928, Ethereum's Amsterdam fork): every account and storage slot the block
//!   touched, and for each one it changed the value after each transaction. The block's header commits to its hash,
//!   so a node that keeps a few contracts learns from it alone -- without running one transaction -- exactly what
//!   changed in them, and that nothing else did.
//! * [`contract`]: a watched contract: its account and every slot of its storage in a trie of its own, so that after
//!   each block the root of what is held can be set against the root the chain commits to.

pub mod account;
pub mod bal;
pub mod contract;

pub use account::Account;
pub use bal::Bal;
pub use contract::Contract;
