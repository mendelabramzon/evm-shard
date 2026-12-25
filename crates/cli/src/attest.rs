//! Which of Ethereum's newest blocks its own validators signed, and how soon that is known here.
//!
//! The listener's ring has what the consensus network gossips: every beacon block, and eight seconds into its slot the
//! sync committee's votes for it. What those prove, from one root held on trust, is [`shard_beacon`]'s to say. This module
//! brings it the messages -- the ring's as they come and, a few times a day, what gossip does not carry: the committees,
//! the final blocks, whose turns the next slots are. Those are asked of public beacon nodes, any of them: nothing they
//! say is taken unproved.
//!
//! A block climbs, then: *heard*, *proposed* (signed by the validator whose turn it was: at once), *attested* (two thirds
//! of the committee: 8.1 s into the slot), *final* (a quarter of an hour). [`Rungs`] has the newest of each.
//!
//! The first of these steps needs nobody's answer: whose turns the slots are is known minutes ahead. So `run --attest` asks
//! it of every block before it follows one ([`Judge`]), and does not wait for the others.

use crate::args::Args;
use crate::far::Far;
use crate::hex::{hex, short, unhex};
use crate::part::Word;
use crate::run::STOP;
use shard_base::json::Val;
use shard_base::rec;
use shard_base::ring::{Poll, Reader};
use shard_beacon::block::{self, Block, Exec};
use shard_beacon::ssz::Root;
use shard_beacon::{period, Contribution, Light, Net, Proposers, Votes, EPOCH, ENOUGH};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(15);
/// The oldest root that is begun from: validators who left since then have nothing to lose by signing another history.
const OLDEST: u64 = 14 * 7200;
/// Beacon nodes that give a light client what it asks for, and one that cuts proofs out of a state; servers that say
/// which block is final, to begin from (four of them must say the same). Mainnet's, 2026-12-22.
const NODES: [&str; 2] = ["https://ethereum-beacon-api.publicnode.com", "https://lodestar-mainnet.chainsafe.io"];
const PROOFS: &str = "https://lodestar-mainnet.chainsafe.io";
const CHECKPOINTS: [&str; 5] =
    ["https://sync-mainnet.beaconcha.in", "https://mainnet.checkpoint.sigp.io", "https://mainnet-checkpoint-sync.attestant.io", "https://mainnet-checkpoint-sync.stakely.io", "https://checkpointz.pietjepuk.net"];
const AGREE: usize = 4;
/// How often they are asked, a quarter of a minute apart.
const TRIES: u32 = 12;

/// A beacon block that is known by somebody's signature, and since when.
#[derive(Clone, Debug)]
pub struct Rung {
    pub slot: u64,
    pub root: Root,
    pub exec: Exec,
    pub at: u64,
    /// How many of the committee's 512 are known to have voted for it (0: nobody asked).
    pub votes: u32,
}

/// The newest of Ethereum's blocks, by who says so.
#[derive(Clone, Debug, Default)]
pub struct Rungs {
    pub proposed: Option<Rung>,
    pub attested: Option<Rung>,
    /// The newest final block: its slot and its root.
    pub last: Option<(u64, Root)>,
    /// How soon after their slots began blocks were attested (ms), the last of them.
    pub after: VecDeque<f64>,
}

impl Rungs {
    /// A block that is signed by its proposer.
    fn made(&mut self, b: &Block, at: u64) {
        if self.proposed.as_ref().is_none_or(|p| p.slot < b.header.slot) {
            self.proposed = Some(Rung { slot: b.header.slot, root: b.root, exec: b.exec, at, votes: 0 });
        }
    }

    /// As the status has it.
    pub fn say(&self, net: &Net) -> String {
        let rung = |r: &Option<Rung>| {
            r.as_ref().map_or("null".into(), |r| {
                // (from Gloas on the voters vouch for the execution block before the one that is bid)
                let exec = match r.exec {
                    Exec::Carries { number, hash, .. } => format!("\"block\":{number},\"hash\":\"0x{}\"", hex(&hash)),
                    Exec::Bids { hash, on } => format!("\"hash\":\"0x{}\",\"bids\":\"0x{}\"", hex(&on), hex(&hash)),
                };
                format!("{{\"slot\":{},\"root\":\"0x{}\",{exec},\"votes\":{},\"after_ms\":{:.0}}}", r.slot, hex(&r.root), r.votes, r.at.saturating_sub(net.begins(r.slot)) as f64 / 1e6)
            })
        };
        let mut after: Vec<f64> = self.after.iter().copied().collect();
        after.sort_by(f64::total_cmp);
        let p = |x: f64| after.get((after.len() as f64 * x) as usize).copied().unwrap_or(0.0);
        let last = self.last.map_or("null".into(), |(slot, root)| format!("{{\"slot\":{slot},\"root\":\"0x{}\"}}", hex(&root)));
        format!("{{\"proposed\":{},\"attested\":{},\"final\":{last},\"attested_after_ms\":{{\"p50\":{:.0},\"p90\":{:.0}}}}}", rung(&self.proposed), rung(&self.attested), p(0.5), p(0.9))
    }
}

/// The rungs as JSON, whenever it is asked for.
pub type Say = Box<dyn Fn() -> String + Send + Sync>;

/// Whether a signed beacon block, as its bytes were gossiped, is by the validator whose turn its slot was, and of the time it was heard at
/// (ns): told at once, by what is proved so far. `None`: whose turn it was is not known, or that one's key.
pub type Judge = Box<dyn Fn(&[u8], u64) -> Option<bool> + Send + Sync>;

/// How long the last of something took.
#[derive(Clone, Debug, Default)]
pub struct Took(VecDeque<f64>);

impl Took {
    pub fn note(&mut self, d: Duration) {
        self.0.push_back(d.as_secs_f64() * 1e3);
        if self.0.len() > 300 {
            self.0.pop_front();
        }
    }

    /// Half of them took no longer than the first, nine in ten no longer than the second (ms).
    pub fn say(&self) -> String {
        let mut all: Vec<f64> = self.0.iter().copied().collect();
        all.sort_by(f64::total_cmp);
        let p = |x: f64| all.get((all.len() as f64 * x) as usize).copied().unwrap_or(0.0);
        format!("{{\"p50\":{:.2},\"p90\":{:.2}}}", p(0.5), p(0.9))
    }
}

/// Where to ask for what the gossip does not carry.
#[derive(Clone)]
pub struct Nodes {
    /// Beacon nodes, asked in turn until one answers with what is right.
    pub all: Vec<String>,
    /// One that cuts proofs out of a state (Lodestar's own route).
    pub proofs: Option<String>,
}

impl Nodes {
    pub fn of(a: &Args, net: &Net) -> Nodes {
        let given: Vec<String> = a.all("--beacon").iter().map(|s| s.to_string()).collect();
        let known = net.chain == 1;
        let proofs = a.get("--proofs").map(str::to_string).or_else(|| known.then(|| PROOFS.to_string()));
        let all = if known && given.is_empty() { NODES.iter().map(|s| s.to_string()).collect() } else { given };
        if all.is_empty() {
            crate::die("--beacon URL: a beacon node that serves light clients (only mainnet's are known here)");
        }
        if proofs.is_none() {
            println!("no node that cuts proofs out of a state (--proofs URL): whose turn a slot is will not be known, and no block is said to be signed by its proposer");
        }
        Nodes { all, proofs }
    }

