//! Heimdall's chain, by the signatures of its validators: from a header that is trusted to any later one.
//!
//! What is read here is what every node of it answers on its RPC (`commit`, `validators`, `abci_query`), and any of them will do:
//! a header hashes to what was signed, the set of validators to what the header names, a value to the root of all that is kept.

use crate::pb::{bytes, fixed, message, num, varint};
use crate::store::proved;
use crate::{account, secp, sha, Root};
use secp256k1::ecdsa::Signature;
use secp256k1::PublicKey;
use shard_base::json::Val;
use shard_base::keccak::keccak256;
use std::fmt;

/// Why something is not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrong {
    /// It does not read as such an answer, or is not hashed to what it says it is.
    Layout,
    /// It is not the header that is trusted.
    NotTrusted,
    /// It is not later than the one that is held.
    Order,
    /// Its set of validators is another than the one held: it is to be given too.
    NoSet,
    /// So much of the stake signed it, of so much, and that is not two thirds.
    TooFew(u64, u64),
    /// It is not under the root of what Heimdall keeps.
    Proof,
}

impl fmt::Display for Wrong {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Wrong::Layout => write!(f, "not such an answer"),
            Wrong::NotTrusted => write!(f, "not the header that is trusted"),
            Wrong::Order => write!(f, "not later than the one that is held"),
            Wrong::NoSet => write!(f, "its validators are not known"),
            Wrong::TooFew(n, of) => write!(f, "signed by {n} of a stake of {of}"),
            Wrong::Proof => write!(f, "not among what Heimdall keeps"),
        }
    }
}

/// A header of Heimdall's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub height: u64,
    pub hash: Root,
    /// Seconds since 1970.
    pub time: u64,
    /// The root of all that Heimdall keeps, as the block before this one left it.
    pub app: Root,
    /// The hash of its set of validators.
    set: Root,
}

/// The root of a tree of leaves as CometBFT hashes one (RFC 6962): the left half is the greatest power of two that is less than all.
fn root(leaves: &[Vec<u8>]) -> Root {
    match leaves {
        [] => sha(&[]),
        [one] => sha(&[&[0], one]),
        many => {
            let (l, r) = many.split_at(many.len().next_power_of_two() / 2);
            sha(&[&[1], &root(l), &root(r)])
        }
    }
}

/// A whole number, which the RPC writes as a number or, where it might be large, as a string.
fn whole(v: Option<Val>) -> Option<u64> {
    let v = v?;
    match v.str() {
        Some(digits) => Val(digits).u64(),
        None => v.u64(),
    }
}

fn hex(v: Option<Val>) -> Option<Vec<u8>> {
    let mut b = Vec::new();
    shard_base::put::unhex(v?.str()?, &mut b).then_some(b)
}

fn b64(v: Option<Val>) -> Option<Vec<u8>> {
    let mut b = Vec::new();
    shard_base::b64::decode(v?.str()?, &mut b).then_some(b)
}

/// `2026-12-24T09:34:29.306718489Z`: seconds since 1970, and nanoseconds.
fn time(v: Option<Val>) -> Option<(u64, u64)> {
    let s = v?.str()?;
    let digits = |d: &[u8]| (!d.is_empty() && d.iter().all(u8::is_ascii_digit)).then(|| d.iter().fold(0u64, |v, c| v * 10 + (c - b'0') as u64));
    let n = |from: usize, to: usize| digits(s.get(from..to)?);
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let ns = match s.get(19..)? {
        b"Z" => 0,
        f => {
            let f = f.strip_prefix(b".")?.strip_suffix(b"Z").filter(|f| f.len() <= 9)?;
            digits(f)? * 10u64.pow(9 - f.len() as u32)
        }
    };
    if y < 1970 || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // the days before it, in years that begin with March: a leap day is then a year's last
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + d - 1 - 719_468;
    Some((days * 86_400 + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)?, ns))
}

fn put_time(t: (u64, u64)) -> Vec<u8> {
    let mut m = Vec::new();
    num(1, t.0, &mut m);
    num(2, t.1, &mut m);
    m
}

