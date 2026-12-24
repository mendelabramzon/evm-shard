//! Beacon blocks, read from the bytes the network carries and hashed whole: what a vote names is a block's root, and a
//! block's root commits to all of it -- so a block whose root is voted for says nothing but what the voters saw.
//!
//! Two layouts: Electra's, in use since then (Fulu's is the same), and Gloas's (Glamsterdam), whose containers grow and
//! whose block carries no execution block but a builder's bid for one.

use crate::ssz::{fields, Kind, Root};
use Kind::*;

const HASH: Kind = Bytes(32);
const NUMBER: Kind = Bytes(8);
const ADDRESS: Kind = Bytes(20);
const KEY: Kind = Bytes(48);
const SIGNATURE: Kind = Bytes(96);
const CHECKPOINT: Kind = Container(&[NUMBER, HASH]);
const VOTE: Kind = Container(&[NUMBER, NUMBER, HASH, CHECKPOINT, CHECKPOINT]);
const HEADER: Kind = Container(&[NUMBER, NUMBER, HASH, HASH, HASH]);
const SIGNED_HEADER: Kind = Container(&[HEADER, SIGNATURE]);
const PROPOSER_SLASHING: Kind = Container(&[SIGNED_HEADER, SIGNED_HEADER]);
const ETH1: Kind = Container(&[HASH, NUMBER, HASH]);
const DEPOSIT: Kind = Container(&[Vector { of: &HASH, n: 33 }, Container(&[KEY, HASH, NUMBER, SIGNATURE])]);
const EXIT: Kind = Container(&[Container(&[NUMBER, NUMBER]), SIGNATURE]);
const KEY_CHANGE: Kind = Container(&[Container(&[NUMBER, KEY, ADDRESS]), SIGNATURE]);
const SYNC: Kind = Container(&[Bytes(64), SIGNATURE]);
const DEPOSIT_REQUEST: Kind = Container(&[KEY, HASH, NUMBER, SIGNATURE, NUMBER]);
const WITHDRAWAL_REQUEST: Kind = Container(&[ADDRESS, KEY, NUMBER]);
const CONSOLIDATION_REQUEST: Kind = Container(&[ADDRESS, KEY, KEY]);

/// Validators that may vote in one slot, by the committees' greatest sizes.
const VOTERS: Option<u64> = Some(2048 * 64);

/// Transactions in a block, at the most: bytes that say more are not read. Its gas allows far fewer (each takes 21,000 at the least: it
/// would have to be 344 million), its layout a million. Each is 25 levels of a tree, however short it is: some megabytes of
/// one-byte transactions would keep whoever hashes them at work for half a minute, and anybody can send such bytes. All else
/// that a block holds takes work in proportion to its size.
const TRANSACTIONS: usize = 1 << 14;

mod electra {
    use super::*;
    const INDEXED: Kind = Container(&[Basics { size: 8, most: VOTERS }, VOTE, SIGNATURE]);
    const ATTESTER_SLASHING: Kind = Container(&[INDEXED, INDEXED]);
    const ATTESTATION: Kind = Container(&[Bits { most: VOTERS }, VOTE, SIGNATURE, NUMBER]);
    const WITHDRAWAL: Kind = Container(&[NUMBER, NUMBER, ADDRESS, NUMBER]);
    const TRANSACTION: Kind = Basics { size: 1, most: Some(1 << 30) };
    pub const PAYLOAD: &[Kind] = &[
        HASH,                                  // the parent's hash
        ADDRESS,                               // the fee's recipient
        HASH,                                  // the state's root
        HASH,                                  // the receipts' root
        Bytes(256),                            // the logs' bloom
        HASH,                                  // randao
        NUMBER,                                // the block's number
        NUMBER,                                // gas limit
        NUMBER,                                // gas used
        NUMBER,                                // time
        Basics { size: 1, most: Some(32) },    // extra data
        HASH,                                  // base fee
        HASH,                                  // the block's hash
        List { of: &TRANSACTION, most: Some(1 << 20) },
        List { of: &WITHDRAWAL, most: Some(16) },
        NUMBER,                                // blob gas used
        NUMBER,                                // excess blob gas
    ];
    const REQUESTS: Kind = Container(&[
        List { of: &DEPOSIT_REQUEST, most: Some(8192) },
        List { of: &WITHDRAWAL_REQUEST, most: Some(16) },
        List { of: &CONSOLIDATION_REQUEST, most: Some(2) },
    ]);
    pub const BODY: &[Kind] = &[
        SIGNATURE, // randao
        ETH1,
        HASH, // graffiti
        List { of: &PROPOSER_SLASHING, most: Some(16) },
        List { of: &ATTESTER_SLASHING, most: Some(1) },
        List { of: &ATTESTATION, most: Some(8) },
        List { of: &DEPOSIT, most: Some(16) },
        List { of: &EXIT, most: Some(16) },
        SYNC,
        Container(PAYLOAD),
        List { of: &KEY_CHANGE, most: Some(16) },
        List { of: &KEY, most: Some(4096) }, // the blobs' commitments
        REQUESTS,
    ];
}

