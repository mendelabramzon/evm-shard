//! The committee whose votes count, from a root one starts from to the present.

use crate::block::{exec_header, number, Exec, Header, Sync};
use crate::ssz::{fields, lies_in, pair, Kind, Root};
use crate::{key, period, signed, Net, BY_COMMITTEE};
use blst::min_pk::PublicKey;
use std::collections::BTreeMap;
use std::fmt;
use Kind::Bytes;

/// Votes of a committee's 512 that are enough: two thirds.
pub const ENOUGH: u32 = 342;

/// Why something is not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrong {
    /// Its bytes are no such message.
    Layout,
    /// It is not of the block that is trusted.
    NotTrusted,
    /// What it says lies in a state does not.
    Proof(&'static str),
    /// Its slots are in no order in which it could be true.
    Order,
    /// The committee of that time is not known: the update of the time before it brings it.
    NoCommittee(u64),
    /// So many of 512 signed it, and that is not enough.
    TooFew(u32),
    /// The signature is not theirs.
    Signature,
}

impl fmt::Display for Wrong {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Wrong::Layout => write!(f, "not such a message"),
            Wrong::NotTrusted => write!(f, "not of the block that is trusted"),
            Wrong::Proof(what) => write!(f, "{what}: not in the state it is said to be in"),
            Wrong::Order => write!(f, "slots in no possible order"),
            Wrong::NoCommittee(p) => write!(f, "the committee of period {p} is not known"),
            Wrong::TooFew(n) => write!(f, "signed by {n} of 512"),
            Wrong::Signature => write!(f, "a signature that is not the committee's"),
        }
    }
}

/// A block that two thirds of the committee signed, and the execution block it says is the chain's: the one in it, or,
/// from Gloas on, the one before the one it bids for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stands {
    pub header: Header,
    pub signers: u32,
    pub hash: Root,
    /// That execution block's number and the root of its state, where they are said (before Gloas).
    pub more: Option<(u64, Root)>,
}

struct Committee {
    keys: Vec<PublicKey>,
    root: Root,
}

const HEADER: Kind = Bytes(112);
const COMMITTEE: Kind = Bytes(512 * 48 + 48);
const SYNC: Kind = Bytes(160);
const SLOT: Kind = Bytes(8);
/// A header before Gloas has a part without a size in it (the execution block's header with its extra data).
const OPEN: Kind = Kind::Basics { size: 1, most: None };

/// Where things lie in a state and a block's body, and how the light client's messages are laid out: by fork.
struct Fork {
    finalized: u64,
    current: u64,
    next: u64,
    exec: u64,
    header: &'static [Kind],
    bootstrap: &'static [Kind],
    update: &'static [Kind],
    finality: &'static [Kind],
    optimistic: &'static [Kind],
}

static ELECTRA: Fork = Fork {
    finalized: 169,
    current: 86,
    next: 87,
    exec: 25,
    header: &[HEADER, OPEN, Bytes(4 * 32)],
    bootstrap: &[OPEN, COMMITTEE, Bytes(6 * 32)],
    update: &[OPEN, COMMITTEE, Bytes(6 * 32), OPEN, Bytes(7 * 32), SYNC, SLOT],
    finality: &[OPEN, OPEN, Bytes(7 * 32), SYNC, SLOT],
    optimistic: &[OPEN, SYNC, SLOT],
};
const GLOAS_HEADER: Kind = Bytes(112 + 32 + 11 * 32);
static GLOAS: Fork = Fork {
    finalized: 735,
    current: 2945,
    next: 2946,
    exec: 2856,
    header: &[HEADER, Bytes(32), Bytes(11 * 32)],
    bootstrap: &[GLOAS_HEADER, COMMITTEE, Bytes(11 * 32)],
    update: &[GLOAS_HEADER, COMMITTEE, Bytes(11 * 32), GLOAS_HEADER, Bytes(9 * 32), SYNC, SLOT],
    finality: &[GLOAS_HEADER, GLOAS_HEADER, Bytes(9 * 32), SYNC, SLOT],
    optimistic: &[GLOAS_HEADER, SYNC, SLOT],
};