/// A block's id: its header's hash, and the hash of the parts it is sent in.
fn put_id(id: Val) -> Option<Vec<u8>> {
    let (mut parts, mut m) = (Vec::new(), Vec::new());
    let p = id.get("parts")?;
    num(1, whole(p.get("total"))?, &mut parts);
    bytes(2, &hex(p.get("hash"))?, &mut parts);
    bytes(1, &hex(id.get("hash"))?, &mut m);
    message(2, &parts, &mut m);
    Some(m)
}

impl Header {
    fn read(v: Val, chain: &str) -> Option<Header> {
        if v.get("chain_id")?.str()? != chain.as_bytes() {
            return None;
        }
        let (height, at) = (whole(v.get("height"))?, time(v.get("time"))?);
        let field = |write: &dyn Fn(&mut Vec<u8>)| {
            let mut m = Vec::new();
            write(&mut m);
            m
        };
        let version = v.get("version")?;
        let (block, app) = (whole(version.get("block"))?, whole(version.get("app")).unwrap_or(0));
        let mut leaves = vec![
            field(&|m| {
                num(1, block, m);
                num(2, app, m);
            }),
            field(&|m| bytes(1, chain.as_bytes(), m)),
            field(&|m| num(1, height, m)),
            put_time(at),
            put_id(v.get("last_block_id")?)?,
        ];
        for name in ["last_commit_hash", "data_hash", "validators_hash", "next_validators_hash", "consensus_hash", "app_hash", "last_results_hash", "evidence_hash", "proposer_address"] {
            let b = hex(v.get(name))?;
            leaves.push(field(&|m| bytes(1, &b, m)));
        }
        let word = |name: &str| hex(v.get(name))?.try_into().ok();
        Some(Header { height, hash: root(&leaves), time: at.0, app: word("app_hash")?, set: word("validators_hash")? })
    }
}

/// The validators: each one's account, key and stake, in their order.
#[derive(Clone)]
struct Set {
    members: Vec<([u8; 20], PublicKey, u64)>,
    hash: Root,
    stake: u64,
}

impl Set {
    /// `validators`' answers: a node gives a hundred at a time.
    fn read(pages: &[Val]) -> Option<Set> {
        let (mut members, mut leaves, mut stake) = (Vec::new(), Vec::new(), 0u64);
        let pages = pages.iter().map(|p| p.get("validators")).collect::<Option<Vec<_>>>()?;
        for m in pages.iter().flat_map(|p| p.items()) {
            let (raw, power) = (b64(m.get("pub_key")?.get("value"))?, whole(m.get("voting_power"))?);
            let key = PublicKey::from_slice(&raw).ok()?;
            let (mut of, mut leaf) = (Vec::new(), Vec::new());
            bytes(3, &raw, &mut of);
            message(1, &of, &mut leaf);
            num(2, power, &mut leaf);
            leaves.push(leaf);
            stake = stake.checked_add(power).filter(|s| *s < 1 << 60)?;
            members.push((account(&key), key, power));
        }
        Some(Set { members, hash: root(&leaves), stake })
    }
}

/// A header with the votes for it: who voted, for which message, by which signature.
struct Signed {
    header: Header,
    votes: Vec<([u8; 20], Root, Signature)>,
}

impl Signed {
    /// `commit`'s answer.
    fn read(v: Val, chain: &str) -> Option<Signed> {
        let v = v.get("signed_header")?;
        let (header, commit) = (Header::read(v.get("header")?, chain)?, v.get("commit")?);
        let id = commit.get("block_id")?;
        if hex(id.get("hash"))? != header.hash || whole(commit.get("height"))? != header.height {
            return None;
        }
        // what they sign: that they are for this block (2), at its height, in its round, each with the time of its own vote
        let mut before = Vec::new();
        num(1, 2, &mut before);
        fixed(2, header.height, &mut before);
        fixed(3, whole(commit.get("round"))?, &mut before);
        message(4, &put_id(id)?, &mut before);
        let mut votes = Vec::new();
        for s in commit.get("signatures")?.items() {
            if s.get("block_id_flag")?.u64()? != 2 {
                continue; // absent, or for no block
            }
            let mut m = before.clone();
            message(5, &put_time(time(s.get("timestamp"))?), &mut m);
            bytes(6, chain.as_bytes(), &mut m);
            let mut whole = Vec::with_capacity(m.len() + 2);
            varint(m.len() as u64, &mut whole);
            whole.extend(m);
            let signature = b64(s.get("signature"))?;
            votes.push((hex(s.get("validator_address"))?.try_into().ok()?, keccak256(&whole), Signature::from_compact(signature.get(..64)?).ok()?));
        }
        Some(Signed { header, votes })
    }

