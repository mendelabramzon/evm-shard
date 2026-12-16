//! Sessions, one at a time, from a list of candidates: most nodes of a network are full, so many are knocked at --
//! politely, no more than a few a second -- before one lets a stranger in.

use crate::args::Args;
use shard_p2p::nodes::Node;
use secp256k1::SecretKey;
use shard_net::{find, Fail, Peer};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

const DIAL_EVERY: Duration = Duration::from_millis(350);
/// The nodes that let this side in before are put at the front again this often, those not knocked at for this long.
const FAVOURED_EVERY: Duration = Duration::from_secs(15);
const FAVOURED_REST: Duration = Duration::from_secs(30);
/// How long a node that has let this side in is listened to before it is taken for a session.
const SETTLE: Duration = Duration::from_millis(700);

pub struct Pool {
    key: SecretKey,
    client: String,
    /// The versions of `eth` offered (`--eth 68,69,70,71`: a relay speaks no announcement of 72).
    eths: Vec<u64>,
    snaps: Vec<u64>,
    network: Option<u64>,
    tree: Option<String>,
    candidates: VecDeque<Node>,
    /// Every node ever named, in the order learned: knocked at again when the lists have no more.
    all: Vec<Node>,
    /// The nodes of `--peers` (those that let this side in before): knocked at first, and again every minute while
    /// a session is looked for -- a node that had no room a moment ago is the likeliest to have it soon.
    favourites: Vec<Node>,
    favoured: Instant,
    /// When each node was last knocked at.
    knocked: std::collections::HashMap<[u8; 33], Instant>,
    /// Nodes other than favourites knocked at since the favourites were last put at the front.
    others: u32,
    /// Set: no more is dialled once it is.
    stop: Option<&'static std::sync::atomic::AtomicBool>,
    seen: HashSet<[u8; 33]>,
    walks: u32,
    /// Walks in a row that named no node not seen before.
    dry: u32,
    /// `--remember FILE`: the nodes that let this side in are written there, to be knocked at first another time
    /// (`--peers FILE`).
    remember: Option<String>,
    last_dial: Instant,
    max_dials: u32,
    pub dials: u32,
    /// How the dials ended, by kind.
    pub ends: BTreeMap<String, u32>,
    pub verbose: bool,
}

