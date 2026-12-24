//! A listen-only peer of an OP Stack chain's network (Base, OP Mainnet, Unichain, ..): every block as the sequencer
//! gossips it, signed, with the root of the state after it.
//!
//! libp2p, as much of it as a listener needs: TCP, multistream-select, Noise (XX, X25519, ChaCha20-Poly1305,
//! SHA-256) with a secp256k1 identity, yamux, gossipsub (subscribe, graft, IHAVE -> IWANT; nothing published, nothing
//! forwarded), identify and ping answered. The blocks: snappy, a sequencer's signature, SSZ.
//!
//! Its peers are found by node discovery v5 (`discv5`): the chain's bootstrap nodes serve discovery only, and the DHT
//! names the nodes that gossip.

pub mod block;
pub mod discv5;
pub mod noise;
pub mod peer;
pub mod wire;