    /// Nothing, if two thirds of a set's stake and more voted for it.
    fn enough(&self, set: &Set) -> Result<(), Wrong> {
        let (mut stake, mut counted) = (0, vec![false; set.members.len()]);
        for (who, m, signature) in &self.votes {
            let Some(i) = set.members.iter().position(|(a, ..)| a == who).filter(|i| !counted[*i]) else { continue };
            if secp().verify_ecdsa(&secp256k1::Message::from_digest(*m), signature, &set.members[i].1).is_ok() {
                counted[i] = true;
                stake += set.members[i].2;
            }
        }
        if 3 * stake > 2 * set.stake { Ok(()) } else { Err(Wrong::TooFew(stake, set.stake)) }
    }
}

/// The last header of Heimdall's that is known to be of its chain, and the validators who sign the ones after it.
#[derive(Clone)]
pub struct Light {
    chain: &'static str,
    pub head: Header,
    set: Set,
}

impl Light {
    /// From the header that is trusted: `commit` and `validators` as a node of Heimdall's answers them for its height (the
    /// `result` of each; the validators in as many answers as there were). Whether it is not too old is for the caller to say:
    /// there is no clock here.
    pub fn start(chain: &'static str, hash: &Root, commit: Val, validators: &[Val]) -> Result<Light, Wrong> {
        let s = Signed::read(commit, chain).ok_or(Wrong::Layout)?;
        if s.header.hash != *hash {
            return Err(Wrong::NotTrusted);
        }
        let set = Set::read(validators).ok_or(Wrong::Layout)?;
        if set.hash != s.header.set {
            return Err(Wrong::NoSet);
        }
        Ok(Light { chain, head: s.header, set })
    }

    /// A later header, whatever lies between: two thirds of the stake that is held signed it, and, if its validators are
    /// others than those held (then they are to be given: `Wrong::NoSet` says so), two thirds of theirs too. (Too few of the
    /// ones held: with one in between it may do.)
    pub fn next(&mut self, commit: Val, validators: &[Val]) -> Result<(), Wrong> {
        let s = Signed::read(commit, self.chain).ok_or(Wrong::Layout)?;
        if s.header.height <= self.head.height || s.header.time < self.head.time {
            return if s.header.hash == self.head.hash { Ok(()) } else { Err(Wrong::Order) };
        }
        s.enough(&self.set)?;
        if s.header.set != self.set.hash {
            let set = Set::read(validators).ok_or(Wrong::Layout)?;
            if set.hash != s.header.set {
                return Err(Wrong::NoSet);
            }
            s.enough(&set)?;
            self.set = set;
        }
        self.head = s.header;
        Ok(())
    }

    /// What Heimdall keeps under a key of one of its stores, by an `abci_query`'s answer with its proof. The header proves how
    /// things stood after the block before it: the query must have been for the height `head.height - 1`.
    pub fn holds(&self, store: &str, key: &[u8], answer: Val) -> Result<Vec<u8>, Wrong> {
        let read = || {
            let mut climbs = answer.get("response")?.get("proofOps")?.get("ops")?.items().map(|o| b64(o.get("data")));
            Some((climbs.next()??, climbs.next()??))
        };
        let (own, all) = read().ok_or(Wrong::Layout)?;
        match proved(store, key, [&own, &all]) {
            Some((value, top)) if top == self.head.app => Ok(value.to_vec()),
            _ => Err(Wrong::Proof),
        }
    }

    /// How many validators there are, and their stake.
    pub fn validators(&self) -> (usize, u64) {
        (self.set.members.len(), self.set.stake)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;

    // What a public node of Heimdall's answered on 2026-12-24 for the height 60919986 (and, for what is kept, for the height
    // before it); of the values only the proof, which has them in it.
    const COMMIT: &str = include_str!("../tests/data/commit.json");
    const VALIDATORS: &str = include_str!("../tests/data/validators.json");
    const LAST: &str = include_str!("../tests/data/last-span.json");
    const SPANS: [&str; 2] = [include_str!("../tests/data/span-15811.json"), include_str!("../tests/data/span-15810.json")];
    const MILESTONE: &str = include_str!("../tests/data/milestone-18054082.json");

    fn val(s: &str) -> Val<'_> {
        Val::parse(s.as_bytes()).unwrap().0
    }