impl Pool {
    /// `--network N` (1: Ethereum mainnet, unless said). `--tree NAME` (a DNS node list), `--peers FILE` (enode URLs,
    /// node records: knocked at first; a file not there yet is none), `--bootnodes
    /// FILE` (a discv4 walk from them, `--walk` seconds); `--network N`; `--dials N`; `--snap 1,2` (the versions of
    /// snap offered); `--remember FILE` (the nodes that let this side in, written there for another time).
    pub fn new(a: &Args) -> Pool {
        let mut p = Pool {
            key: shard_p2p::ecies::new_key(),
            client: format!("evm-shard/{}", env!("CARGO_PKG_VERSION")),
            eths: a.get("--eth").map_or(shard_net::peer::ETH_VERSIONS.to_vec(), |v| v.split(',').filter_map(|x| x.parse().ok()).collect()),
            snaps: a.get("--snap").unwrap_or("1,2").split(',').filter_map(|v| v.parse().ok()).collect(),
            network: Some(a.num("--network", 1)),
            tree: a.get("--tree").map(str::to_string),
            candidates: VecDeque::new(),
            all: Vec::new(),
            favourites: Vec::new(),
            favoured: Instant::now(),
            knocked: std::collections::HashMap::new(),
            others: 0,
            stop: None,
            seen: HashSet::new(),
            walks: 0,
            dry: 0,
            remember: a.get("--remember").map(str::to_string),
            last_dial: Instant::now() - DIAL_EVERY,
            max_dials: a.num("--dials", 400) as u32,
            dials: 0,
            ends: BTreeMap::new(),
            verbose: a.has("--verbose"),
        };
        if let Some(file) = a.get("--peers") {
            match std::fs::read_to_string(file) {
                Ok(text) => {
                    p.favourites = find::from_text(&text);
                    p.add(p.favourites.clone());
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => eprintln!("pool: {file}: none yet"),
                Err(e) => crate::die(&format!("{file}: {e}")),
            }
        }
        // a chain without a DNS list (BSC, Polygon): its network walked by discv4 from its bootnodes, for --walk seconds
        if let Some(file) = a.get("--bootnodes") {
            let text = std::fs::read_to_string(file).unwrap_or_else(|e| crate::die(&format!("{file}: {e}")));
            let (boot, mut found) = (find::from_text(&text), Vec::new());
            let walked = shard_p2p::discv4::walk(&p.key, &boot, a.num("--walk", 25), 4000, 600, &mut |n| {
                found.push(n.clone());
                true
            });
            match walked {
                Ok(w) => eprintln!("pool: {} bootnodes walked: {} of {} pinged answered, {} nodes named", boot.len(), w.answered, w.pinged, found.len()),
                Err(e) => eprintln!("pool: the walk from {file}: {e}"),
            }
            let found: Vec<_> = found.into_iter().filter(|n| shard_p2p::nodes::dialable(&n.addr)).collect();
            p.add(found);
        }
        if p.tree.is_none() && p.candidates.is_empty() {
            crate::die("no candidates: --tree NAME (a DNS node list), --peers FILE (enode URLs) or --bootnodes FILE (a discv4 walk)");
        }
        p
    }

    fn add(&mut self, nodes: Vec<Node>) -> usize {
        let before = self.candidates.len();
        for n in nodes {
            if self.seen.insert(n.key.serialize()) {
                self.all.push(n.clone());
                self.candidates.push_back(n);
            }
        }
        // what is remembered of the nodes named: the newest twenty thousand
        if self.all.len() > 20_000 {
            let cut = self.all.len() - 10_000;
            self.all.drain(..cut);
            self.seen = self.all.iter().map(|n| n.key.serialize()).collect();
        }
        self.candidates.len() - before
    }

    /// Another walk of the list: more candidates, if it has any this side has not seen.
    fn more(&mut self) -> bool {
        let Some(tree) = self.tree.clone() else { return false };
        // a walk takes its way through the list at random: one that names nobody new is not yet the list's end
        while self.walks < 40 && self.dry < 4 {
            self.walks += 1;
            let stop = self.stop;
        match find::from_tree(&tree, 400, &|| stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed))) {
                Ok(nodes) => {
                    let n = self.add(nodes);
                    if self.verbose {
                        eprintln!("pool: walk {} of {tree}: {n} new candidates", self.walks);
                    }
                    if n > 0 {
                        self.dry = 0;
                        return true;
                    }
                    self.dry += 1;
                }
                Err(e) => {
                    eprintln!("pool: {tree}: {e}");
                    return false;
                }
            }
        }
        false
    }

    /// No limit to the dials: a node that runs for days knocks for days (as politely as ever).
    pub fn unbounded(&mut self) {
        self.max_dials = u32::MAX;
    }

    /// No more is dialled once `stop` is set.
    pub fn stop_on(&mut self, stop: &'static std::sync::atomic::AtomicBool) {
        self.stop = Some(stop);
    }

    /// The versions of `eth` and `snap` offered, where the command line does not say (`--eth`, `--snap`).
    pub fn offer(&mut self, a: &Args, eths: &[u64], snaps: &[u64]) {
        if !a.has("--eth") {
            self.eths = eths.to_vec();
        }
        if !a.has("--snap") {
            self.snaps = snaps.to_vec();
        }
    }

    /// Every node named (and not knocked at in the last half minute) is a candidate again, and the lists may be walked
    /// anew.
    pub fn again(&mut self) {
        let rested = |n: &Node| self.knocked.get(&n.key.serialize()).is_none_or(|t| t.elapsed() >= FAVOURED_REST);
        self.candidates = self.all.iter().filter(|n| rested(n)).cloned().collect();
        (self.walks, self.dry) = (0, 0);
    }

    fn favourite(&self, n: &Node) -> bool {
        self.favourites.iter().any(|f| f.key == n.key)
    }

    fn note(&mut self, kind: &str) {
        *self.ends.entry(kind.to_string()).or_default() += 1;
    }

    /// The next session with a node for which `good` holds. `None`: the candidates or the dials are used up.
    pub fn session(&mut self, good: &dyn Fn(&Peer) -> bool) -> Option<Peer> {
        loop {
            if self.dials >= self.max_dials {
                return None;
            }
            if self.stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed)) {
                return None;
            }
            // the favourites again, at the front, every quarter minute -- those not waiting there already and not knocked
            // at in the last half minute, eight at a time: a node that let this side in before is the likeliest to have
            // room again soon, and whatever else waits still has its turns between
            if self.favoured.elapsed() >= FAVOURED_EVERY && !self.favourites.is_empty() && (self.others >= 8 || self.candidates.iter().all(|n| self.favourite(n))) {
                self.others = 0;
                self.favoured = Instant::now();
                let waiting: HashSet<[u8; 33]> = self.candidates.iter().map(|n| n.key.serialize()).collect();
                let rested = |n: &Node| self.knocked.get(&n.key.serialize()).is_none_or(|t| t.elapsed() >= FAVOURED_REST);
                let again: Vec<Node> = self.favourites.iter().filter(|n| !waiting.contains(&n.key.serialize()) && rested(n)).take(8).cloned().collect();
                for n in again.into_iter().rev() {
                    self.candidates.push_front(n);
                }
            }
            let Some(node) = self.candidates.pop_front() else {
                if !self.more() {
                    return None;
                }
                continue;
            };
            let since = self.last_dial.elapsed();
            if since < DIAL_EVERY {
                std::thread::sleep(DIAL_EVERY - since);
            }
            (self.last_dial, self.dials) = (Instant::now(), self.dials + 1);
            if !self.favourite(&node) {
                self.others += 1;
            }
            self.knocked.insert(node.key.serialize(), Instant::now());
            if self.knocked.len() > 20_000 {
                self.knocked.retain(|_, t| t.elapsed() < Duration::from_secs(120));
            }
            // a node that greets and then finds it has no room says so within a moment: that is a full node, not a session
            let dialled = Peer::dial_with(&node, &self.key, &self.client, &self.eths, &self.snaps, self.network).and_then(|mut p| p.idle(SETTLE).map(|_| p));
            match dialled {
                Ok(p) if good(&p) => {
                    self.note("session");
                    if self.verbose {
                        eprintln!("pool: {} {} eth/{} snap/{}", p.addr, p.client, p.eth, p.snap);
                    }
                    if let Some(file) = &self.remember {
                        use std::io::Write;
                        let line = format!("{}\n", node.enode());
                        let known = std::fs::read_to_string(file).is_ok_and(|t| t.contains(line.trim_end()));
                        if !known {
                            let _ = std::fs::OpenOptions::new().create(true).append(true).open(file).and_then(|mut f| f.write_all(line.as_bytes()));
                        }
                    }
                    return Some(p);
                }
                Ok(p) => {
                    self.note(if p.snap == 0 { "let in, no snap" } else { "let in, not what was wanted" });
                    p.leave();
                }
                Err(f) => {
                    let kind = match &f {
                        Fail::Disconnected(4) => "full".to_string(),
                        Fail::Disconnected(r) => format!("left: {}", shard_p2p::wire::reason(*r)),
                        Fail::Io(_) | Fail::Timeout => "not reached".to_string(),
                        Fail::Handshake(_) => "handshake".to_string(),
                        Fail::OtherNetwork(_) => "another network".to_string(),
                        Fail::NoEth => "no eth".to_string(),
                        Fail::Protocol(_) => "protocol".to_string(),
                    };
                    self.note(&kind);
                }
            }
        }
    }

    /// How the dials ended, in one line.
    pub fn said(&self) -> String {
        let parts: Vec<String> = self.ends.iter().map(|(k, n)| format!("{k} {n}")).collect();
        format!("{} dials: {}", self.dials, parts.join(", "))
    }
}