mod gloas {
    use super::*;
    const INDEXED: Kind = Growing(&[Basics { size: 8, most: None }, VOTE, SIGNATURE]);
    const ATTESTER_SLASHING: Kind = Container(&[INDEXED, INDEXED]);
    const ATTESTATION: Kind = Growing(&[Bits { most: None }, VOTE, SIGNATURE, NUMBER]);
    const PAYLOAD_ATTESTATION: Kind = Growing(&[Bytes(64), Container(&[HASH, NUMBER, Bytes(1), Bytes(1)]), SIGNATURE]);
    pub const BID: &[Kind] = &[
        HASH,    // the hash of the execution block before it
        HASH,    // the root of the beacon block before it
        HASH,    // the hash of the execution block that is bid
        HASH,    // randao
        ADDRESS, // the fee's recipient
        NUMBER,  // gas limit
        NUMBER,  // the builder
        NUMBER,  // slot
        NUMBER,  // value
        NUMBER,  // execution payment
        List { of: &KEY, most: None }, // the blobs' commitments
        HASH,    // the root of its requests
    ];
    const REQUESTS: Kind = Growing(&[
        List { of: &DEPOSIT_REQUEST, most: None },
        List { of: &WITHDRAWAL_REQUEST, most: None },
        List { of: &CONSOLIDATION_REQUEST, most: None },
        List { of: &Container(&[KEY, HASH, NUMBER, SIGNATURE]), most: None }, // builders' deposits
        List { of: &Container(&[ADDRESS, KEY]), most: None },                 // builders' exits
    ]);
    pub const SIGNED_BID: &[Kind] = &[Growing(BID), SIGNATURE];
    pub const BODY: &[Kind] = &[
        SIGNATURE, // randao
        ETH1,
        HASH, // graffiti
        List { of: &PROPOSER_SLASHING, most: None },
        List { of: &ATTESTER_SLASHING, most: None },
        List { of: &ATTESTATION, most: None },
        List { of: &DEPOSIT, most: None },
        List { of: &EXIT, most: None },
        SYNC,
        List { of: &KEY_CHANGE, most: None },
        Container(SIGNED_BID),
        List { of: &PAYLOAD_ATTESTATION, most: None },
        REQUESTS, // of the execution block before it
    ];
}

/// A beacon block's header: what a vote's root is the hash of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub slot: u64,
    pub proposer: u64,
    pub parent: Root,
    pub state_root: Root,
    pub body_root: Root,
}

impl Header {
    /// 112 bytes, as everything on the consensus layer writes it.
    pub fn read(b: &[u8]) -> Option<Header> {
        let f = fields(&[NUMBER, NUMBER, HASH, HASH, HASH], b)?;
        Some(Header { slot: number(f[0]), proposer: number(f[1]), parent: f[2].try_into().ok()?, state_root: f[3].try_into().ok()?, body_root: f[4].try_into().ok()? })
    }

    pub fn root(&self) -> Root {
        let b = [&self.slot.to_le_bytes()[..], &self.proposer.to_le_bytes(), &self.parent, &self.state_root, &self.body_root].concat();
        HEADER.root(&b).unwrap()
    }
}

pub(crate) fn number(b: &[u8]) -> u64 {
    u64::from_le_bytes(b.try_into().unwrap())
}

/// The votes of a sync committee: which of the 512 are in it (bit i % 8 of byte i / 8), and their signatures as one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sync {
    pub bits: [u8; 64],
    pub signature: [u8; 96],
}

impl Sync {
    /// How many of the 512 it says signed.
    pub fn count(&self) -> u32 {
        self.bits.iter().map(|b| b.count_ones()).sum()
    }

    pub fn read(b: &[u8]) -> Option<Sync> {
        Some(Sync { bits: b.get(..64)?.try_into().ok()?, signature: b.get(64..).filter(|s| s.len() == 96)?.try_into().ok()? })
    }
}