    /// The bytes some node has at `path`, once `take` finds them right; else why not, of the last asked. `first`: with
    /// which of them to begin.
    fn ask<T>(&self, first: usize, path: &str, mut take: impl FnMut(&[u8]) -> Result<T, String>) -> Result<T, String> {
        let mut why = "no beacon node to ask".to_string();
        for n in self.all.iter().cycle().skip(first % self.all.len().max(1)).take(self.all.len()) {
            match crate::web::get(n, path, "application/octet-stream", WAIT, 1 << 20) {
                Ok((200, b)) => match take(&b) {
                    Ok(x) => return Ok(x),
                    Err(e) => why = format!("{}: {e}", crate::web::shown(n)),
                },
                Ok((s, b)) => why = format!("{}: {s} {}", crate::web::shown(n), words(n, &b)),
                Err(e) => why = e,
            }
        }
        Err(why)
    }

    /// The committee after `p`'s, which the update of `p` brings (the answer frames each update: its length, four bytes that
    /// name the fork, the update).
    fn update(&self, first: usize, p: u64, mut take: impl FnMut(&[u8]) -> Result<u64, shard_beacon::Wrong>) -> Result<u64, String> {
        self.ask(first, &format!("/eth/v1/beacon/light_client/updates?start_period={p}&count=1"), |b| {
            let n = u64::from_le_bytes(b.get(..8).ok_or("no update")?.try_into().unwrap()) as usize;
            let of = take(n.checked_add(8).and_then(|end| b.get(12..end)).ok_or("an update cut short")?).map_err(|e| e.to_string())?;
            // (that of another time may be as well signed)
            (of == p + 1).then_some(of).ok_or(format!("asked for the committee of period {}, and given that of {of}", p + 1))
        })
    }

    /// From the root that is trusted to the committees of `now` (a slot).
    pub fn begin(&self, net: &'static Net, trusted: &Root, now: u64) -> Result<Light, String> {
        let (mut light, first) = self.ask(0, &format!("/eth/v1/beacon/light_client/bootstrap/0x{}", hex(trusted)), |b| Light::start(net, trusted, b).map_err(|e| e.to_string()))?;
        if first.slot + OLDEST < now {
            return Err(format!("0x{} is of slot {}, {} days ago: too long to begin from", hex(trusted), first.slot, (now - first.slot) / 7200));
        }
        for p in period(first.slot)..=period(now) {
            match self.update(0, p, |b| light.next(b)) {
                // (the present period's is not needed yet: it is asked for again while it lasts)
                Err(e) if p < period(now) => return Err(format!("the committee after period {p}: {e}")),
                _ => {}
            }
        }
        Ok(light)
    }
}

fn root_of(s: &str, whose: &str) -> Result<Root, String> {
    unhex::<32>(s.trim()).ok_or(format!("{whose}: a block root is 0x and 64 digits"))
}

/// The root to begin from: the one in `--trust-file`, kept there by an earlier run; the one given by `--trust`; else the one
/// that is final by four of five public servers.
fn trusted(a: &Args, net: &Net) -> Result<Root, String> {
    if let Some(f) = a.get("--trust-file") {
        match std::fs::read_to_string(f) {
            Ok(t) => return root_of(&t, f),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{f}: {e}")),
        }
    }
    if let Some(r) = a.get("--trust") {
        return root_of(r, "--trust");
    }
    if net.chain != 1 {
        return Err("--trust 0xROOT: the root of a final beacon block to begin from".into());
    }
    let mut tries = 0;
    loop {
        let said: Vec<(&str, Option<Root>)> = std::thread::scope(|s| {
            let all: Vec<_> = CHECKPOINTS.iter().map(|c| s.spawn(move || (*c, last_by(c)))).collect();
            all.into_iter().map(|t| t.join().unwrap_or(("", None))).collect()
        });
        if let Some(r) = agreed(&said, AGREE) {
            return Ok(r);
        }
        tries += 1;
        let all: Vec<String> = said.iter().map(|(c, r)| format!("{c}: {}", r.map_or("nothing".into(), |r| format!("0x{}", hex(&r))))).collect();
        let why = format!("no {AGREE} of these say the same block is final: {}", all.join(", "));
        // (they learn of a new one within a minute or two of each other, once an epoch)
        if tries == TRIES || STOP.load(Relaxed) {
            return Err(format!("{why}; and no --trust 0xROOT is given"));
        }
        println!("{why}: asked again in 15 seconds");
        std::thread::sleep(Duration::from_secs(15));
    }
}

/// The beginning of an answer of `addr` that is no answer, in a line.
fn words(addr: &str, b: &[u8]) -> String {
    let said = String::from_utf8_lossy(&b[..b.len().min(4096)]).split_whitespace().collect::<Vec<_>>().join(" ");
    crate::web::words(addr, &said, 80)
}

/// The final block's root by a checkpoint server.
fn last_by(server: &str) -> Option<Root> {
    let (status, b) = crate::web::get(server, "/eth/v1/beacon/states/finalized/finality_checkpoints", "application/json", WAIT, 1 << 16).ok()?;
    let v = Val::parse(&b).filter(|_| status == 200)?.0;
    unhex(std::str::from_utf8(v.get("data")?.get("finalized")?.get("root")?.str()?).ok()?)
}

/// The root that at least `enough` of them say.
pub fn agreed(said: &[(&str, Option<Root>)], enough: usize) -> Option<Root> {
    said.iter().filter_map(|s| s.1).find(|r| said.iter().filter(|s| s.1 == Some(*r)).count() >= enough)
}

/// The final block's root, kept to begin from the next time.
fn keep(file: &str, root: &Root) {
    crate::trust::keep(file, &format!("0x{}\n", hex(root)));
}

/// Ethereum's state, proved from what its validators signed, where nothing of its gossip is heard: the signatures are asked
/// of beacon nodes, the proofs of a JSON-RPC, and neither is believed.
pub struct Asked {
    light: Light,
    nodes: Nodes,
    far: Far,
    keep: Option<String>,
    /// The slot of the newest final block seen.
    last: u64,
}

impl Asked {
    pub fn new(a: &Args, far: &str) -> Result<Asked, String> {
        let net = Net::of(1).unwrap();
        let nodes = Nodes::of(a, net);
        Ok(Asked { light: begin(a, net, &nodes, net.slot_at(shard_base::now_ns()))?, nodes, far: Far::new(far)?, keep: a.get("--trust-file").map(str::to_string), last: 0 })
    }

    /// The newest block that two thirds of the sync committee signed: its hash.
    pub fn newest(&mut self, now: u64) -> Result<Word, String> {
        let light = &mut self.light;
        // (each time's committee is signed for by the one before it: from the newest known on, however long nobody asked)
        while let Some(p) = light.periods().max().filter(|p| *p <= period(now)) {
            if let Err(e) = self.nodes.update(0, p, |b| light.next(b)) {
                // (that of the present time is not needed yet, and is asked for again)
                if p < period(now) {
                    return Err(format!("the committee after period {p}: {e}"));
                }
                break;
            }
        }
        if let Some(f) = &self.keep {
            let last = self.last;
            let h = self.nodes.ask(0, "/eth/v1/beacon/light_client/finality_update", |b| match light.finality(b) {
                // (an old one is as well signed: it would turn the file back)
                Ok(h) if h.slot <= last => Err(format!("no final block after slot {last}")),
                h => h.map_err(|e| e.to_string()),
            });
            if let Ok(h) = h {
                self.last = h.slot;
                keep(f, &h.root());
            }
        }
        let s = self.nodes.ask(0, "/eth/v1/beacon/light_client/optimistic_update", |b| match light.newest(b) {
            // (an old one is as well signed as a new one)
            Ok(s) if s.header.slot + 100 < now => Err(format!("its newest block is of slot {}, and it is {now}", s.header.slot)),
            s => s.map_err(|e| e.to_string()),
        })?;
        Ok(s.hash)
    }