/// The committees that are known, each proved by the one before it.
pub struct Light {
    net: &'static Net,
    committees: BTreeMap<u64, Committee>,
}

impl Light {
    /// Begins at the block whose root is `trusted`, with a node's `light_client_bootstrap` of it.
    pub fn start(net: &'static Net, trusted: &Root, bootstrap: &[u8]) -> Result<(Light, Header), Wrong> {
        let (fork, f) = Light::cut(net, bootstrap, |f| f.bootstrap)?;
        let header = Light::header(fork, f[0])?.0;
        if header.root() != *trusted {
            return Err(Wrong::NotTrusted);
        }
        let c = Committee::read(f[1]).ok_or(Wrong::Layout)?;
        if !lies_in(&c.root, f[2], fork.current, &header.state_root) {
            return Err(Wrong::Proof("the committee"));
        }
        Ok((Light { net, committees: [(period(header.slot), c)].into() }, header))
    }

    pub fn net(&self) -> &'static Net {
        self.net
    }

    /// The times whose committees are known.
    pub fn periods(&self) -> impl Iterator<Item = u64> + '_ {
        self.committees.keys().copied()
    }

    /// The layout a message is in, by the block it is about (its first field is that block's header), and its fields.
    fn cut<'a>(net: &Net, b: &'a [u8], layout: fn(&Fork) -> &'static [Kind]) -> Result<(&'static Fork, Vec<&'a [u8]>), Wrong> {
        [&GLOAS, &ELECTRA]
            .into_iter()
            .find_map(|fork| {
                let f = fields(layout(fork), b)?;
                let slot = number(f[0].get(..8)?);
                (net.gloas_at(slot) == std::ptr::eq(fork, &GLOAS)).then_some((fork, f))
            })
            .ok_or(Wrong::Layout)
    }

    /// A header as the light client's messages carry it: the beacon block's own, and what is said of the execution block.
    fn header<'a>(fork: &Fork, b: &'a [u8]) -> Result<(Header, &'a [u8], &'a [u8]), Wrong> {
        let f = fields(fork.header, b).ok_or(Wrong::Layout)?;
        Ok((Header::read(f[0]).ok_or(Wrong::Layout)?, f[1], f[2]))
    }

    /// How many of the committee signed for `root` in `slot`, if the signature is theirs. `bits`: which of them, from the
    /// `from`th on.
    pub(crate) fn voted(&self, root: &Root, slot: u64, from: usize, bits: &[u8], signature: &[u8; 96]) -> Result<u32, Wrong> {
        // (a slot's votes go into the next slot's block, and are its committee's)
        let p = period(slot + 1);
        let c = self.committees.get(&p).ok_or(Wrong::NoCommittee(p))?;
        let keys: Vec<&PublicKey> = c.keys.iter().skip(from).zip((0..bits.len() * 8).map(|i| bits[i / 8] >> (i % 8) & 1 == 1)).filter(|(_, is)| *is).map(|(k, _)| k).collect();
        if keys.is_empty() {
            return Err(Wrong::TooFew(0));
        }
        let message = self.net.message(BY_COMMITTEE, slot, root);
        signed(&keys, &message, signature).then_some(keys.len() as u32).ok_or(Wrong::Signature)
    }

    /// The votes for a block's root as a later block carries them: `slot` is the one before that block's.
    pub fn signed(&self, root: &Root, slot: u64, sync: &Sync) -> Result<u32, Wrong> {
        let n = sync.count();
        if n < ENOUGH {
            return Err(Wrong::TooFew(n));
        }
        self.voted(root, slot, 0, &sync.bits, &sync.signature)
    }

    /// The header a message attests, once two thirds signed it.
    fn attested(&self, header: Header, sync: &[u8], signed_in: &[u8]) -> Result<u32, Wrong> {
        let at = number(signed_in);
        if at <= header.slot {
            return Err(Wrong::Order);
        }
        self.signed(&header.root(), at - 1, &Sync::read(sync).ok_or(Wrong::Layout)?)
    }

    /// A `light_client_update`: the committee of the time after the one it was signed in, now known. Which one that is.
    pub fn next(&mut self, update: &[u8]) -> Result<u64, Wrong> {
        let (fork, f) = Light::cut(self.net, update, |f| f.update)?;
        let header = Light::header(fork, f[0])?.0;
        let p = period(header.slot);
        if period(number(f[6])) != p {
            return Err(Wrong::Order);
        }
        self.attested(header, f[5], f[6])?;
        let c = Committee::read(f[1]).ok_or(Wrong::Layout)?;
        if !lies_in(&c.root, f[2], fork.next, &header.state_root) {
            return Err(Wrong::Proof("the next committee"));
        }
        self.committees.insert(p + 1, c);
        // (what is long past is not asked for again)
        while self.committees.len() > 3 {
            self.committees.pop_first();
        }
        Ok(p + 1)
    }

    /// A `light_client_finality_update`: the newest block that is final, by the state of one that two thirds signed.
    pub fn finality(&self, b: &[u8]) -> Result<Header, Wrong> {
        let (fork, f) = Light::cut(self.net, b, |f| f.finality)?;
        let header = Light::header(fork, f[0])?.0;
        let last = Light::header(fork, f[1])?.0;
        self.attested(header, f[3], f[4])?;
        if last.slot > header.slot {
            return Err(Wrong::Order);
        }
        lies_in(&last.root(), f[2], fork.finalized, &header.state_root).then_some(last).ok_or(Wrong::Proof("the final block"))
    }

    /// A `light_client_optimistic_update`: the newest block that two thirds signed, and the execution block it stands on.
    pub fn newest(&self, b: &[u8]) -> Result<Stands, Wrong> {
        let (fork, f) = Light::cut(self.net, b, |f| f.optimistic)?;
        let (header, exec, path) = Light::header(fork, f[0])?;
        let signers = self.attested(header, f[1], f[2])?;
        let (leaf, hash, more) = if std::ptr::eq(fork, &GLOAS) {
            let h: Root = exec.try_into().map_err(|_| Wrong::Layout)?;
            (h, h, None)
        } else {
            let Some((r, Exec::Carries { number, hash, state_root })) = exec_header(exec) else { return Err(Wrong::Layout) };
            (r, hash, Some((number, state_root)))
        };
        lies_in(&leaf, path, fork.exec, &header.body_root).then_some(Stands { header, signers, hash, more }).ok_or(Wrong::Proof("the execution block"))
    }
}