    fn light() -> Light {
        let hash = Signed::read(val(COMMIT), CHAIN).unwrap().header.hash;
        Light::start(CHAIN, &hash, val(COMMIT), &[val(VALIDATORS)]).unwrap()
    }

    #[test]
    fn a_date_is_its_seconds() {
        for (s, t) in [
            ("1970-01-01T00:00:00Z", Some((0, 0))),
            ("2000-02-29T23:59:59.5Z", Some((951_868_799, 500_000_000))),
            ("2026-12-24T09:34:29.306718489Z", Some((1_798_104_869, 306_718_489))),
            ("2100-03-01T00:00:00.000000001Z", Some((4_107_542_400, 1))),
            ("0001-01-01T00:00:00Z", None),
            ("2026-13-24T09:34:29Z", None),
            ("2026-12-24T09:34:29.Z", None),
            ("2026-12-24T09:34:29.1234567890Z", None),
            ("2026-12-24T09:34:29+01:00", None),
        ] {
            assert_eq!(time(Some(val(&format!("\"{s}\"")))), t, "{s}");
        }
    }

    #[test]
    fn a_header_is_what_two_thirds_of_the_stake_signed() {
        let s = Signed::read(val(COMMIT), CHAIN).unwrap();
        let light = light();
        assert_eq!((light.head.height, light.validators().0, s.votes.len() > 60), (60_919_986, 99, true));
        s.enough(&light.set).unwrap();
        // two thirds of the stake are ten validators' (2026-12-24): all the others together are not enough, and the same votes
        // again are the same votes
        let few = Signed { header: s.header, votes: s.votes[10..].to_vec() };
        assert!(matches!(few.enough(&light.set), Err(Wrong::TooFew(n, of)) if 0 < n && 3 * n <= 2 * of));
        assert_eq!(Signed { header: s.header, votes: few.votes.repeat(4) }.enough(&light.set), few.enough(&light.set));
        // everybody's signature under another's name, and every signature with one bit changed
        let n = s.votes.len();
        let swapped = (0..n).map(|i| (s.votes[i].0, s.votes[i].1, s.votes[(i + 1) % n].2)).collect();
        assert_eq!(Signed { header: s.header, votes: swapped }.enough(&light.set), Err(Wrong::TooFew(0, light.set.stake)));
        let other = s.votes.iter().map(|(a, m, g)| (*a, std::array::from_fn(|i| m[i] ^ (i == 9) as u8), *g)).collect();
        assert_eq!(Signed { header: s.header, votes: other }.enough(&light.set), Err(Wrong::TooFew(0, light.set.stake)));
    }