    /// A contract's slot as it is after that block; that block's number.
    pub fn slot(&mut self, contract: [u8; 20], slot: Word, now: u64) -> Result<(Word, u64), String> {
        let (hash, ask) = (self.newest(now)?, [crate::far::Ask { address: contract, slots: vec![slot] }]);
        let got = self.far.prove(&hash, None, &ask, &[], WAIT).and_then(|(head, got, _)| Ok((got.into_iter().next().unwrap()?.words(&[slot])?[0], head.block.number)));
        got.map_err(|m| format!("{}: {m}", crate::web::shown(self.far.addr())))
    }
}

/// What is asked for beside the gossip, and what comes of it. (`first`: the beacon node to begin with.)
enum Want {
    Committee { first: usize, period: u64 },
    Last { first: usize },
    Turns { slot: u64, state: Root, format: Vec<u8> },
    Keys { slot: u64, state: Root, who: Vec<u64>, format: Vec<u8> },
}

enum Brought {
    Committee(Vec<u8>),
    Last(Vec<u8>),
    Turns { slot: u64, state: Root, given: Vec<Root> },
    Keys { slot: u64, state: Root, who: Vec<u64>, keys: Vec<[u8; 48]>, given: Vec<Root> },
    Nothing(String),
}

/// Keys proved at a time (each some 1.6 KB of proof); between two questions (the node that cuts proofs told a stranger 429
/// at one a second); before a question that came to nothing is asked again.
const KEYS: usize = 32;
const PAUSE: Duration = Duration::from_millis(2500);
const AGAIN: Duration = Duration::from_secs(20);

fn bring(nodes: &Nodes, w: Want) -> Brought {
    let whole = |b: &[u8]| Ok(b.to_vec());
    let got = || -> Result<Brought, String> {
        let proofs = || nodes.proofs.as_deref().ok_or_else(|| "no node to cut proofs (--proofs)".to_string());
        let proof = |state: &Root, format: &[u8]| -> Result<Vec<Root>, String> {
            let b = json(proofs()?, &format!("/eth/v0/beacon/proof/state/0x{}?format=0x{}", hex(state), hex(format)))?;
            let v = Val::parse(&b).ok_or("no JSON")?.0;
            let leaves = v.get("data").and_then(|d| d.get("leaves")).ok_or("no leaves")?;
            leaves.items().map(|l| l.str().and_then(|s| unhex(std::str::from_utf8(s).ok()?))).collect::<Option<_>>().ok_or("a leaf that does not read".into())
        };
        Ok(match w {
            // (whether it is right is seen where it is taken: if not, another node is asked first the next time)
            Want::Committee { first, period } => {
                let mut all = Vec::new();
                nodes.update(first, period, |b| {
                    all = b.to_vec();
                    Ok(period + 1)
                })?;
                Brought::Committee(all)
            }
            Want::Last { first } => Brought::Last(nodes.ask(first, "/eth/v1/beacon/light_client/finality_update", whole)?),
            Want::Turns { slot, state, format } => Brought::Turns { slot, state, given: proof(&state, &format)? },
            Want::Keys { slot, state, who, format } => {
                let given = proof(&state, &format)?;
                std::thread::sleep(PAUSE);
                let ids: Vec<String> = who.iter().map(u64::to_string).collect();
                let b = json(proofs()?, &format!("/eth/v1/beacon/states/head/validators?id={}", ids.join(",")))?;
                let v = Val::parse(&b).ok_or("no JSON")?.0;
                let of: HashMap<u64, [u8; 48]> = v
                    .get("data")
                    .into_iter()
                    .flat_map(|d| d.items())
                    .filter_map(|x| {
                        let index = std::str::from_utf8(x.get("index")?.str()?).ok()?.parse().ok()?;
                        let mut k = Vec::new();
                        shard_base::put::unhex(x.get("validator")?.get("pubkey")?.str()?, &mut k).then_some(())?;
                        Some((index, k.try_into().ok()?))
                    })
                    .collect();
                let keys = who.iter().map(|w| of.get(w).copied()).collect::<Option<_>>().ok_or("not all the keys")?;
                Brought::Keys { slot, state, who, keys, given }
            }
        })
    };
    got().unwrap_or_else(Brought::Nothing)
}

fn json(url: &str, path: &str) -> Result<Vec<u8>, String> {
    match crate::web::get(url, path, "application/json", WAIT, 4 << 20)? {
        (200, b) => Ok(b),
        (s, b) => Err(format!("{}: {s} {}", crate::web::shown(url), words(url, &b))),
    }
}

/// A beacon block that was heard. `made`: whether by the one whose turn it was; `None`: that is not known, or was not
/// looked at.
struct Seen {
    block: Block,
    heard: u64,
    made: Option<bool>,
}

/// How many blocks went how.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Count {
    pub blocks: u64,
    /// The proposer's signature: right, wrong, not known whose turn it was.
    pub made: [u64; 3],
    /// Slots whose proposer signed a second block.
    pub twice: u64,
    /// Attested by the slot's own votes; by the next block's.
    pub votes: u64,
    pub next: u64,
}

/// The ring followed, and what it proves.
pub struct Watch {
    net: &'static Net,
    light: Light,
    votes: Votes,
    proposers: Proposers,
    /// A copy of these for whoever has to know at once whose a block is ([`Judge`]), changed whole: nobody waits there while proofs and
    /// keys are checked here.
    told: Arc<RwLock<Arc<Proposers>>>,
    /// The blocks heard, by slot; the roots two thirds voted for: how many, when that was known.
    seen: BTreeMap<(u64, Root), Seen>,
    voted: HashMap<Root, (u64, u32, u64)>,
    rungs: Arc<Mutex<Rungs>>,
    pub count: Count,
    ask: SyncSender<Want>,
    brought: Receiver<Brought>,
    /// When each kind of thing may be asked for again; with which node to begin for the first two.
    after: [Option<Instant>; 4],
    first: [usize; 2],
    /// Signatures that may be checked now: of votes for blocks that were heard, of other votes, of blocks.
    purse: Purse,
    keep: Option<String>,
    say: bool,
    /// Whether there is a node to ask whose turns the slots are.
    turns: bool,
    /// How long the newest block took to be read and hashed; and that, with the check of the signature, of those rightly signed.
    hashed: Duration,
    pub took: Took,
}

/// Slots whose blocks are remembered; blocks of one slot, at the most, that are known to be not its proposer's, and that
/// nothing is known of (one of them may be the slot's: its votes tell). Of slots so far back only what was signed or voted
/// for is kept.
const SLOTS: u64 = 96;
const UNSIGNED: usize = 32;
const UNKNOWN: usize = 1024;
const SETTLED: u64 = 4;

