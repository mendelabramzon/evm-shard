//! The transport of an execution network's peers, and where peers are found: cochain's own files (`cochain-devp2p`),
//! copied so that evm-shard is built alone. Each file says where it came from.
//!
//! The RLPx handshake ([`handshake`], [`ecies`]), encrypted frames ([`frame`]), the base protocol's messages and
//! `eth`'s ([`wire`]); a node's address and the public DNS lists of them ([`nodes`]), and discv4 ([`discv4`]). What
//! is asked over a session, and how answers are waited for, is `shard-net`'s.

pub mod discv4;
pub mod ecies;
pub mod frame;
pub mod handshake;
pub mod nodes;
pub mod wire;
