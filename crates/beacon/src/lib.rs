//! Which block is Ethereum's newest, by the signatures of its validators.
//!
//! A light client holds one thing on trust: the root of one beacon block, no older than some weeks. From there on all
//! else is proved. The block's state names a committee of 512 validators ([`Light`]); two thirds of it sign the newest
//! block's root in every slot, some eight seconds into it ([`Votes`]); every 27 hours the committee is another, named by a
//! state that the one before it signed for. The block itself is hashed whole ([`block`]), so that what is known of its
//! root is known of the execution block in it.
//!
//! Before the committee has voted there is the proposer's own signature ([`Proposers`]): the one validator whose turn it
//! was says that this is its block, at the moment the block arrives.
//!
//! What such votes are worth is written in `docs/research/2026-12-22/heads.md`: no one loses a stake for a false one, and
//! nobody was found who bought two thirds of a committee drawn from all validators. Finality is worth more and comes a
//! quarter of an hour later ([`Light::finality`]).
//!
//! No clock, no network and no file here: bytes in, what they prove out.

pub mod block;
mod light;
mod proof;
mod proposers;
pub mod ssz;
mod votes;
mod wide;

pub use light::{Light, Stands, Wrong, ENOUGH};
pub use proof::Plan;
pub use proposers::Proposers;
pub use votes::{Contribution, Votes};

pub use blst::min_pk::PublicKey;
use blst::min_pk::Signature;
use blst::BLST_ERROR;
use ssz::{pair, Root};

/// Slots of an epoch; of the time one sync committee serves; how long a slot is.
pub const EPOCH: u64 = 32;
pub const PERIOD: u64 = 8192;
pub const SLOT_NS: u64 = 12_000_000_000;

/// A network, as far as its signatures name it.
pub struct Net {
    /// The execution layer's number of it.
    pub chain: u64,
    /// When its slot 0 began, in seconds.
    pub genesis: u64,
    pub validators_root: Root,
    /// Fulu's version (no block of before it is read here), Gloas's, and the epoch Gloas begins at.
    fulu: [u8; 4],
    gloas: [u8; 4],
    gloas_epoch: u64,
}

const fn root(hex: &[u8; 64]) -> Root {
    const fn digit(c: u8) -> u8 {
        if c >= b'a' { c - b'a' + 10 } else { c - b'0' }
    }
    let (mut r, mut i) = ([0; 32], 0);
    while i < 32 {
        r[i] = digit(hex[2 * i]) << 4 | digit(hex[2 * i + 1]);
        i += 1;
    }
    r
}

/// Ethereum itself, and the test network that is ahead of it.
pub static NETS: [Net; 2] = [
    Net {
        chain: 1,
        genesis: 1_606_824_023,
        validators_root: root(b"4b363db94e286120d76eb905340fdd4e54bfe9f06bf33ff6cf5ad27f511bfe95"),
        fulu: [6, 0, 0, 0],
        gloas: [7, 0, 0, 0],
        gloas_epoch: 505_600, // 2027-01-26 14:40:23 UTC
    },
    Net {
        chain: 560_048,
        genesis: 1_742_213_400,
        validators_root: root(b"212f13fc4df078b6cb7db228f1c8307566dcecf900867401a92023d7ba99cb5f"),
        fulu: [0x70, 0, 9, 0x10],
        gloas: [0x80, 0, 9, 0x10],
        gloas_epoch: 143_616, // 2026-12-15
    },
];

/// Who signs: the first byte of what a signature is mixed with.
pub(crate) const BY_PROPOSER: u8 = 0;
pub(crate) const BY_COMMITTEE: u8 = 7;

impl Net {
    pub fn of(chain: u64) -> Option<&'static Net> {
        NETS.iter().find(|n| n.chain == chain)
    }

    /// Whether a slot is Gloas's.
    pub fn gloas_at(&self, slot: u64) -> bool {
        slot / EPOCH >= self.gloas_epoch
    }

    /// The slot that is running at a time (nanoseconds), and when a slot began.
    pub fn slot_at(&self, ns: u64) -> u64 {
        ns.saturating_sub(self.genesis * 1_000_000_000) / SLOT_NS
    }

    pub fn begins(&self, slot: u64) -> u64 {
        self.genesis * 1_000_000_000 + slot * SLOT_NS
    }

    /// Whether what was heard at this time (ns) can be of this slot: nobody makes a block or a vote before its slot begins (clocks
    /// differ by half a second: the network's own rule), and what is of more than `late` slots ago is not looked for any more.
    pub fn in_time(&self, slot: u64, heard: u64, late: u64) -> bool {
        let now = self.slot_at(heard.saturating_add(500_000_000));
        slot <= now && now - slot <= late
    }

    /// What is signed of a block's root: the root, mixed with who signs, the fork of the slot and the network.
    pub(crate) fn message(&self, by: u8, slot: u64, root: &Root) -> Root {
        self.message_as(self.gloas_at(slot), by, root)
    }

    /// The same under the name of Gloas or of Fulu, whichever is the slot's.
    pub(crate) fn message_as(&self, gloas: bool, by: u8, root: &Root) -> Root {
        let mut version = [0; 32];
        version[..4].copy_from_slice(if gloas { &self.gloas } else { &self.fulu });
        let mut domain = [0; 32];
        domain[0] = by;
        domain[4..].copy_from_slice(&pair(&version, &self.validators_root)[..28]);
        pair(root, &domain)
    }
}

/// The committee's time a slot is in.
pub fn period(slot: u64) -> u64 {
    slot / PERIOD
}

/// A validator's public key, read and checked.
pub fn key(b: &[u8]) -> Option<PublicKey> {
    PublicKey::key_validate(b).ok()
}

/// Whether all of `keys` signed `message`, their signatures added to one. (BSC's validators vote with the same kind: `shard-bsc`.)
pub fn signed(keys: &[&PublicKey], message: &Root, signature: &[u8; 96]) -> bool {
    const SUITE: &[u8] = b"BLS_SIG_BLS12381G2_XMD:SHA-256_SSWU_RO_POP_";
    !keys.is_empty() && Signature::from_bytes(signature).is_ok_and(|s| s.fast_aggregate_verify(true, message, SUITE, keys) == BLST_ERROR::BLST_SUCCESS)
}