/// Signatures checked a second at the most, of each kind: a check is a millisecond or two of work, honest nodes give some
/// dozens a slot, and anybody can send any number of false ones. (As many at once as in two seconds.)
const CHECKS: [f64; 3] = [100.0, 20.0, 40.0];
const KNOWN: usize = 0;
const OTHERS: usize = 1;
const BLOCKS: usize = 2;

struct Purse {
    at: Instant,
    have: [f64; 3],
}

impl Purse {
    fn new() -> Purse {
        Purse { at: Instant::now(), have: CHECKS.map(|n| 2.0 * n) }
    }

    fn may(&mut self, kind: usize) -> bool {
        let passed = self.at.elapsed().as_secs_f64();
        self.at = Instant::now();
        for (have, n) in self.have.iter_mut().zip(CHECKS) {
            *have = (*have + passed * n).min(2.0 * n);
        }
        let may = self.have[kind] >= 1.0;
        self.have[kind] -= if may { 1.0 } else { 0.0 };
        may
    }
}

impl Watch {
    pub fn new(light: Light, nodes: Nodes, keep: Option<String>, say: bool) -> Watch {
        let (turns, (ask, wants)) = (nodes.proofs.is_some(), std::sync::mpsc::sync_channel::<Want>(8));
        let (tx, brought) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for w in wants {
                if tx.send(bring(&nodes, w)).is_err() {
                    return;
                }
                std::thread::sleep(PAUSE);
            }
        });
        let (net, told) = (light.net(), nobodys(light.net()));
        Watch { net, light, votes: Votes::default(), proposers: Proposers::new(net), told, seen: BTreeMap::new(), voted: HashMap::new(), rungs: Arc::default(), count: Count::default(), ask, brought, after: [None; 4], first: [0; 2], purse: Purse::new(), keep, say, turns, hashed: Duration::ZERO, took: Took::default() }
    }

    /// What is known of the proposers now, told to whoever judges by it.
    fn tell(&self) {
        *self.told.write().unwrap() = Arc::new(self.proposers.clone());
    }

    /// Something the network gossiped: a block, or votes. (Its topic by the ring's number of it.)
    pub fn heard(&mut self, topic: u16, ssz: &[u8], at: u64) {
        match topic {
            1 => {
                // (a signed block's slot comes first in its message: one of another time is not worth being hashed)
                let Some(slot) = ssz.get(100..108).map(|s| u64::from_le_bytes(s.try_into().unwrap())).filter(|s| self.net.in_time(*s, at, SLOTS)) else { return };
                let t = Instant::now();
                if let Some(b) = block::read(ssz, self.net.gloas_at(slot)) {
                    self.hashed = t.elapsed();
                    self.block(b, at);
                }
            }
            7 => {
                let Some(c) = Contribution::read(ssz).filter(|c| self.net.in_time(c.slot, at, 2)) else { return };
                let heard = self.seen.range((c.slot.saturating_sub(8), [0; 32])..).any(|(k, _)| k.1 == c.root);
                let purse = &mut self.purse;
                if let Some(n) = self.votes.take(&self.light, &c, || purse.may(if heard { KNOWN } else { OTHERS })).filter(|n| *n >= ENOUGH) {
                    self.voted(c.root, c.slot, n, at, true);
                }
            }
            _ => {}
        }
    }

    fn block(&mut self, b: Block, at: u64) {
        let (slot, root) = (b.header.slot, b.root);
        // (one of another time is not followed)
        if !self.net.in_time(slot, at, SLOTS) {
            return;
        }
        // (its root says nothing of its signature: a copy with another one, heard first, does not stand for it)
        let before = self.seen.get(&(slot, root)).map(|s| (s.made, s.block.signature));
        if before.is_some_and(|(made, signature)| made == Some(true) || signature == b.signature) {
            return;
        }
        if slot > 0 && !self.voted.contains_key(&b.header.parent) && b.sync.count() >= ENOUGH && self.purse.may(BLOCKS) {
            if let Ok(n) = self.light.signed(&b.header.parent, slot - 1, &b.sync) {
                self.voted(b.header.parent, slot - 1, n, at, false);
            }
        }
        let t = Instant::now();
        let made = self.proposers.made(&b, || self.purse.may(BLOCKS));
        if made == Some(true) {
            self.took.note(self.hashed + t.elapsed());
        }
        let place = |made: Option<bool>| made.map_or(2, |m| !m as usize);
        if let Some((was, _)) = before {
            if made != Some(true) {
                return;
            }
            self.seen.remove(&(slot, root));
            self.count.blocks -= 1;
            self.count.made[place(was)] -= 1;
        }
        // (a slot has one block, seldom two: a flood of others is somebody's noise)
        let of_slot = || self.seen.range((slot, [0; 32])..=(slot, [0xff; 32])).map(|(_, s)| s);
        let most = if made.is_some() { UNSIGNED } else { UNKNOWN };
        if made != Some(true) && !self.voted.contains_key(&root) && of_slot().filter(|s| s.made == made).count() >= most {
            return;
        }
        if made == Some(true) && of_slot().any(|s| s.made == Some(true)) {
            self.count.twice += 1;
            println!("slot {slot}: its proposer signed two blocks, {} is the second", short(&root));
        }
        self.count.blocks += 1;
        self.count.made[place(made)] += 1;
        if made == Some(true) {
            self.rungs.lock().unwrap().made(&b, at);
        }
        self.seen.insert((slot, root), Seen { block: b, heard: at, made });
        while self.seen.keys().next().is_some_and(|k| k.0 + SLOTS < slot) {
            self.seen.pop_first();
        }
        if self.seen.len() > UNKNOWN {
            let voted = &self.voted;
            self.seen.retain(|k, s| k.0 + SETTLED >= slot || s.made == Some(true) || voted.contains_key(&k.1));
        }
        if let Some((_, n, when)) = self.voted.get(&root).copied() {
            self.attested(root, n, at.max(when));
        }
    }

    /// Two thirds voted for this root in this slot. `own`: by the slot's own votes, not as the next block has them.
    fn voted(&mut self, root: Root, slot: u64, n: u32, at: u64, own: bool) {
        if let Some(v) = self.voted.get_mut(&root) {
            // (more votes of the same)
            v.1 = v.1.max(n);
            let mut g = self.rungs.lock().unwrap();
            if let Some(a) = g.attested.as_mut().filter(|a| a.root == root) {
                a.votes = a.votes.max(n);
            }
            return;
        }
        *(if own { &mut self.count.votes } else { &mut self.count.next }) += 1;
        self.voted.insert(root, (slot, n, at));
        self.voted.retain(|_, v| v.0 + SLOTS >= slot);
        self.attested(root, n, at);
    }

    /// A block that is heard and voted for.
    fn attested(&mut self, root: Root, votes: u32, at: u64) {
        let Some(s) = self.seen.values_mut().rev().find(|s| s.block.root == root) else { return };
        let (slot, exec) = (s.block.header.slot, s.block.exec);
        if s.made.is_none() {
            // (its turn came where many false ones did: it was not looked at then)
            s.made = self.proposers.made(&s.block, || true);
            if let Some(m) = s.made {
                self.count.made[2] -= 1;
                self.count.made[!m as usize] += 1;
            }
            if s.made == Some(true) {
                self.rungs.lock().unwrap().made(&s.block, s.heard);
            }
        }
        let (made, heard, by) = (s.made, s.heard, s.block.header.proposer);
        // two thirds voted for a block of another validator than the one whose turn it was: what was proved of the turns is of a state
        // that the chain left before this epoch began. Held on to, it would have the chain's own blocks refused for the rest of it
        if self.proposers.whose(slot).is_some_and(|w| w != by) {
            println!("slot {slot}: {} is voted for, and by what is known here another validator's turn it was: whose turns the slots are is asked again", short(&root));
            self.proposers.forget(slot / EPOCH);
            self.tell();
        }
        let after = |t: u64| t.saturating_sub(self.net.begins(slot)) as f64 / 1e9;
        let mut g = self.rungs.lock().unwrap();
        g.after.push_back(after(at) * 1e3);
        if g.after.len() > 300 {
            g.after.pop_front();
        }
        if g.attested.as_ref().is_none_or(|a| a.slot < slot) {
            g.attested = Some(Rung { slot, root, exec, at, votes });
        }
        if self.say {
            let what = match exec {
                Exec::Carries { number, hash, .. } => format!("block {number} {}", short(&hash)),
                Exec::Bids { hash, on } => format!("block {} (bids {})", short(&on), short(&hash)),
            };
            let made = match made {
                Some(true) => "signed by its proposer",
                Some(false) => "NOT its proposer's",
                None => "whose turn it was is not known",
            };
            println!("slot {slot} {}: {what}: heard at {:.2} s, {made}; voted for by {votes} of 512 at {:.2} s", short(&root), after(heard), after(at));
        }
    }

    /// What was asked for and came, taken if it is right; and what is missing now, asked for.
    pub fn tend(&mut self, now: u64) {
        while let Ok(b) = self.brought.try_recv() {
            let wrong = |e: &dyn std::fmt::Display| println!("not taken from a beacon node: {e}");
            match b {
                Brought::Committee(b) => {
                    let before = self.light.periods().max();
                    match self.light.next(&b) {
                        Ok(p) if Some(p) > before => {
                            println!("the sync committee of period {p} is known (slots {} to {})", p * shard_beacon::PERIOD, (p + 1) * shard_beacon::PERIOD - 1);
                            self.after[0] = None;
                        }
                        got => {
                            // (one that is held already is as well signed: that node stands still, or says it again)
                            match got {
                                Ok(p) => wrong(&format!("the sync committee of period {p}, which is known")),
                                Err(e) => wrong(&e),
                            }
                            (self.first[0], self.after[0]) = (self.first[0] + 1, Some(Instant::now() + AGAIN));
                        }
                    }
                }
                Brought::Last(b) => match self.light.finality(&b) {
                    // (one as old as what is held is as well signed: that node stands still, or the chain does)
                    Ok(h) if self.rungs.lock().unwrap().last.is_some_and(|l| l.0 >= h.slot) => {
                        (self.first[1], self.after[1]) = (self.first[1] + 1, Some(Instant::now() + AGAIN));
                    }
                    Ok(h) => {
                        let root = h.root();
                        self.rungs.lock().unwrap().last = Some((h.slot, root));
                        if let Some(f) = &self.keep {
                            keep(f, &root);
                        }
                    }
                    Err(e) => {
                        wrong(&e);
                        (self.first[1], self.after[1]) = (self.first[1] + 1, Some(Instant::now() + AGAIN));
                    }
                },
                Brought::Turns { slot, state, given } => {
                    if !self.proposers.turns(slot, &state, &given) {
                        wrong(&"a proof of the proposers that does not lead to the state");
                    }
                    self.after[3] = None;
                    self.tell();
                }
                Brought::Keys { slot, state, who, keys, given } => {
                    if !self.proposers.keys(slot, &state, &who, &keys, &given) {
                        wrong(&"proposers' keys that are not the state's");
                    } else {
                        self.after[3] = None;
                        self.tell();
                    }
                }
                Brought::Nothing(e) => println!("a beacon node: {e}"),
            }
        }
        let (slot, epoch) = (self.net.slot_at(now), self.net.slot_at(now) / EPOCH);
        let mut want = |i: usize, again: Duration, w: Want| {
            if self.after[i].is_none_or(|t| t <= Instant::now()) && self.ask.try_send(w).is_ok() {
                self.after[i] = Some(Instant::now() + again);
            }
        };
        // the committee after the present one (or the present one, where that is missing)
        if let Some(p) = self.light.periods().max().filter(|p| *p <= period(slot)) {
            want(0, Duration::from_secs(300), Want::Committee { first: self.first[0], period: p });
        }
        // the final block, once an epoch, when the votes for it are in: the one two epochs back
        let last = self.rungs.lock().unwrap().last.map_or(0, |l| l.0);
        if slot % EPOCH >= 4 && last + 2 * EPOCH < epoch * EPOCH {
            want(1, Duration::from_secs(90), Want::Last { first: self.first[1] });
        }
        // whose turns the next slots are, by the state of a block that two thirds voted for
        if !self.turns {
            return;
        }
        let Some(state) = self.rungs.lock().unwrap().attested.as_ref().and_then(|a| Some((a.slot, self.seen.get(&(a.slot, a.root))?.block.header.state_root))) else { return };
        if !(self.proposers.knows(epoch) && self.proposers.knows(epoch + 1)) && state.0 / EPOCH == epoch {
            let format = self.proposers.plan_turns(state.0).format();
            want(2, AGAIN, Want::Turns { slot: state.0, state: state.1, format });
        }
        let who: Vec<u64> = self.proposers.unknown().into_iter().take(KEYS).collect();
        if !who.is_empty() {
            let format = self.proposers.plan_keys(state.0, &who).format();
            want(3, AGAIN, Want::Keys { slot: state.0, state: state.1, who, format });
        }
    }

    /// Reads the ring until the process is stopped, or for so long.
    pub fn run(&mut self, ring: &mut Reader, until: Option<Instant>, mut each: impl FnMut(&Watch)) {
        let mut tended = Instant::now() - Duration::from_secs(1);
        while !STOP.load(Relaxed) && until.is_none_or(|t| Instant::now() < t) {
            // (by the clock, whatever the ring holds)
            if tended.elapsed() >= Duration::from_millis(500) {
                tended = Instant::now();
                self.tend(shard_base::now_ns());
                each(self);
            }
            match ring.poll() {
                Poll::Rec(r) if r.kind == rec::GOSSIP => {
                    let at = r.ts_ns;
                    let Some(g) = rec::read_gossip(r.data).filter(|g| g.net == self.net.chain && matches!(g.topic, 1 | 7)) else { continue };
                    if let (topic, Some(ssz)) = (g.topic, crate::beacon::plain(&g)) {
                        self.heard(topic, &ssz, at);
                    }
                }
                Poll::Rec(_) => {}
                Poll::Lost(n) => println!("the ring ran over {n} records before they were read"),
                Poll::Empty => std::thread::sleep(Duration::from_millis(2)),
            }
        }
    }
}