impl Committee {
    fn read(b: &[u8]) -> Option<Committee> {
        const KEYS: Kind = Kind::Vector { of: &Bytes(48), n: 512 };
        let (keys, whole) = b.split_at_checked(512 * 48)?;
        // (the 512 keys, and their sum beside them)
        let root = pair(&KEYS.root(keys)?, &Bytes(48).root(whole)?);
        Some(Committee { keys: keys.chunks(48).map(key).collect::<Option<_>>()?, root })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn root_of(hex: &str) -> Root {
        std::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
    }

    pub const MAIN: (&str, &[u8], &[u8], &[u8], &[u8]) = (
        "168900bf27fe51579cb1bde29d834afdd314f89db089829caa0289fc3af44f9d",
        include_bytes!("../tests/data/mainnet-bootstrap.ssz"),
        include_bytes!("../tests/data/mainnet-update-1944.ssz"),
        include_bytes!("../tests/data/mainnet-finality.ssz"),
        include_bytes!("../tests/data/mainnet-optimistic.ssz"),
    );
    pub const HOODI: (&str, &[u8], &[u8], &[u8], &[u8]) = (
        "493feb09ed122a3cb9c092031b22687ebe7833491a134750d85e5b8916d5f670",
        include_bytes!("../tests/data/hoodi-bootstrap.ssz"),
        include_bytes!("../tests/data/hoodi-update-567.ssz"),
        include_bytes!("../tests/data/hoodi-finality.ssz"),
        include_bytes!("../tests/data/hoodi-optimistic.ssz"),
    );

    /// What the public nodes of both networks gave on 2026-12-22: mainnet's in Fulu's layout, Hoodi's in Gloas's.
    #[test]
    fn from_one_root_to_the_newest_block_by_the_networks_own_messages() {
        for (chain, (trusted, bootstrap, update, finality, optimistic)) in [(1, MAIN), (560_048, HOODI)] {
            let net = Net::of(chain).unwrap();
            let trusted = root_of(trusted);
            let (mut light, first) = Light::start(net, &trusted, bootstrap).unwrap();
            assert_eq!(first.root(), trusted);
            let p = period(first.slot);
            assert_eq!((light.next(update), light.periods().collect::<Vec<_>>()), (Ok(p + 1), vec![p, p + 1]));
            let last = light.finality(finality).unwrap();
            assert!(last.slot >= first.slot && last.slot % 32 == 0, "{last:?}");
            let s = light.newest(optimistic).unwrap();
            assert!(s.header.slot > last.slot && s.signers >= ENOUGH && s.more.is_some() == (chain == 1), "{s:?}");
            // another block's root, and every part of a message changed: nothing is taken
            assert_eq!(Light::start(net, &[1; 32], bootstrap).err(), Some(Wrong::NotTrusted));
            let other = Net::of(if chain == 1 { 560_048 } else { 1 }).unwrap();
            assert!(Light::start(other, &trusted, bootstrap).is_err(), "the other network's fork is another at that slot");
            let changed = |b: &[u8], i: usize| {
                let mut b = b.to_vec();
                b[i] ^= 1;
                b
            };
            for i in (0..bootstrap.len()).step_by(1009) {
                assert!(Light::start(net, &trusted, &changed(bootstrap, i)).is_err() || chain == 1 && i >= bootstrap.len() - 860, "byte {i}");
            }
            for i in (0..optimistic.len()).step_by(61) {
                assert!(light.newest(&changed(optimistic, i)).is_err(), "byte {i} of the newest");
            }
            // (what the message says of the execution blocks, after each header's own 112 bytes, is not read here, and the slot
            // it was signed in says only whose votes these are: no slot is signed. Every other byte is held to the signature,
            // and each byte of the votes and the signature is tried)
            let f = fields(if net.gloas_at(last.slot) { GLOAS.finality } else { ELECTRA.finality }, finality).unwrap();
            let place = |b: &[u8]| b.as_ptr() as usize - finality.as_ptr() as usize;
            let unread = |i: usize| f[..2].iter().any(|h| (place(h) + 112..place(h) + h.len()).contains(&i)) || (place(f[4])..place(f[4]) + 8).contains(&i);
            for i in (0..finality.len()).step_by(7).chain(place(f[3])..place(f[3]) + 160) {
                let r = light.finality(&changed(finality, i));
                assert!(r.is_err() || unread(i) && r == Ok(last), "byte {i} of finality: {r:?}");
            }
            for i in (0..update.len()).step_by(2003) {
                let r = light.next(&changed(update, i));
                assert!(r.is_err() || i > 25_000, "byte {i} of the update: {r:?}");
            }
            for n in [0, 1, 100, 112, 500] {
                assert_eq!(light.newest(&optimistic[..n]).err(), Some(Wrong::Layout), "{n} bytes");
            }
            assert!(light.newest(&optimistic[..optimistic.len() - 1]).is_err());
        }
    }

    #[test]
    fn a_time_whose_committee_is_not_known_is_said_to_be_so() {
        let (light, first) = Light::start(Net::of(1).unwrap(), &root_of(MAIN.0), MAIN.1).unwrap();
        let sync = Sync { bits: [0xff; 64], signature: [0; 96] };
        let p = period(first.slot) + 1;
        assert_eq!(light.signed(&[1; 32], p * crate::PERIOD - 2, &sync), Err(Wrong::Signature));
        assert_eq!(light.signed(&[1; 32], p * crate::PERIOD - 1, &sync), Err(Wrong::NoCommittee(p)), "the last slot's votes are the next committee's");
        assert_eq!(light.signed(&[1; 32], first.slot, &Sync { bits: [1; 64], ..sync }), Err(Wrong::TooFew(64)));
    }
}