    #[test]
    fn from_a_trusted_header_only_its_own_chain_goes_on() {
        let hash = Signed::read(val(COMMIT), CHAIN).unwrap().header.hash;
        assert_eq!(Light::start(CHAIN, &[7; 32], val(COMMIT), &[val(VALIDATORS)]).err(), Some(Wrong::NotTrusted));
        assert_eq!(Light::start("heimdallv2-80002", &hash, val(COMMIT), &[val(VALIDATORS)]).err(), Some(Wrong::Layout));
        // given in two answers they are the same; in one of the two they are not all
        let all: Vec<&str> = VALIDATORS.split("{\"address\"").collect();
        let page = |r: std::ops::Range<usize>| format!("{{\"validators\":[{}]}}", all[r].iter().map(|v| format!("{{\"address\"{}", v.trim_end().trim_end_matches("],\"count\":\"99\",\"total\":\"99\"}").trim_end_matches(','))).collect::<Vec<_>>().join(","));
        let (one, two) = (page(1..41), page(41..100));
        assert_eq!(Light::start(CHAIN, &hash, val(COMMIT), &[val(&one), val(&two)]).map(|l| l.validators().0), Ok(99));
        assert_eq!(Light::start(CHAIN, &hash, val(COMMIT), &[val(&one)]).err(), Some(Wrong::NoSet));
        // a validator's stake changed: another set
        let more = VALIDATORS.replacen("\"voting_power\":\"", "\"voting_power\":\"1", 1);
        assert_ne!(more, VALIDATORS);
        assert_eq!(Light::start(CHAIN, &hash, val(COMMIT), &[val(&more)]).err(), Some(Wrong::NoSet));
        // any field of the header changed: it is not hashed to what was signed
        for (from, to) in [("\"height\":\"60919986\"", "\"height\":\"60919987\""), ("\"app_hash\":\"", "\"app_hash\":\"00"), ("\"total\":1", "\"total\":2"), ("\"block\":\"11\"", "\"block\":\"12\"")] {
            let other = COMMIT.replacen(from, to, 1);
            assert_ne!(other, COMMIT, "{from}");
            assert_eq!(Light::start(CHAIN, &hash, val(&other), &[val(VALIDATORS)]).err(), Some(Wrong::Layout), "{from}");
        }
        // the same header again is nothing new; what is held of an earlier time takes it by its signatures
        let mut l = light();
        assert_eq!(l.next(val(COMMIT), &[]), Ok(()));
        l.head = Header { height: l.head.height - 100, time: l.head.time - 150, hash: [1; 32], app: [2; 32], ..l.head };
        let before = l.clone();
        assert_eq!((l.next(val(COMMIT), &[]), l.head.hash), (Ok(()), hash));
        // (with other validators than the one that is held knows: theirs are asked for, and only the ones the header names do)
        l = before.clone();
        l.set.hash = [3; 32];
        assert_eq!((l.next(val(COMMIT), &[]), l.next(val(COMMIT), &[val(&more)])), (Err(Wrong::NoSet), Err(Wrong::NoSet)));
        assert_eq!((l.next(val(COMMIT), &[val(VALIDATORS)]), l.set.hash), (Ok(()), light().set.hash));
        // signed by strangers to the set that is held: not taken, whatever set is handed over
        l = before;
        l.set.members.iter_mut().for_each(|m| m.0[0] ^= 1);
        assert!(matches!(l.next(val(COMMIT), &[val(VALIDATORS)]), Err(Wrong::TooFew(0, _))));
        assert_eq!(l.head.hash, [1; 32]);
    }

    #[test]
    fn whose_turn_it_is_and_what_is_final_are_proved_and_nothing_else_is() {
        let l = light();
        assert_eq!(l.holds("bor", &last_span_key(), val(LAST)).ok().and_then(|v| number(&v)), Some(15_811));
        let mut spans = Spans::default();
        for (id, answer) in [15_811, 15_810].into_iter().zip(SPANS) {
            assert_eq!(spans.missing(15_811, 99_599_573), Some(id));
            spans.add(Span::read(&l.holds("bor", &span_key(id), val(answer)).unwrap()).unwrap());
        }
        assert_eq!(spans.missing(15_811, 99_599_573), None);
        // (it is the turn of the last, two hours from now: the ones before it are not needed for that)
        assert_eq!(spans.missing(15_811, 99_605_056), None);
        // the block that the last milestone ends with is the one we have, sealed by the one whose turn it was
        let m = Milestone::read(&l.holds("milestone", &milestone_key(18_054_082), val(MILESTONE)).unwrap()).unwrap();
        let h = shard_base::header::Header::read(crate::seal::tests::HEADERS[0]).unwrap();
        assert_eq!((m.last, m.hash), (h.number().unwrap(), h.hash()));
        assert!((0..10).contains(&(m.time as i64 - h.time().unwrap() as i64).abs()), "{} {}", m.time, h.time().unwrap());
        assert_eq!(spans.of(m.last).unwrap().producers, [sealer(&h).unwrap()]);
        // in the next span it is somebody else's: the same seal is refused there. (The two blocks on both sides of that change were
        // made more than two hours after the proof that foretells it)
        let sides = crate::seal::tests::TURN.map(|raw| shard_base::header::Header::read(raw).unwrap());
        assert_eq!((sides[0].number(), sides[1].parent()), (Some(99_605_055), sides[0].hash()));
        for (i, side) in sides.iter().enumerate() {
            let turn = |s: usize| spans.of(sides[s].number().unwrap()).unwrap().producers.contains(&sealer(side).unwrap());
            assert_eq!([turn(0), turn(1)], [i == 0, i == 1]);
        }
        // another key's proof, another store's, one of another time, and a proof with any byte changed
        assert_eq!(l.holds("bor", &span_key(15_811), val(SPANS[1])), Err(Wrong::Proof));
        assert_eq!(l.holds("stake", &last_span_key(), val(LAST)), Err(Wrong::Proof));
        let mut other = l.clone();
        other.head.app[0] ^= 1;
        assert_eq!(other.holds("bor", &last_span_key(), val(LAST)), Err(Wrong::Proof));
        let ops: Vec<Vec<u8>> = val(LAST).get("response").unwrap().get("proofOps").unwrap().get("ops").unwrap().items().map(|o| b64(o.get("data")).unwrap()).collect();
        for which in 0..2 {
            for at in 0..ops[which].len() {
                let mut o = ops.clone();
                o[which][at] ^= 1;
                let got = proved("bor", &last_span_key(), [&o[0], &o[1]]).filter(|(_, top)| *top == l.head.app).map(|(v, _)| v.to_vec());
                // (some bytes only say how it is hashed, which is not asked of the proof: then the value is the same)
                assert!(got.is_none_or(|v| number(&v) == Some(15_811)), "climb {which}, byte {at}");
            }
        }
    }