/// Nobody's turns, to begin with.
fn nobodys(net: &'static Net) -> Arc<RwLock<Arc<Proposers>>> {
    Arc::new(RwLock::new(Arc::new(Proposers::new(net))))
}

/// From the root that is trusted on. (Where a program did not run for weeks what its file holds is too old for that: a root given
/// beside it may be fresh.)
fn begin(a: &Args, net: &'static Net, nodes: &Nodes, now: u64) -> Result<Light, String> {
    let mut root = trusted(a, net)?;
    let light = match (nodes.begin(net, &root, now), a.get("--trust"), a.get("--trust-file")) {
        (Err(e), Some(given), Some(f)) if root_of(given, "--trust")? != root => {
            root = root_of(given, "--trust")?;
            nodes.begin(net, &root, now).map_err(|why| format!("{f}: {e}; --trust: {why}"))?
        }
        (Err(e), None, Some(f)) => return Err(format!("{f}: {e} (a fresh root can be given beside it, with --trust)")),
        (got, ..) => got?,
    };
    println!("from beacon block 0x{} on: the sync committees of periods {:?} are known", hex(&root), light.periods().collect::<Vec<_>>());
    Ok(light)
}

/// The network by its execution layer's number, where to ask of it, and its gossip from the oldest that is held.
fn open(a: &Args, chain: u64, ring: &str) -> (&'static Net, Nodes, Reader) {
    let net = Net::of(chain).unwrap_or_else(|| crate::die(&format!("chain {chain}: its consensus layer is not known here (1 and 560048 are)")));
    let mut r = Reader::open(Path::new(ring)).unwrap_or_else(|e| crate::die(&format!("{ring}: {e}")));
    r.seek_oldest();
    (net, Nodes::of(a, net), r)
}