/// What a beacon block says of execution blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exec {
    /// The execution block in it (before Gloas).
    Carries { number: u64, hash: Root, state_root: Root },
    /// The hash of the one that its builder bids, and of the one before it: whoever votes for the block has found that
    /// one good; the one that is bid may still be withheld.
    Bids { hash: Root, on: Root },
}

/// A beacon block, hashed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub header: Header,
    pub root: Root,
    /// The proposer's.
    pub signature: [u8; 96],
    /// The sync committee's votes in it: for the block before it.
    pub sync: Sync,
    pub exec: Exec,
}

/// A signed beacon block's bytes, read and hashed. `gloas`: by that fork's layout ([`crate::Net::gloas_at`] says of a slot
/// whether it is its). `None`: they are no such block.
pub fn read(ssz: &[u8], gloas: bool) -> Option<Block> {
    let at = |b: &[u8], i: usize| Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize);
    // the message's offset and the signature; slot, proposer, parent, state root and the body's offset
    let m = ssz.get(at(ssz, 0).filter(|o| *o == 100)?..)?;
    let body = m.get(at(m, 80).filter(|o| *o == 84)?..)?;
    let layout = if gloas { gloas::BODY } else { electra::BODY };
    let f = fields(layout, body)?;
    let exec = if gloas {
        let bid = fields(gloas::BID, fields(gloas::SIGNED_BID, f[10])?[0])?;
        Exec::Bids { hash: bid[2].try_into().ok()?, on: bid[0].try_into().ok()? }
    } else {
        let p = fields(electra::PAYLOAD, f[9])?;
        // (a list of things of any length begins with where each of them is, four bytes for one)
        if !p[13].is_empty() && at(p[13], 0)? / 4 > TRANSACTIONS {
            return None;
        }
        Exec::Carries { number: number(p[6]), hash: p[12].try_into().ok()?, state_root: p[2].try_into().ok()? }
    };
    let body_root = if gloas { Growing(gloas::BODY).root(body) } else { Container(electra::BODY).root(body) }?;
    let header = Header { slot: number(&m[..8]), proposer: number(&m[8..16]), parent: m[16..48].try_into().ok()?, state_root: m[48..80].try_into().ok()?, body_root };
    Some(Block { header, root: header.root(), signature: ssz[4..100].try_into().ok()?, sync: Sync::read(f[8])?, exec })
}