    #[test]
    fn a_leaf_is_not_passed_off_as_a_branch() {
        // two climbs made by hand: a store `s` with one value in it, alone among all stores
        let climb = |key: &[u8], value: &[u8], prefix: &[u8], steps: &[(&[u8], &[u8])]| {
            let (mut leaf, mut proof, mut all) = (Vec::new(), Vec::new(), Vec::new());
            bytes(5, prefix, &mut leaf);
            bytes(1, key, &mut proof);
            bytes(2, value, &mut proof);
            message(3, &leaf, &mut proof);
            for (before, after) in steps {
                let mut step = Vec::new();
                num(1, 1, &mut step);
                bytes(2, before, &mut step);
                bytes(3, after, &mut step);
                message(4, &step, &mut proof);
            }
            message(1, &proof, &mut all);
            all
        };
        let own = climb(b"key", b"value", &[0, 2, 2], &[]);
        let root = sha(&[&[0, 2, 2, 3], b"key", &[32], &sha(&[b"value"])]);
        let top = sha(&[&[0, 1], b"s", &[32], &sha(&[&root])]);
        assert_eq!(proved("s", b"key", [&own, &climb(b"s", &root, &[0], &[])]), Some((&b"value"[..], top)));
        // steps that no tree has: a leaf's mark at the head of a branch, a child without its length, both sides at once
        let left = [32u8; 33];
        for (before, after) in [(&[0u8, 2, 2, 32][..], &left[..]), (&[2, 4, 2], &left), (&[2, 4, 2, 32], &left[..32]), (&[2, 4, 2, 32], &[]), (&[2, 4], &[]), (&[], &[])] {
            assert_eq!(proved("s", b"key", [&climb(b"key", b"value", &[0, 2, 2], &[(before, after)]), &climb(b"s", &root, &[0], &[])]), None, "{before:?} {after:?}");
        }
        for prefix in [&[][..], &[1], &[0], &[0, 2, 2, 3], &[2, 2, 2]] {
            assert_eq!(proved("s", b"key", [&climb(b"key", b"value", prefix, &[]), &climb(b"s", &root, &[0], &[])]), None, "{prefix:?}");
        }
        // a branch of both kinds is climbed
        let two = climb(b"key", b"value", &[0, 2, 2], &[(&[2, 4, 2, 32], &left), (&[&[4, 8, 2, 32][..], &left[1..], &[32]].concat(), &[])]);
        let mid = sha(&[&[2, 4, 2, 32], &root, &left]);
        let over = sha(&[&[4, 8, 2, 32], &left[1..], &[32], &mid]);
        assert_eq!(proved("s", b"key", [&two, &climb(b"s", &over, &[0], &[])]).map(|(v, _)| v), Some(&b"value"[..]));
    }
}