/// The ring followed in a thread of its own; what it proves, whenever that is asked for, and of any block whose it is. No beacon
/// node to be had is no end: they are asked again every minute.
pub fn follow(a: &Args, chain: u64, ring: &str) -> (Say, Judge) {
    let (net, nodes, mut r) = open(a, chain, ring);
    let (a, rungs, proposers) = (a.clone(), Arc::<Mutex<Rungs>>::default(), nobodys(net));
    let (told, by) = (rungs.clone(), proposers.clone());
    std::thread::spawn(move || {
        let light = loop {
            match begin(&a, net, &nodes, net.slot_at(shard_base::now_ns())) {
                Ok(l) => break l,
                Err(e) => println!("--attest: {e}: again in a minute"),
            }
            std::thread::sleep(Duration::from_secs(60));
        };
        let mut w = Watch::new(light, nodes, a.get("--trust-file").map(str::to_string), false);
        (w.rungs, w.told) = (rungs, proposers);
        w.run(&mut r, None, |_| {});
    });
    (Box::new(move || told.lock().unwrap().say(net)), judge(by))
}

/// (The lock is held for as long as it takes to copy a pointer, not while a signature is checked.)
fn judge(by: Arc<RwLock<Arc<Proposers>>>) -> Judge {
    Box::new(move |ssz, heard| {
        let now = by.read().unwrap().clone();
        now.made_of(ssz, heard)
    })
}

/// The flags of `attest`: each takes a value.
const VALUED: [&str; 8] = ["--heads", "--network", "--beacon", "--proofs", "--trust", "--trust-file", "--status", "--seconds"];

