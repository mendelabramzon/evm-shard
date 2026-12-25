//! Which of BNB Smart Chain's blocks is its newest, and which are final, by the signatures of its validators.
//!
//! Twenty-one validators make the chain's blocks by turns, eight in a row each, one every 0.45 s (Parlia, the chain's own rules; read in
//! its client bsc, v1.8.3). Who makes a block seals it: an ECDSA signature at the end of its header ([`sealer`]). And all of them
//! vote for each block once they have run it, with keys of BLS. The next block's header carries the votes of two thirds of them, added
//! up to one signature ([`Votes`]). The block they are for is *justified* then, and the one before it is *final* if it was
//! justified just before. So a block is final 0.9 s after it was made, and what proves it stands in headers that go round anyway.
//!
//! Who the validators are stands in the header of every thousandth block: the first of an epoch. A [`Light`] holds one such header on
//! trust. The next epoch's is taken when it is final by the votes of the validators known before it, and so on.
//!
//! What such signatures are worth. From a validator that sealed two blocks at one height, on the same parent, the chain takes 200 BNB
//! of its stake, and its place, if somebody shows it both within 192,000 blocks: a day. Two on different parents are no proof (the
//! client's `verifyDoubleSignEvidence`): whoever seals blocks on parents that he made up loses nothing. For false votes there is the
//! same rule, and it is switched off (`enableMaliciousVoteSlash` of the contract 0x..1001 is false; read on 2026-12-24). So a final
//! block is worth the word of fourteen validators of twenty-one, and no stake; and a seal says nothing of a block whose parent is not
//! known.
//!
//! No clock, no network and no file here: bytes in, what they prove out.

mod light;
mod seal;
mod votes;

pub use light::{Light, Set};
pub use seal::{sealer, time};
pub use votes::Votes;

pub type Root = [u8; 32];
/// A block: its number and its hash.
pub type Point = (u64, Root);

/// The chain's number.
pub const CHAIN: u64 = 56;
/// The validators are named anew in the header of every so manieth block.
pub const EPOCH: u64 = 1000;
/// How old a header that is held on trust may be, in seconds. For so long the chain takes a proof that somebody sealed two blocks on
/// one parent (`felonySlashScope` of the contract 0x..1001: 192,000 blocks. The stake itself is bound for a week after it was called
/// back). Of a second history, sealed and voted for by those whom the header names, that is the first block alone: the day is no
/// price that they would pay, but the longer ago the header, the more of them have left the chain and have nothing to lose there.
pub const LOCKED: u64 = 24 * 3600;

/// Why a header or the votes in it do not count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wrong {
    /// It is not what a node of the chain would take.
    Refused(&'static str),
    /// The validators of the block are not known (their epoch's header is not).
    NoSet(u64),
    /// So many of so many voted, and so many are needed.
    TooFew(usize, usize, usize),
    /// They voted, and the signature is not theirs.
    NotTheirs,
}

impl std::fmt::Display for Wrong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Wrong::Refused(why) => f.write_str(why),
            Wrong::NoSet(n) => write!(f, "the validators of block {n} are not known"),
            Wrong::TooFew(n, of, enough) => write!(f, "votes of {n} validators of {of}, and {enough} are needed"),
            Wrong::NotTheirs => f.write_str("a signature that is not that of the validators it names"),
        }
    }
}

/// `extraData` as it is made up: 32 bytes of its maker's own; in an epoch's first header the validators; the votes; the seal.
pub(crate) struct Extra<'a> {
    pub validators: Option<(&'a [u8], u8)>,
    pub votes: &'a [u8],
    pub seal: &'a [u8; 65],
}

/// The bytes that a validator takes in an epoch's header: its account, its key.
pub(crate) const MEMBER: usize = 20 + 48;

impl<'a> Extra<'a> {
    pub fn of(h: &shard_base::header::Header<'a>) -> Result<Extra<'a>, Wrong> {
        let short = Wrong::Refused("extraData that ends too soon");
        let all = h.fields[12].bytes().ok_or(short.clone())?;
        let (rest, seal) = all.split_last_chunk::<65>().ok_or(short.clone())?;
        let mut rest = rest.get(32..).ok_or(short.clone())?;
        let mut validators = None;
        if h.number().ok_or(Wrong::Refused("no number"))? % EPOCH == 0 {
            // how many; each one's account and key; how many blocks a turn has
            let (n, more) = rest.split_first().ok_or(short.clone())?;
            let (members, more) = more.split_at_checked(*n as usize * MEMBER).ok_or(short.clone())?;
            let (turn, more) = more.split_first().ok_or(short)?;
            (validators, rest) = (Some((members, *turn)), more);
        }
        Ok(Extra { validators, votes: rest, seal })
    }
}

/// The curve's tables, made once.
pub(crate) fn secp() -> &'static secp256k1::Secp256k1<secp256k1::VerifyOnly> {
    static CTX: std::sync::OnceLock<secp256k1::Secp256k1<secp256k1::VerifyOnly>> = std::sync::OnceLock::new();
    CTX.get_or_init(secp256k1::Secp256k1::verification_only)
}