/// The root of an execution block's header as a light client is given it (before Gloas), and of it: its number, its hash,
/// the root of its state. (The same fields as a block's own payload, the transactions and withdrawals by their roots.)
pub fn exec_header(b: &[u8]) -> Option<(Root, Exec)> {
    const LAYOUT: &[Kind] = &[HASH, ADDRESS, HASH, HASH, Bytes(256), HASH, NUMBER, NUMBER, NUMBER, NUMBER, Basics { size: 1, most: Some(32) }, HASH, HASH, HASH, HASH, NUMBER, NUMBER];
    let f = fields(LAYOUT, b)?;
    let says = Exec::Carries { number: number(f[6]), hash: f[12].try_into().ok()?, state_root: f[2].try_into().ok()? };
    Some((Container(LAYOUT).root(b)?, says))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Root {
        let s = s.trim_start_matches("0x");
        std::array::from_fn(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
    }

    /// Two blocks of the live networks, as a node gave them, and the roots their networks know them by.
    #[test]
    fn the_networks_own_blocks_hash_to_the_roots_they_are_known_by() {
        let main = include_bytes!("../tests/data/mainnet-15929917.ssz");
        let b = read(main, false).unwrap();
        assert_eq!((b.header.slot, b.root), (15_929_917, hex("0x1dbd94d8bbeea6a6503ae74463ee692734c64617fc86629e5bebca7ff6d37837")));
        assert!(matches!(b.exec, Exec::Carries { number: 24_000_000.., .. }), "{:?}", b.exec);
        let hoodi = include_bytes!("../tests/data/hoodi-4647462.ssz");
        let g = read(hoodi, true).unwrap();
        assert_eq!((g.header.slot, g.root), (4_647_462, hex("0xc6c46555d69823923ea99fe84455e873b2f49615302a73c7ff722e74735a3ed8")));
        assert!(matches!(g.exec, Exec::Bids { .. }));
        // read as the other fork's they are nothing, or at the least not that block
        assert!(read(main, true).is_none_or(|x| x.root != b.root) && read(hoodi, false).is_none_or(|x| x.root != g.root));
        // every byte of them counts: changed, it is another block or none
        for (whole, gloas, root) in [(&main[..], false, b.root), (&hoodi[..], true, g.root)] {
            for i in (0..whole.len()).filter(|i| !(4..100).contains(i)).step_by(97) {
                let mut x = whole.to_vec();
                x[i] ^= 0x10;
                assert!(read(&x, gloas).is_none_or(|y| y.root != root), "byte {i}");
            }
            for n in [0, 3, 99, 150, 183, 600, whole.len() - 1] {
                assert!(read(&whole[..n], gloas).is_none_or(|y| y.root != root));
            }
        }
    }

    /// Mainnet's block above with other transactions, and what comes after them moved on.
    fn with(txs: &[Vec<u8>]) -> Vec<u8> {
        let main = include_bytes!("../tests/data/mainnet-15929917.ssz");
        let (m, w) = (&main[100..], |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize);
        let body = &m[84..];
        let (from, to) = (w(body, 380), w(body, 384));
        let p = &body[from..to];
        let (mut list, mut at) = (Vec::new(), 4 * txs.len() as u32);
        for x in txs {
            list.extend(at.to_le_bytes());
            at += x.len() as u32;
        }
        txs.iter().for_each(|x| list.extend(x));
        let (a, b) = (w(p, 504), w(p, 508));
        let mut payload = [&p[..a], &list, &p[b..]].concat();
        payload[508..512].copy_from_slice(&((a + list.len()) as u32).to_le_bytes());
        let mut body = [&body[..from], &payload, &body[to..]].concat();
        for at in [384, 388, 392] {
            let moved = w(&body, at) + payload.len() - p.len();
            body[at..at + 4].copy_from_slice(&(moved as u32).to_le_bytes());
        }
        [&main[..184], &body].concat()
    }

    /// Bytes made to be hashed for half a minute are not.
    #[test]
    fn a_block_of_more_transactions_than_any_gas_pays_for_is_not_read() {
        let of = |n: usize| read(&with(&vec![vec![7]; n]), false);
        assert!(of(0).is_some() && of(1).is_some_and(|b| Some(b.root) != of(0).map(|b| b.root)));
        assert!(of(TRANSACTIONS).is_some());
        let t = std::time::Instant::now();
        assert!(of(TRANSACTIONS + 1).is_none() && of(1 << 20).is_none() && t.elapsed().as_secs() < 5);
    }

    /// How long it takes to know whose a block of today's size is (250 transactions, 135 KB), and one made to take as long as it
    /// can: run by hand, in a release build.
    #[test]
    #[ignore = "it measures, and says nothing of right or wrong"]
    fn how_long_a_block_takes() {
        let ssz = with(&(0..250usize).map(|i| (0..110 + (i * i) % 860).map(|k| (i ^ k) as u8).collect()).collect::<Vec<_>>());
        let root = read(&ssz, false).unwrap().root;
        let k = blst::min_pk::SecretKey::key_gen(&[7; 32], &[]).unwrap();
        let signature = k.sign(&root, b"BLS_SIG_BLS12381G2_XMD:SHA-256_SSWU_RO_POP_", &[]).to_bytes();
        let time = |what: &str, f: &dyn Fn()| {
            let mut all: Vec<f64> = (0..300).map(|_| { let t = std::time::Instant::now(); f(); t.elapsed().as_secs_f64() * 1e3 }).collect();
            all.sort_by(f64::total_cmp);
            println!("{what}: {:.2} ms at best, {:.2} in the median", all[0], all[150]);
        };
        println!("a block of {} bytes", ssz.len());
        time("hashed", &|| assert!(read(&ssz, false).is_some()));
        let t = std::time::Instant::now();
        assert!(read(&with(&vec![vec![7]; TRANSACTIONS]), false).is_some());
        println!("one of {TRANSACTIONS} transactions of a byte: {:.0} ms", t.elapsed().as_secs_f64() * 1e3);
        time("its signature checked", &|| assert!(crate::signed(&[&k.sk_to_pk()], &root, &signature)));
        let level = vec![[7; 32]; 20_000];
        time("ten thousand hashes side by side", &|| drop(std::hint::black_box(crate::wide::pairs(&level))));
        time("one after the other", &|| drop(std::hint::black_box(level.chunks(2).map(|p| crate::ssz::pair(&p[0], &p[1])).collect::<Vec<_>>())));
    }
}