/// `attest`: the ring's blocks, each with who signed it and when that was known.
pub fn run(a: &Args) {
    let usage = "attest --heads RING [--network 1] [--beacon URL ..] [--proofs URL] [--trust 0xROOT] [--trust-file FILE] [--status FILE] [--seconds N]";
    a.known(&VALUED, &[]).unwrap_or_else(|e| crate::die(&format!("attest: {e} (docs/attest.md)")));
    crate::run::stop_on_signals();
    let ring = a.get("--heads").unwrap_or_else(|| crate::die(usage));
    let (net, nodes, mut r) = open(a, a.num("--network", 1), ring);
    let light = begin(a, net, &nodes, net.slot_at(shard_base::now_ns())).unwrap_or_else(|e| crate::die(&e));
    let mut w = Watch::new(light, nodes, a.get("--trust-file").map(str::to_string), true);
    let until = a.get("--seconds").map(|_| Instant::now() + Duration::from_secs(a.num("--seconds", 0)));
    let status = a.get("--status").map(str::to_string);
    w.run(&mut r, until, |w| {
        if let Some(f) = &status {
            let _ = std::fs::write(format!("{f}.new"), w.rungs.lock().unwrap().say(w.net) + "\n").and_then(|_| std::fs::rename(format!("{f}.new"), f));
        }
    });
    let c = &w.count;
    println!("{} blocks: {} signed by their proposers ({} slots twice), {} not, {} of proposers not known; attested by {} slots' own votes, {} by the next block; to hash a block and check its signature took {} ms", c.blocks, c.made[0], c.twice, c.made[1], c.made[2], c.votes, c.next, w.took.say());
    println!("{}", w.rungs.lock().unwrap().say(w.net));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    macro_rules! data {
        ($f:literal) => {
            include_bytes!(concat!("../../beacon/tests/data/", $f))
        };
    }

    const START: &str = "168900bf27fe51579cb1bde29d834afdd314f89db089829caa0289fc3af44f9d";
    const NOW: u64 = 15_929_960;

    /// A beacon node that has these files at these paths, and nothing else.
    fn serve(files: Vec<(String, Vec<u8>)>) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut b = [0u8; 4096];
                let n = s.read(&mut b).unwrap();
                let line = String::from_utf8_lossy(&b[..n]).lines().next().unwrap_or("").to_string();
                let path = line.split(' ').nth(1).unwrap_or("").to_string();
                let (status, body) = files.iter().find(|f| path.starts_with(&f.0)).map_or(("404 Not Found", &b"{}"[..]), |f| ("200 OK", &f.1));
                let _ = s.write_all(&[format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n", body.len()).as_bytes(), body].concat());
            }
        });
        addr
    }

    fn framed(update: &[u8]) -> Vec<u8> {
        [&(update.len() as u64 + 4).to_le_bytes()[..], &[0x8c, 0x9f, 0x62, 0xfe], update].concat()
    }

    fn nodes() -> Nodes {
        let files = vec![
            (format!("/eth/v1/beacon/light_client/bootstrap/0x{START}"), data!("mainnet-bootstrap.ssz").to_vec()),
            ("/eth/v1/beacon/light_client/updates?start_period=1944&count=1".into(), framed(data!("mainnet-update-1944.ssz"))),
            ("/eth/v1/beacon/light_client/finality_update".into(), data!("mainnet-finality.ssz").to_vec()),
        ];
        // (one that has nothing is asked first: the next is asked then)
        Nodes { all: vec![serve(vec![]), serve(files)], proofs: None }
    }

    #[test]
    fn begun_from_a_root_by_what_any_node_says_and_not_from_one_too_old() {
        let (net, root) = (Net::of(1).unwrap(), unhex(START).unwrap());
        let n = nodes();
        assert_eq!(n.begin(net, &root, NOW).unwrap().periods().collect::<Vec<_>>(), [1944, 1945]);
        assert!(n.begin(net, &[1; 32], NOW).is_err());
        assert!(n.begin(net, &root, NOW + 15 * 7200).err().unwrap().contains("too long"));
        assert!(n.begin(net, &root, NOW + 8192).err().unwrap_or_default().is_empty(), "the present period's update is not needed yet");
        assert!(n.begin(net, &root, NOW + 2 * 8192).err().unwrap().contains("the committee after period 1945"));
        // a file whose root is too old, or nobody's: with a fresh one given beside it that one is taken
        let file = std::env::temp_dir().join(format!("evm-shard-attest-old-{}", std::process::id())).to_string_lossy().into_owned();
        std::fs::write(&file, format!("0x{}\n", "11".repeat(32))).unwrap();
        let with = |more: &[&str]| Args::of(["attest", "--trust-file", &file].iter().chain(more).map(|s| s.to_string()));
        assert_eq!(begin(&with(&["--trust", START]), net, &n, NOW).unwrap().periods().collect::<Vec<_>>(), [1944, 1945]);
        assert!(begin(&with(&[]), net, &n, NOW).err().unwrap().contains("with --trust"));
        assert!(begin(&with(&["--trust", &"22".repeat(32)]), net, &n, NOW).err().unwrap().contains("; --trust: "));
        std::fs::remove_file(&file).unwrap();
        // which root is final: that which enough say
        let said = |r: [Option<u8>; 5]| r.map(|r| ("", r.map(|b| [b; 32])));
        assert_eq!(agreed(&said([Some(1), Some(2), Some(1), Some(1), Some(1)]), 4), Some([1; 32]));
        assert_eq!((agreed(&said([Some(1), Some(2), Some(1), Some(1), None]), 4), agreed(&said([None; 5]), 4)), (None, None));
    }

    #[test]
    fn every_flag_that_is_read_is_known() {
        crate::args::read_in(include_str!("attest.rs")).iter().for_each(|f| assert!(VALUED.contains(f), "{f}"));
    }

    /// Mainnet's own votes of a slot, and two of its blocks.
    #[test]
    fn a_block_climbs_as_it_is_heard_and_voted_for() {
        let (net, root) = (Net::of(1).unwrap(), unhex(START).unwrap());
        let n = nodes();
        let dir = std::env::temp_dir().join(format!("evm-shard-attest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let keep = dir.join("trust").to_string_lossy().into_owned();
        let mut w = Watch::new(n.begin(net, &root, NOW).unwrap(), n, Some(keep.clone()), false);
        let at = |slot: u64, ms: u64| net.begins(slot) + ms * 1_000_000;
        // a block carries the votes for the one before it, which was not heard: known to be voted for, and no more
        let first = data!("mainnet-15929917.ssz");
        w.heard(1, first, at(15_929_917, 2000));
        w.heard(1, first, at(15_929_917, 2100));
        assert_eq!((w.count.clone(), w.rungs.lock().unwrap().attested.is_none()), (Count { blocks: 1, made: [0, 0, 1], twice: 0, votes: 0, next: 1 }, true));
        // one heard, then its slot's votes: at the third group's there are two thirds
        let votes = data!("mainnet-contributions.ssz");
        let c = Contribution::read(&votes[..360]).unwrap();
        let mut b = block::read(first, false).unwrap();
        (b.header.slot, b.root) = (c.slot, c.root);
        w.block(b.clone(), at(c.slot, 2300));
        for (i, v) in votes.chunks(360).enumerate() {
            w.heard(7, v, at(c.slot, 8100 + i as u64 * 10));
            let g = w.rungs.lock().unwrap();
            let a = g.attested.as_ref().map(|a| (a.slot, a.root, a.votes, a.at));
            assert!(if i < 2 { a.is_none() } else { a.is_some_and(|a| a.0 == c.slot && a.1 == c.root && a.2 >= 128 * i as u32 && a.3 == at(c.slot, 8120)) }, "{i}: {a:?}");
        }
        assert_eq!((w.count.votes, w.count.next), (1, 1));
        let said = w.rungs.lock().unwrap().say(net);
        assert!(said.contains(&format!("\"attested\":{{\"slot\":{}", c.slot)) && said.contains("\"votes\":511,\"after_ms\":8120}") && said.contains("\"proposed\":null") && said.contains("\"p50\":8120"), "{said}");
        // one of another time is not followed, nor one before its slot begins
        for slot in [c.slot + 5, c.slot + 1] {
            (b.header.slot, b.root) = (slot, [1; 32]);
            w.block(b.clone(), at(c.slot, 3000));
        }
        assert_eq!(w.count.blocks, 2);
        // votes first, the block after them: attested when it is heard
        (b.header.slot, b.root) = (c.slot + 1, [2; 32]);
        w.voted.insert([2; 32], (c.slot + 1, 400, at(c.slot + 1, 8000)));
        w.block(b, at(c.slot + 1, 9000));
        assert_eq!(w.rungs.lock().unwrap().attested.as_ref().map(|a| (a.slot, a.at)), Some((c.slot + 1, at(c.slot + 1, 9000))));
        // the final block is asked for once an epoch, and kept to begin from the next time
        let t = Instant::now();
        while w.rungs.lock().unwrap().last.is_none() {
            assert!(t.elapsed() < Duration::from_secs(20));
            w.tend(at(NOW, 0));
            std::thread::sleep(Duration::from_millis(10));
        }
        let last = w.rungs.lock().unwrap().last.unwrap();
        assert_eq!(std::fs::read_to_string(&keep).unwrap(), format!("0x{}\n", hex(&last.1)));
        let again = Args::of(["attest", "--trust-file", &keep].iter().map(|s| s.to_string()));
        assert_eq!(trusted(&again, net), Ok(last.1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Whose turn it was is learned from proofs, and then told of each block.
    #[test]
    fn a_blocks_proposer_is_known_by_proofs_and_its_signature_checked() {
        let (net, root) = (Net::of(1).unwrap(), unhex(START).unwrap());
        let n = nodes();
        let mut w = Watch::new(n.begin(net, &root, NOW).unwrap(), n, None, false);
        let d = data!("mainnet-proposer.raw");
        let number = |at: usize| u64::from_le_bytes(d[at..at + 8].try_into().unwrap());
        let (state, slot, who): (Root, u64, u64) = (d[..32].try_into().unwrap(), number(32), number(40));
        let len = |at: usize| u16::from_le_bytes([d[at], d[at + 1]]) as usize * 32;
        let roots = |b: &[u8]| b.chunks(32).map(|c| c.try_into().unwrap()).collect::<Vec<Root>>();
        let (a, rest) = d[100..].split_at(len(96));
        let (b, signed) = rest.split_at(len(98));
        assert!(w.proposers.turns(slot, &state, &roots(a)) && w.proposers.keys(slot, &state, &[who], &[d[48..96].try_into().unwrap()], &roots(b)));
        let block = block::read(signed, false).unwrap();
        let (s, at) = (block.header.slot, net.begins(block.header.slot) + 2_000_000_000);
        w.heard(1, signed, at);
        assert_eq!(w.count.made, [1, 0, 0]);
        assert_eq!(w.rungs.lock().unwrap().proposed.as_ref().map(|p| p.slot), Some(s));
        // the same in a flood of false ones, when no signature may be checked: kept, and looked at when it is voted for
        (w.seen, w.count, w.rungs) = (BTreeMap::new(), Count::default(), Arc::default());
        w.purse = Purse { at: Instant::now() + Duration::from_secs(3600), have: [0.0; 3] };
        for i in 0..100u8 {
            let mut b = block.clone();
            (b.root, b.header.proposer) = ([i; 32], b.header.proposer + 1);
            w.block(b, at);
        }
        assert_eq!((w.seen.len(), w.count.made), (UNSIGNED, [0, UNSIGNED as u64, 0]), "(of the wrong proposers, some)");
        w.purse = Purse { at: Instant::now() + Duration::from_secs(3600), have: [0.0; 3] };
        w.block(block.clone(), at);
        assert_eq!((w.count.made[2], w.rungs.lock().unwrap().proposed.is_none()), (1, true));
        w.voted(block.root, s, 400, at + 6_000_000_000, true);
        assert_eq!(w.count.made, [1, UNSIGNED as u64, 0]);
        let g = w.rungs.lock().unwrap();
        assert_eq!((g.proposed.as_ref().map(|p| (p.root, p.at)), g.attested.as_ref().map(|p| (p.root, p.votes))), (Some((block.root, at)), Some((block.root, 400))));
    }

    /// What is proved of the turns is at once with whoever judges a gossiped block by it. A copy of a block with another signature has the
    /// block's own root: it neither stands for it nor, voted for, speaks against the turns. A block of another validator, voted for, does.
    #[test]
    fn a_block_is_judged_by_what_is_proved_so_far_and_votes_overrule_the_turns() {
        let (net, root) = (Net::of(1).unwrap(), unhex(START).unwrap());
        let n = nodes();
        let mut w = Watch::new(n.begin(net, &root, NOW).unwrap(), n, None, false);
        let by = judge(w.told.clone());
        let judge = |ssz: &[u8]| by(ssz, net.begins(u64::from_le_bytes(ssz[100..108].try_into().unwrap())) + 2_000_000_000);
        let d = data!("mainnet-proposer.raw");
        let number = |at: usize| u64::from_le_bytes(d[at..at + 8].try_into().unwrap());
        let (state, slot, who): (Root, u64, u64) = (d[..32].try_into().unwrap(), number(32), number(40));
        let len = |at: usize| u16::from_le_bytes([d[at], d[at + 1]]) as usize * 32;
        let roots = |b: &[u8]| b.chunks(32).map(|c| c.try_into().unwrap()).collect::<Vec<Root>>();
        let (a, rest) = d[100..].split_at(len(96));
        let (b, signed) = rest.split_at(len(98));
        assert_eq!(judge(signed), None);
        // (what a beacon node brings, taken as `tend` takes it; and what it is asked)
        let ((tx, brought), (ask, wants)) = (std::sync::mpsc::channel(), std::sync::mpsc::sync_channel(8));
        (w.brought, w.ask) = (brought, ask);
        tx.send(Brought::Turns { slot, state, given: roots(a) }).unwrap();
        let ns = net.begins(slot + 1);
        w.tend(ns);
        assert_eq!(judge(signed), None, "the key is missing");
        tx.send(Brought::Keys { slot, state, who: vec![who], keys: vec![d[48..96].try_into().unwrap()], given: roots(b) }).unwrap();
        w.tend(ns);
        assert_eq!(judge(signed), Some(true));
        // a copy with a broken signature, heard first: the block is its proposer's when that one's own signature is heard
        let mut broken = signed.to_vec();
        broken[50] ^= 1;
        assert_eq!(judge(&broken), Some(false));
        // (and a copy that names a slot whose turn nobody knows is not let by for that)
        let far = [&signed[..100], &(slot + 100).to_le_bytes(), &signed[108..]].concat();
        assert_eq!((by(&far, ns), judge(&far)), (Some(false), None));
        let block = block::read(signed, false).unwrap();
        let (s, at) = (block.header.slot, net.begins(block.header.slot) + 2_000_000_000);
        w.heard(1, &broken, at);
        assert_eq!((w.count.blocks, w.count.made, w.rungs.lock().unwrap().proposed.is_none()), (1, [0, 1, 0], true));
        w.heard(1, signed, at + 5);
        w.heard(1, &broken, at + 6);
        assert_eq!((w.count.blocks, w.count.made, w.count.twice), (1, [1, 0, 0], 0));
        assert_eq!(w.rungs.lock().unwrap().proposed.as_ref().map(|p| (p.root, p.at)), Some((block.root, at + 5)));
        // only the copy heard, and the block voted for: the turns are as they were
        w.seen.clear();
        w.heard(1, &broken, at);
        w.voted(block.root, s, 400, at + 6_000_000_000, true);
        assert_eq!((w.seen[&(s, block.root)].made, judge(signed)), (Some(false), Some(true)));
        // a block of another validator, voted for: the chain left the state that the turns are of, and they are asked again
        let mut other = block.clone();
        (other.root, other.header.proposer) = ([7; 32], who + 1);
        w.block(other, at);
        assert_eq!(judge(signed), Some(true), "a block alone says nothing");
        w.voted([7; 32], s, 400, at + 6_000_000_000, true);
        assert_eq!((judge(signed), judge(&broken), w.proposers.knows(s / EPOCH)), (None, None, false));
        w.turns = true;
        w.tend(net.begins(s) + 11_000_000_000);
        assert!(wants.try_iter().any(|x| matches!(x, Want::Turns { slot, .. } if slot == s)), "asked again");
    }

    /// What a node answers is told by the node's host alone: what follows may be a key, and some say the path back.
    #[test]
    fn a_nodes_refusal_is_told_without_its_key() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for (mut s, status) in l.incoming().flatten().zip(["404 Not Found", "200 OK", "503 Service Unavailable"]) {
                let (mut b, mut req) = ([0u8; 1], Vec::new());
                while !req.ends_with(b"\r\n\r\n") {
                    s.read_exact(&mut b).unwrap();
                    req.push(b[0]);
                }
                let path = String::from_utf8(req).unwrap().split(' ').nth(1).unwrap().to_string();
                let _ = s.write_all(format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\nno {path}", path.len() + 3).as_bytes());
            }
        });
        let nodes = Nodes { all: vec![format!("http://{host}/0123456789abcdef")], proofs: None };
        let ask = || nodes.ask(0, "/eth/x", |_| Err::<(), _>("wrong".into())).unwrap_err();
        assert_eq!([ask(), ask()], [format!("http://{host}/..: 404 no ../eth/x"), format!("http://{host}/..: wrong")]);
        assert_eq!(json(&nodes.all[0], "/eth/x").unwrap_err(), format!("http://{host}/..: 503 no ../eth/x"));
    }

    /// A node that answers with a committee that is known, as well signed as any: another is asked the next time.
    #[test]
    fn a_node_that_says_an_old_committee_again_is_not_asked_for_ever() {
        let (net, root) = (Net::of(1).unwrap(), unhex(START).unwrap());
        let light = nodes().begin(net, &root, NOW).unwrap();
        let stale = serve(vec![("/eth/v1/beacon/light_client/updates?start_period=1945&count=1".into(), framed(data!("mainnet-update-1944.ssz")))]);
        let mut w = Watch::new(light, Nodes { all: vec![stale], proofs: None }, None, false);
        let t = Instant::now();
        while w.first[0] == 0 {
            assert!(t.elapsed() < Duration::from_secs(20));
            w.tend(net.begins(1945 * shard_beacon::PERIOD + 100));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(w.after[0].is_some_and(|t| t > Instant::now() + AGAIN / 2) && w.light.periods().max() == Some(1945));
    }
}
