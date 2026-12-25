//! Sessions from a list of candidates: most nodes of a network are full, so many are knocked at -- twelve at once at
//! the most, each node once in half a minute -- before one lets a stranger in.

use crate::args::Args;
use crate::chains::{self, Chain};
use shard_p2p::nodes::Node;
use secp256k1::SecretKey;
use shard_net::{find, roam, Fail, Peer};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Between the starts of two dials.
const DIAL_EVERY: Duration = Duration::from_millis(60);
/// Dials under way together, at the most (go-ethereum's own dialer runs sixteen).
const AT_ONCE: usize = 12;
/// A session that waited this long for its turn is asked whether it is still there.
const STALE: Duration = Duration::from_secs(5);
/// The nodes `--remember` keeps, the newest first.
const REMEMBERED: usize = 32;
/// The nodes `--known` keeps of those the lists named, the newest.
const KNOWN: usize = 3000;

/// A dial's node, its end, when it ended, and when it began.
type Dialled = (Node, Result<Peer, Fail>, Instant, Instant);

/// `enode` put first in `file`, which keeps the newest `REMEMBERED` (written whole, then moved into place).
pub fn remember(file: &str, enode: &str) {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut lines = vec![enode.to_string()];
    lines.extend(text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#') && *l != enode).take(REMEMBERED - 1).map(str::to_string));
    let new = format!("{file}.new");
    if std::fs::write(&new, lines.join("\n") + "\n").is_ok() {
        let _ = std::fs::rename(&new, file);
    }
}
/// The nodes that let this side in before are put at the front again this often, those not knocked at for a while
/// ([`Chain::rest`]).
const FAVOURED_EVERY: Duration = Duration::from_secs(15);
/// A walk that asks everybody named which chain it is on begins from so many nodes at the most, and again no sooner than this.
const ROAM_FROM: usize = 400;
const ROAM_AGAIN: Duration = Duration::from_secs(120);
/// While a session is looked for, the discovery is walked again after so long, and every node is a candidate again that was let be
/// for one bad word (it did not answer, it was behind): the full ones, which are knocked at all the while, are not the whole network.
const ANEW: Duration = Duration::from_secs(30 * 60);
/// Nodes met in the discovery that are remembered, the newest: anybody can name more, without end.
const MET: usize = 10_000;
/// How long a node that has let this side in is listened to before it is taken for a session.
const SETTLE: Duration = Duration::from_millis(700);
/// A node that let this side in, or said that it has no room, this soon is a near one: that is two or three ways there and back. As
/// many are remembered.
const NEAR: Duration = Duration::from_millis(250);
const NEAR_ONES: usize = 64;
/// Nodes put at the front at a time, and how many of these places are kept for favourites that are not near.
const FAVOURED: (usize, usize) = (8, 3);
/// One that let this side in when nobody was looked for any more is kept for so long, and then left: it has room for others.
const SPARE: Duration = Duration::from_secs(5);
const SPARED: &str = "let in when nobody was looked for any more";

/// What is asked of a node that let this side in before it is taken for a session, on the thread that dialled it: why it is
/// not wanted, or nothing.
pub type Greet = std::sync::Arc<dyn Fn(&mut Peer, &Node) -> Result<(), &'static str> + Send + Sync>;

pub struct Pool {
    key: SecretKey,
    client: String,
    /// The versions of `eth` offered (`--eth 68,69,70,71`: a relay speaks no announcement of 72).
    eths: Vec<u64>,
    snaps: Vec<u64>,
    network: Option<u64>,
    chain: &'static Chain,
    /// The fork ids its nodes have: where there are any, the discovery is walked for more of them.
    forks: Vec<[u8; 4]>,
    greet: Option<Greet>,
    /// Where such a walk begins, besides the list; how long it takes; the one under way, and when it began.
    seeds: Vec<Node>,
    roam_for: Duration,
    roam: Option<std::sync::mpsc::Receiver<Node>>,
    roamed: Option<Instant>,
    /// The nodes it met. They come after all others, and are not written to `--known` if there is a list: most of those that answer
    /// the discovery on Polygon are not to be reached, or never say their Status (of 220, 193 and 21; of the list's 304 every
    /// twelfth lets a stranger in: 2026-12-24).
    met: Vec<Node>,
    /// Those of all the nodes known that were not to be reached when they were last knocked at.
    gone: HashSet<[u8; 33]>,
    /// Nodes that had no room, and since when: there (where the list is as short as that) they are knocked at again after the
    /// chain's `rest`, by turns with those not tried yet.
    full: VecDeque<(Instant, Node)>,
    full_next: bool,
    /// The nodes there is a session with, for as long as there is: they are not knocked at. And whether a session is looked for:
    /// the first that lets this side in takes it ([`its_turn`]). (Both only where the nodes are known by their fork id.)
    with: Vec<([u8; 33], std::sync::Weak<()>)>,
    wanted: Arc<AtomicBool>,
    tree: Option<String>,
    candidates: VecDeque<Node>,
    /// Every node ever named, in the order learned: knocked at again when the lists have no more.
    all: Vec<Node>,
    /// The nodes of `--peers` (those that let this side in before): knocked at first, and again every minute while
    /// a session is looked for -- a node that had no room a moment ago is the likeliest to have it soon.
    favourites: Vec<Node>,
    favoured: Instant,
    /// The near nodes, the nearest first, whether they let this side in or had no room: they too are put at the front again. What
    /// a session is worth is how soon it answers, and near nodes are few and mostly full: one asked once is missed.
    near: Vec<(Duration, Node)>,
    /// When each node was last knocked at.
    knocked: std::collections::HashMap<[u8; 33], Instant>,
    /// Nodes other than favourites knocked at since the favourites were last put at the front.
    others: u32,
    /// Set: no more is dialled once it is.
    stop: Option<&'static std::sync::atomic::AtomicBool>,
    /// Every node named, by its key: where it was last named.
    seen: std::collections::HashMap<[u8; 33], std::net::SocketAddrV4>,
    walks: u32,
    /// Walks in a row that named no node not seen before.
    dry: u32,
    /// `--remember FILE`: the nodes that let this side in are written there, to be knocked at first another time
    /// (`--peers FILE`). (Where they are asked something first, `greet`, that is for whoever asks: to let this side in proves nothing.)
    remember: Option<String>,
    /// `--known FILE`: the nodes the lists named, written after each walk (where there is no list, those met in the discovery that can
    /// be reached: written when a session was found, or is no more looked for) and read at the start -- knocked at after the
    /// favourites, while the list is walked again (a walk takes seconds).
    known: Option<String>,
    /// How many nodes met were known when those were last written.
    written: usize,
    last_dial: Instant,
    max_dials: u32,
    pub dials: u32,
    /// How the dials ended, by kind.
    pub ends: BTreeMap<String, u32>,
    pub verbose: bool,
    /// How the first dials ended (said with the first session).
    pub first_ends: Vec<String>,
    /// The list's first walk, under way on a thread of its own.
    ahead: Option<std::sync::mpsc::Receiver<std::io::Result<Vec<Node>>>>,
    /// Dials under way, and where they end.
    in_flight: usize,
    tx: std::sync::mpsc::Sender<Dialled>,
    rx: std::sync::mpsc::Receiver<Dialled>,
}

impl Pool {
    /// `--network N` (1: Ethereum mainnet, unless said). `--tree NAME` (a DNS node list), `--peers FILE` (enode URLs,
    /// node records: knocked at first; a file not there yet is none), `--bootnodes
    /// FILE` (a discv4 walk from them, `--walk` seconds); `--network N`; `--dials N`; `--snap 1,2` (the versions of
    /// snap offered); `--remember FILE` (the nodes that let this side in, written there for another time). What a chain's
    /// own entry says of where its nodes are found ([`crate::chains`]) counts where the command line says nothing.
    pub fn new(a: &Args) -> Pool {
        let (tx, rx) = std::sync::mpsc::channel();
        let chain = chains::of(a.num("--network", 1));
        let forks = chain.fork_ids(a);
        let mut p = Pool {
            in_flight: 0,
            first_ends: Vec::new(),
            ahead: None,
            tx,
            rx,
            key: shard_p2p::ecies::new_key(),
            client: format!("evm-shard/{}", env!("CARGO_PKG_VERSION")),
            eths: a.get("--eth").map_or(shard_net::peer::ETH_VERSIONS.to_vec(), |v| v.split(',').filter_map(|x| x.parse().ok()).collect()),
            snaps: a.get("--snap").unwrap_or("1,2").split(',').filter_map(|v| v.parse().ok()).collect(),
            network: Some(a.num("--network", 1)),
            chain,
            seeds: chain.seeds.iter().filter_map(|s| shard_p2p::nodes::from_enode(s)).collect(),
            roam_for: Duration::from_secs(a.num("--walk", chain.walk.as_secs())),
            roam: None,
            roamed: None,
            met: Vec::new(),
            gone: HashSet::new(),
            full: VecDeque::new(),
            full_next: false,
            with: Vec::new(),
            wanted: Arc::default(),
            tree: a.get("--tree").map(str::to_string).or(if a.has("--bootnodes") { None } else { chain.tree.map(str::to_string) }),
            candidates: VecDeque::new(),
            all: Vec::new(),
            favourites: Vec::new(),
            favoured: Instant::now(),
            near: Vec::new(),
            knocked: std::collections::HashMap::new(),
            others: 0,
            stop: None,
            seen: std::collections::HashMap::new(),
            walks: 0,
            dry: 0,
            remember: a.get("--remember").map(str::to_string),
            known: a.get("--known").map(str::to_string),
            written: 0,
            last_dial: Instant::now() - DIAL_EVERY,
            max_dials: a.num("--dials", 400) as u32,
            dials: 0,
            ends: BTreeMap::new(),
            verbose: a.has("--verbose"),
            forks,
            greet: None,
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
        if let Some(file) = a.get("--known") {
            match std::fs::read_to_string(file) {
                Ok(text) => {
                    let n = p.add(find::from_text(&text));
                    eprintln!("pool: {file}: {n} nodes that were named before");
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => eprintln!("pool: {file}: {e}"),
            }
        }
        // a chain without a DNS list: its network walked by discv4 from its bootnodes, for --walk seconds (where the chain's
        // nodes are known by their fork id, beside everything else, once the first is looked for: `walk_ahead`)
        if let Some(file) = a.get("--bootnodes") {
            let text = std::fs::read_to_string(file).unwrap_or_else(|e| crate::die(&format!("{file}: {e}")));
            let (boot, mut found) = (find::from_text(&text), Vec::new());
            if !p.forks.is_empty() {
                p.seeds.extend(boot);
                return p;
            }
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
        if p.tree.is_none() && p.candidates.is_empty() && p.seeds.is_empty() {
            crate::die("no candidates: --tree NAME (a DNS node list), --peers FILE (enode URLs) or --bootnodes FILE (a discv4 walk)");
        }
        p
    }

    fn add(&mut self, nodes: Vec<Node>) -> usize {
        let before = self.candidates.len();
        for n in nodes {
            // a node named again at another address (it moved): the newer address is the one knocked at
            match self.seen.insert(n.key.serialize(), n.addr) {
                None => {
                    self.all.push(n.clone());
                    self.candidates.push_back(n);
                }
                Some(was) if was != n.addr => {
                    if let Some(old) = self.all.iter_mut().find(|x| x.key == n.key) {
                        *old = n.clone();
                    }
                    self.candidates.retain(|x| x.key != n.key);
                    self.candidates.push_back(n);
                }
                Some(_) => {}
            }
        }
        // what is remembered of the nodes named: the newest twenty thousand
        if self.all.len() > 20_000 {
            let cut = self.all.len() - 10_000;
            self.all.drain(..cut);
            self.seen = self.all.iter().chain(&self.met).map(|n| (n.key.serialize(), n.addr)).collect();
            self.gone.retain(|key| self.seen.contains_key(key));
        }
        self.candidates.len() - before
    }

    /// The list walked on a thread of its own from now on, while the favourites are knocked at: its nodes are
    /// candidates as soon as they are had. Then, where the chain's nodes are known by their fork id, the discovery: each
    /// node of the chain that it names is a candidate as it is met.
    pub fn walk_ahead(&mut self) {
        let (tree, forks) = (self.tree.clone(), self.forks.clone());
        if tree.is_none() && forks.is_empty() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (met, ours) = std::sync::mpsc::channel();
        let (stop, time, verbose) = (self.stop, self.roam_for, self.verbose);
        // (those that were alive the last time are as good to begin from as the list's)
        let mut from: Vec<Node> = self.seeds.iter().chain(&self.favourites).chain(self.all.iter().rev()).take(ROAM_FROM).cloned().collect();
        let (listed, roams) = (tree.is_some(), !forks.is_empty());
        let walk = move || {
            let stopped = || stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed));
            if let Some(tree) = &tree {
                let named = find::from_tree(tree, 400, &stopped);
                from.extend(named.iter().flatten().cloned());
                let _ = tx.send(named);
            }
            if !forks.is_empty() && !stopped() {
                match roam::walk(&from, &forks, time, &stopped, &mut |n| met.send(n).is_ok()) {
                    Ok(w) if verbose => eprintln!("pool: a walk from {} nodes: {} named, {} answered, {} gave a record, {} of this chain", from.len(), w.named, w.answered, w.records, w.found),
                    Ok(_) => {}
                    Err(e) => eprintln!("pool: the discovery: {e}"),
                }
            }
        };
        if std::thread::Builder::new().name("walk".into()).spawn(walk).is_ok() {
            self.ahead = listed.then_some(rx);
            (self.roam, self.roamed) = if roams { (Some(ours), Some(Instant::now())) } else { (None, None) };
        }
    }

    /// The nodes of the chain met since the last time are candidates now, the last ones. False: the walk has ended.
    fn take_met(&mut self, wait: Duration) -> bool {
        use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
        let Some(rx) = self.roam.take() else { return false };
        if self.met.len() > 2 * MET {
            for n in self.met.drain(..self.met.len() - MET) {
                self.seen.remove(&n.key.serialize());
                self.gone.remove(&n.key.serialize());
            }
        }
        let mut got = rx.recv_timeout(wait).map_err(|e| if e == RecvTimeoutError::Timeout { TryRecvError::Empty } else { TryRecvError::Disconnected });
        loop {
            match got {
                Ok(n) => {
                    if self.seen.insert(n.key.serialize(), n.addr).is_none() {
                        self.met.push(n.clone());
                        self.candidates.push_back(n);
                    }
                }
                Err(TryRecvError::Empty) => {
                    self.roam = Some(rx);
                    return true;
                }
                Err(TryRecvError::Disconnected) => return false,
            }
            got = rx.try_recv();
        }
    }

    /// The walk under way, if it ended (`wait`: once it ends): whether it named nodes not seen before.
    fn take_ahead(&mut self, wait: bool) -> bool {
        let Some(rx) = &self.ahead else { return false };
        let got = match if wait { rx.recv().map_err(|_| std::sync::mpsc::TryRecvError::Disconnected) } else { rx.try_recv() } {
            Ok(r) => r,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.ahead = None;
                return false;
            }
        };
        self.ahead = None;
        self.walks += 1;
        match got {
            Ok(nodes) => {
                let n = self.add(nodes);
                if n > 0 {
                    self.dry = 0;
                    self.write_known();
                } else {
                    self.dry += 1;
                }
                n > 0
            }
            Err(e) => {
                eprintln!("pool: {}: {e}", self.tree.as_deref().unwrap_or(""));
                false
            }
        }
    }

    /// Whether the list has nothing more to name (or there is none).
    fn walked_out(&self) -> bool {
        self.tree.is_none() || self.walks >= 40 || self.dry >= 4
    }

    /// Another walk of the list: more candidates, if it has any this side has not seen.
    fn more(&mut self) -> bool {
        if self.ahead.is_some() && self.take_ahead(true) {
            return true;
        }
        // where the discovery is walked, that is where more come from (the list was read whole at its beginning)
        if !self.forks.is_empty() {
            if self.take_met(Duration::from_millis(500)) || !self.candidates.is_empty() {
                return true;
            }
            if !self.full.is_empty() {
                std::thread::sleep(Duration::from_millis(200));
                return true;
            }
            let again = self.roamed.is_none_or(|t| t.elapsed() >= ROAM_AGAIN);
            if again {
                self.walk_ahead();
            }
            return again && self.roam.is_some();
        }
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
                        self.write_known();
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

    /// Every node that lets this side in is asked so from now on.
    pub fn greet_by(&mut self, greet: Greet) {
        self.greet = Some(greet);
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

    /// The versions of snap offered from here on, whatever the command line said.
    pub fn snaps(&mut self, snaps: &[u64]) {
        self.snaps = snaps.to_vec();
    }

    /// Every node named (and not knocked at in the last half minute) is a candidate again, and the lists may be walked
    /// anew.
    pub fn again(&mut self) {
        self.candidates = self.all.iter().chain(&self.met).filter(|n| self.rested(n)).cloned().collect();
        (self.walks, self.dry) = (0, 0);
    }

    /// Whether it is time for the discovery again ([`ANEW`]): then everybody known is a candidate again too.
    fn anew(&mut self) -> bool {
        let due = !self.forks.is_empty() && self.roam.is_none() && self.ahead.is_none() && self.roamed.is_some_and(|t| t.elapsed() >= ANEW);
        if due {
            self.again();
        }
        due
    }

    /// Whether a node may be knocked at: not for a while, and there is no session with it.
    fn rested(&self, n: &Node) -> bool {
        let key = n.key.serialize();
        self.knocked.get(&key).is_none_or(|t| t.elapsed() >= self.chain.rest) && !self.with.iter().any(|(k, live)| *k == key && live.strong_count() > 0)
    }

    /// The node to knock at next.
    fn next(&mut self) -> Option<Node> {
        if self.forks.is_empty() {
            return self.candidates.pop_front();
        }
        loop {
            let rested = self.full.front().is_some_and(|(t, _)| t.elapsed() >= self.chain.rest);
            self.full_next = rested && !self.full_next;
            let n = if self.full_next || (rested && self.candidates.is_empty()) { self.full.pop_front().map(|(_, n)| n) } else { self.candidates.pop_front() }?;
            // (one may wait in both)
            if self.rested(&n) {
                return Some(n);
            }
        }
    }

    /// The newest `KNOWN` nodes named, written to `--known` whole (then moved into place).
    fn write_known(&self) {
        let Some(file) = &self.known else { return };
        let met = if self.tree.is_none() { &self.met[..] } else { &[] };
        let all: Vec<&Node> = self.all.iter().chain(met).filter(|n| self.tree.is_some() || !self.gone.contains(&n.key.serialize())).collect();
        let text: String = all[all.len().saturating_sub(KNOWN)..].iter().map(|n| n.enode() + "\n").collect();
        let new = format!("{file}.new");
        if std::fs::write(&new, text).is_ok() {
            let _ = std::fs::rename(&new, file);
        }
    }

    fn favourite(&self, n: &Node) -> bool {
        self.favourites.iter().chain(self.near.iter().map(|x| &x.1)).any(|f| f.key == n.key)
    }

    /// How long a dial of `node` took that let this side in or said that there is no room: None where it did neither.
    fn took(&mut self, node: &Node, took: Option<Duration>) {
        self.near.retain(|x| x.1.key != node.key);
        if let Some(t) = took.filter(|t| *t < NEAR) {
            self.near.insert(self.near.partition_point(|x| x.0 <= t), (t, node.clone()));
            self.near.truncate(NEAR_ONES);
        }
    }

    fn note(&mut self, kind: &str) {
        *self.ends.entry(kind.to_string()).or_default() += 1;
    }

    /// The next session with a node for which `good` holds. `None`: the candidates or the dials are used up. Up to
    /// `AT_ONCE` nodes are knocked at together; one that lets this side in while another session was already given is
    /// kept for the next call (where the nodes are known by their fork id: for [`SPARE`], and then left).
    pub fn session(&mut self, good: &dyn Fn(&Peer) -> bool) -> Option<Peer> {
        self.wanted.store(true, Relaxed);
        let got = self.seek(good);
        self.wanted.store(false, Relaxed);
        // (nobody looks at what the walk brings until another is wanted, which may be never)
        self.take_met(Duration::ZERO);
        if self.tree.is_none() && self.met.len() != self.written {
            self.written = self.met.len();
            self.write_known();
        }
        got
    }

    fn seek(&mut self, good: &dyn Fn(&Peer) -> bool) -> Option<Peer> {
        let mut said = Instant::now();
        loop {
            if self.verbose && said.elapsed() >= Duration::from_secs(10) {
                said = Instant::now();
                eprintln!("pool: {}; {} nodes known, {} to be knocked at", self.said(), self.all.len(), self.candidates.len());
            }
            self.take_ahead(false);
            self.take_met(Duration::ZERO);
            if self.anew() {
                self.walk_ahead();
            }
            while let Ok(d) = self.rx.try_recv() {
                if let Some(p) = self.came(d, good) {
                    return Some(p);
                }
            }
            if self.stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed)) {
                return None;
            }
            let mut wait = self.in_flight > 0;
            if self.in_flight < AT_ONCE && self.dials < self.max_dials {
                self.favour();
                match self.next() {
                    Some(node) => {
                        self.knock(node);
                        wait = self.in_flight >= AT_ONCE;
                    }
                    None if self.in_flight == 0 => {
                        if !self.more() {
                            return None;
                        }
                        continue;
                    }
                    None => {}
                }
            } else if self.in_flight == 0 {
                return None;
            }
            if wait {
                if let Ok(d) = self.rx.recv_timeout(Duration::from_millis(100)) {
                    if let Some(p) = self.came(d, good) {
                        return Some(p);
                    }
                }
            }
        }
    }

    /// The near nodes and the favourites again, at the front, every `FAVOURED_EVERY` -- those not waiting there already and not
    /// knocked at for the chain's `rest`, eight at a time, of both those first whose last turn is the longest ago -- once eight other
    /// nodes had their turns (or none waits, and the list has no more to name: until then an empty queue has the list walked). A node
    /// that let this side in before is the likeliest to have room again soon.
    fn favour(&mut self) {
        if self.favourites.is_empty() && self.near.is_empty() {
            return;
        }
        if self.favoured.elapsed() >= FAVOURED_EVERY && (self.others >= 8 || (self.walked_out() && self.ahead.is_none() && self.candidates.iter().all(|n| self.favourite(n)))) {
            self.others = 0;
            self.favoured = Instant::now();
            let waiting: HashSet<[u8; 33]> = self.candidates.iter().map(|n| n.key.serialize()).collect();
            let may = |n: &&Node| !waiting.contains(&n.key.serialize()) && self.rested(n);
            let mut near: Vec<&Node> = self.near.iter().map(|x| &x.1).filter(may).collect();
            let mut far: Vec<&Node> = self.favourites.iter().filter(|n| !self.near.iter().any(|x| x.1.key == n.key)).filter(may).collect();
            let last = |n: &&Node| self.knocked.get(&n.key.serialize()).copied();
            (near.sort_by_key(last), far.sort_by_key(last));
            near.truncate(FAVOURED.0 - far.len().min(FAVOURED.1));
            far.truncate(FAVOURED.0 - near.len());
            let again: Vec<Node> = near.into_iter().chain(far).cloned().collect();
            for n in again.into_iter().rev() {
                self.candidates.push_front(n);
            }
        }
    }

    /// A dial begun, on a thread of its own (on this one if there is none): its end comes back by `rx`.
    fn knock(&mut self, node: Node) {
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
        let (key, client, eths, snaps, network, tx) = (self.key, self.client.clone(), self.eths.clone(), self.snaps.clone(), self.network, self.tx.clone());
        let (greet, wanted) = (self.greet.clone(), (!self.forks.is_empty()).then(|| self.wanted.clone()));
        let dial = move |n: Node| {
            let began = Instant::now();
            let settled = |mut p: Peer| {
                p.idle(SETTLE)?;
                if let Err(why) = greet.as_ref().map_or(Ok(()), |g| g(&mut p, &n)) {
                    p.leave();
                    return Err(Fail::Protocol(why));
                }
                if let Some(w) = &wanted {
                    if !its_turn(w, SPARE, &mut || p.idle(Duration::from_millis(20)))? {
                        p.leave();
                        return Err(Fail::Protocol(SPARED));
                    }
                }
                Ok(p)
            };
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Peer::dial_with(&n, &key, &client, &eths, &snaps, network).and_then(settled))).unwrap_or(Err(Fail::Protocol("the dial failed")));
            let _ = tx.send((n, r, Instant::now(), began));
        };
        let (n, dial_) = (node.clone(), dial.clone());
        if std::thread::Builder::new().name("dial".into()).spawn(move || dial_(n)).is_err() {
            dial(node);
        }
        self.in_flight += 1;
    }

    /// A dial that ended, while a session is looked for.
    fn came(&mut self, d: Dialled, good: &dyn Fn(&Peer) -> bool) -> Option<Peer> {
        self.in_flight -= 1;
        let let_in = d.1.is_ok();
        let got = self.judge(d, good);
        // (it took the place of the one looked for, and is not that one: the next may)
        if let_in && got.is_none() {
            self.wanted.store(true, Relaxed);
        }
        got
    }

    /// What a dial came to: a session if it is one `good` takes.
    fn judge(&mut self, (node, r, at, began): Dialled, good: &dyn Fn(&Peer) -> bool) -> Option<Peer> {
        // the first dials, as they ended: where a session is slow to come, they say why
        if self.first_ends.len() < 16 {
            let kind = match &r {
                Ok(p) if good(p) => "session".to_string(),
                Ok(_) => "let in".to_string(),
                Err(Fail::Disconnected(4)) => "full".to_string(),
                Err(f) => format!("{f:?}").chars().take(24).collect(),
            };
            self.first_ends.push(format!("{} {kind} {:.1}s", node.addr.ip(), at.duration_since(began).as_secs_f64()));
        }
        let all = at.duration_since(began);
        match &r {
            Ok(_) => self.took(&node, Some(all.saturating_sub(SETTLE))),
            Err(Fail::Disconnected(4)) => self.took(&node, Some(all)),
            Err(Fail::Protocol(SPARED)) => self.took(&node, Some(all.saturating_sub(SETTLE + SPARE))),
            // (one there is a session with already)
            Err(Fail::Disconnected(5)) => {}
            Err(_) => self.took(&node, None),
        }
        if self.tree.is_none() {
            let key = node.key.serialize();
            // (one that is known no more may still wait its turn to be knocked at)
            if matches!(r, Err(Fail::Io(_) | Fail::Timeout)) && self.seen.contains_key(&key) { self.gone.insert(key) } else { self.gone.remove(&key) };
        }
        match r {
            Ok(mut p) if good(&p) => {
                // one that waited its turn: still there?
                if at.elapsed() >= STALE && p.idle(Duration::from_millis(50)).is_err() {
                    self.note("let in, gone while it waited");
                    return None;
                }
                self.note("session");
                self.with.retain(|(_, live)| live.strong_count() > 0);
                self.with.push((node.key.serialize(), std::sync::Arc::downgrade(&p.live)));
                if self.verbose {
                    eprintln!("pool: {} {} eth/{} snap/{}", p.addr, p.client, p.eth, p.snap);
                }
                if let Some(file) = self.remember.as_ref().filter(|_| self.greet.is_none()) {
                    remember(file, &node.enode());
                }
                Some(p)
            }
            Ok(p) => {
                self.note(if p.snap == 0 { "let in, no snap" } else { "let in, not what was wanted" });
                p.leave();
                None
            }
            Err(f) => {
                // (one that had room and was not needed is knocked at again like one that had none)
                if (f == Fail::Disconnected(4) || f == Fail::Protocol(SPARED)) && !self.forks.is_empty() {
                    self.full.push_back((at, node));
                }
                let kind = match &f {
                    Fail::Disconnected(4) => "full".to_string(),
                    Fail::Disconnected(r) => format!("left: {}", shard_p2p::wire::reason(*r)),
                    Fail::Io(_) | Fail::Timeout => "not reached".to_string(),
                    Fail::Handshake(_) => "handshake".to_string(),
                    Fail::OtherNetwork(_) => "another network".to_string(),
                    Fail::NoEth => "no eth".to_string(),
                    Fail::Protocol(why) if self.greet.is_some() => why.to_string(),
                    Fail::Protocol(_) | Fail::Large => "protocol".to_string(),
                };
                self.note(&kind);
                None
            }
        }
    }

    /// How the dials ended, in one line.
    pub fn said(&self) -> String {
        let parts: Vec<String> = self.ends.iter().map(|(k, n)| format!("{k} {n}")).collect();
        format!("{} dials: {}", self.dials, parts.join(", "))
    }
}

/// Whether a node that let this side in is taken for the session that is looked for: only one is, and of several that do so at the same
/// moment the others are kept (`idle`, again and again) for `spare`, in case another is wanted. Nobody would else read what they send, nor
/// answer them, until that time comes: they would hold a place, and be gone or far behind by then.
fn its_turn(wanted: &AtomicBool, spare: Duration, idle: &mut dyn FnMut() -> Result<(), Fail>) -> Result<bool, Fail> {
    let since = Instant::now();
    while !wanted.swap(false, Relaxed) {
        if since.elapsed() > spare {
            return Ok(false);
        }
        idle()?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(words: &str) -> Pool {
        Pool::new(&Args::of(("run ".to_string() + words).split_whitespace().map(str::to_string)))
    }

    fn node(n: u8) -> Node {
        let key = secp256k1::PublicKey::from_secret_key(shard_p2p::ecies::secp(), &SecretKey::from_slice(&[n; 32]).unwrap());
        Node { key, addr: std::net::SocketAddrV4::new(std::net::Ipv4Addr::new(9, 9, 9, n), 30303), udp: 30303 }
    }

    #[test]
    fn near_nodes_are_knocked_at_again_first_then_those_that_let_this_side_in_before() {
        let mut p = pool("--tree one.example");
        let ms = |n| Some(Duration::from_millis(n));
        let long_ago = Instant::now().checked_sub(Duration::from_secs(40)).unwrap();
        p.favourites = vec![node(1), node(2)];
        p.took(&node(3), ms(60));
        p.took(&node(2), ms(5));
        p.took(&node(4), ms(20));
        p.took(&node(5), ms(900));
        p.took(&node(6), ms(10));
        // (one that wants nothing of this side any more, one that moved away, one knocked at a moment ago)
        p.took(&node(6), None);
        p.took(&node(7), ms(15));
        p.took(&node(7), ms(700));
        p.took(&node(8), ms(1));
        p.knocked.insert(node(8).key.serialize(), Instant::now());
        p.candidates = [node(20), node(21)].into();
        (p.favoured, p.others) = (long_ago, 8);
        p.favour();
        let order: Vec<u8> = p.candidates.iter().map(|n| n.addr.ip().octets()[3]).collect();
        assert_eq!(order, [2, 4, 3, 1, 20, 21]);
        assert!(p.favourite(&node(4)) && !p.favourite(&node(5)));
    }

    #[test]
    fn where_nodes_come_from_is_the_command_lines_word_or_else_the_chains_own() {
        let p = pool("--network 137");
        assert!(p.tree.as_deref().is_some_and(|t| t.ends_with("pos.polygon-peers.io")) && p.forks == [[0xf9, 0x7d, 0xd2, 0x3d]]);
        let p = pool("--network 137 --tree one.example --fork-id 0x01020304");
        assert_eq!((p.tree.as_deref(), p.forks), (Some("one.example"), vec![[1, 2, 3, 4]]));
        // Ethereum: what the command line says and nothing else
        let p = pool("--tree one.example");
        assert_eq!((p.tree.as_deref(), p.forks.len(), p.chain.rest), (Some("one.example"), 0, Duration::from_secs(30)));
    }

    #[test]
    fn a_node_that_was_full_is_knocked_at_again_after_its_rest_by_turns_with_new_ones() {
        let long_ago = Instant::now().checked_sub(Duration::from_secs(50)).unwrap();
        let mut p = pool("--network 137");
        p.add((1..=3).map(node).collect());
        p.full = [(long_ago, node(8)), (long_ago, node(9)), (Instant::now(), node(10))].into();
        // (named by the lists again and knocked at a moment ago: not now)
        p.candidates.push_back(node(10));
        p.knocked.insert(node(10).key.serialize(), Instant::now());
        let order: Vec<u8> = std::iter::from_fn(|| p.next()).map(|n| n.addr.ip().octets()[3]).collect();
        assert_eq!(order, [8, 1, 9, 2, 3]);
        assert_eq!(p.full.len(), 1);
        // nor is one there is a session with, for as long as there is
        let live = std::sync::Arc::new(());
        p.with.push((node(1).key.serialize(), std::sync::Arc::downgrade(&live)));
        p.candidates.push_back(node(1));
        assert!(p.next().is_none());
        drop(live);
        p.candidates.push_back(node(1));
        assert_eq!(p.next(), Some(node(1)));
        // on Ethereum a full node waits for the next round, as ever
        let mut p = pool("--tree one.example");
        p.add((1..=2).map(node).collect());
        p.full.push_back((long_ago, node(8)));
        assert_eq!(std::iter::from_fn(|| p.next()).map(|n| n.addr.ip().octets()[3]).collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn of_several_nodes_that_let_this_side_in_at_once_one_is_taken_and_the_others_wait_a_while_for_the_next_search() {
        static STOP: AtomicBool = AtomicBool::new(true);
        let (looked_for, spare) = (Arc::new(AtomicBool::new(false)), Duration::from_millis(400));
        let let_in = |n: usize| -> Vec<std::thread::JoinHandle<Result<bool, Fail>>> {
            let dial = |_| {
                let w = looked_for.clone();
                let idle = || {
                    std::thread::sleep(Duration::from_millis(2));
                    Ok(())
                };
                std::thread::spawn(move || its_turn(&w, spare, &mut { idle }))
            };
            (0..n).map(dial).collect()
        };
        let taken = |all: Vec<std::thread::JoinHandle<Result<bool, Fail>>>| all.into_iter().map(|t| t.join().unwrap().unwrap()).filter(|t| *t).count();
        // one search is on while three let this side in; a moment later there is another one
        looked_for.store(true, Relaxed);
        let three = let_in(3);
        std::thread::sleep(spare / 4);
        assert!(!looked_for.load(Relaxed), "the first has it");
        looked_for.store(true, Relaxed);
        assert_eq!(taken(three), 2);
        // nobody is looked for: they leave when their time is over; and one that ends meanwhile says so
        let t0 = Instant::now();
        assert_eq!(taken(let_in(2)), 0);
        assert!(t0.elapsed() >= spare);
        assert_eq!(its_turn(&looked_for, spare, &mut || Err(Fail::Disconnected(4))), Err(Fail::Disconnected(4)));
        // a search that is over looks for nobody
        let mut p = pool("--network 56");
        p.stop_on(&STOP);
        assert!(p.session(&|_| true).is_none() && !p.wanted.load(Relaxed));
    }

    #[test]
    fn nodes_met_in_the_discovery_come_last_and_are_not_written_down() {
        let mut p = pool("--network 137");
        let (tx, rx) = std::sync::mpsc::channel();
        p.roam = Some(rx);
        tx.send(node(5)).unwrap();
        tx.send(node(1)).unwrap();
        p.add(vec![node(1)]);
        assert!(p.take_met(Duration::ZERO), "the walk goes on");
        p.add(vec![node(2)]);
        assert_eq!((p.all.len(), p.met.len()), (2, 1));
        drop(tx);
        assert!(!p.take_met(Duration::ZERO), "it has ended");
        p.again();
        assert_eq!(p.candidates.iter().map(|n| n.addr.ip().octets()[3]).collect::<Vec<_>>(), [1, 2, 5]);
    }

    #[test]
    fn every_near_node_and_every_favourite_has_its_turn() {
        let mut p = pool("--tree one.example");
        (1..=24).for_each(|n| p.took(&node(n), Some(Duration::from_millis(n as u64))));
        p.favourites = (41..=50).map(node).collect();
        let mut turns: BTreeMap<u8, u32> = BTreeMap::new();
        // ten minutes, in steps of fifteen seconds
        for _ in 0..40 {
            p.knocked.values_mut().for_each(|t| *t = t.checked_sub(FAVOURED_EVERY).unwrap());
            (p.favoured, p.others) = (Instant::now().checked_sub(FAVOURED_EVERY).unwrap(), 8);
            p.favour();
            let round: Vec<Node> = p.candidates.drain(..).collect();
            assert_eq!(round.len(), FAVOURED.0);
            for n in round {
                *turns.entry(n.addr.ip().octets()[3]).or_default() += 1;
                p.knocked.insert(n.key.serialize(), Instant::now());
            }
        }
        assert!(turns.len() == 34 && turns.values().all(|n| (8..=12).contains(n)), "{turns:?}");
        // where one of the two has nobody, the other has all the places
        p.favourites.clear();
        p.knocked.clear();
        (p.favoured, p.others) = (Instant::now().checked_sub(FAVOURED_EVERY).unwrap(), 8);
        p.favour();
        assert_eq!(p.candidates.iter().map(|n| n.addr.ip().octets()[3]).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn a_near_node_that_had_room_when_nobody_was_looked_for_any_more_is_not_forgotten() {
        let mut p = pool("--network 56");
        let now = Instant::now();
        let began = now.checked_sub(SETTLE + SPARE + Duration::from_millis(80)).unwrap();
        assert!(p.judge((node(3), Err(Fail::Protocol(SPARED)), now, began), &|_| true).is_none());
        assert_eq!((p.near.first().map(|x| &x.1), p.full.front().map(|x| &x.1)), (Some(&node(3)), Some(&node(3))));
        // one that was not wanted for what it is, is
        assert!(p.judge((node(3), Err(Fail::Protocol("its head is old")), now, began), &|_| true).is_none());
        assert!(p.near.is_empty());
    }

    #[test]
    fn where_there_is_no_list_the_nodes_met_that_can_be_reached_are_written_down_for_another_time() {
        static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        let file = std::env::temp_dir().join(format!("evm-shard-known-{}", std::process::id())).to_string_lossy().into_owned();
        let ends = |p: &mut Pool, n: u8, f: Fail| {
            let now = Instant::now();
            assert!(p.judge((node(n), Err(f), now, now), &|_| true).is_none());
        };
        let mut p = pool(&format!("--network 56 --known {file}"));
        assert!(p.tree.is_none() && p.seeds.len() == 6 && p.roam_for == Duration::from_secs(180));
        let (tx, rx) = std::sync::mpsc::channel();
        p.roam = Some(rx);
        (1..=4).for_each(|n| tx.send(node(n)).unwrap());
        assert!(p.take_met(Duration::ZERO) && !std::path::Path::new(&file).exists());
        // one is full, one does not answer; one did not and does now; the last was not knocked at yet
        ends(&mut p, 1, Fail::Disconnected(4));
        ends(&mut p, 2, Fail::Timeout);
        ends(&mut p, 3, Fail::Io("refused".into()));
        ends(&mut p, 3, Fail::Disconnected(4));
        // no session is looked for any more (the program ends), while the discovery is still walked
        p.stop_on(&STOP);
        assert!(p.session(&|_| true).is_none() && p.roam.is_some());
        let kept = find::from_text(&std::fs::read_to_string(&file).unwrap());
        // they are what the next run begins with
        let again = pool(&format!("--network 56 --known {file}"));
        std::fs::remove_file(&file).unwrap();
        assert_eq!((kept, again.candidates.into_iter().collect::<Vec<_>>()), (vec![node(1), node(3), node(4)], vec![node(1), node(3), node(4)]));
    }

    #[test]
    fn the_discovery_is_walked_again_however_many_are_full_and_who_did_not_answer_once_is_asked_again() {
        let ago = |t: Duration| Instant::now().checked_sub(t).unwrap();
        let mut p = pool("--network 137");
        p.add(vec![node(1), node(2)]);
        p.met.push(node(5));
        p.candidates.clear();
        // (they had their turns long ago, all but one)
        for (n, t) in [(1, ANEW), (2, Duration::from_secs(1)), (5, ANEW), (8, ANEW)] {
            p.knocked.insert(node(n).key.serialize(), ago(t));
        }
        p.full.push_back((ago(ANEW), node(8)));
        p.roamed = Some(ago(ANEW / 2));
        assert!(!p.anew() && p.candidates.is_empty());
        p.roamed = Some(ago(ANEW));
        assert!(p.anew());
        assert_eq!(p.candidates.iter().map(|n| n.addr.ip().octets()[3]).collect::<Vec<_>>(), [1, 5]);
        // not while one is under way, nor where nobody is known by a fork id
        let (_tx, rx) = std::sync::mpsc::channel();
        p.roam = Some(rx);
        assert!(!p.anew());
        let mut p = pool("--tree one.example");
        p.roamed = Some(ago(ANEW));
        assert!(!p.anew());
    }

    #[test]
    fn of_the_nodes_the_discovery_names_the_newest_are_remembered_and_no_more() {
        let mut p = pool("--network 137");
        let (tx, rx) = std::sync::mpsc::channel();
        p.roam = Some(rx);
        p.add(vec![node(1)]);
        // (a point of the curve takes a while: the same nodes named under other keys as this side counts them)
        let some: Vec<Node> = (2..=250).map(node).collect();
        p.met = (0..2 * MET + 1).map(|i| some[i % some.len()].clone()).collect();
        let (first, last) = (node(251), node(252));
        p.met[0] = first.clone();
        p.met[2 * MET] = last.clone();
        p.seen.extend([&first, &last].map(|n| (n.key.serialize(), n.addr)));
        // (neither was to be reached; where there is no list that is remembered too)
        p.tree = None;
        let no_answer = |p: &mut Pool, n: &Node| {
            let now = Instant::now();
            assert!(p.judge((n.clone(), Err(Fail::Timeout), now, now), &|_| true).is_none());
        };
        for n in [&first, &last] {
            no_answer(&mut p, n);
        }
        assert_eq!(p.gone.len(), 2);
        assert!(p.take_met(Duration::ZERO));
        assert_eq!((p.met.len(), p.met.last()), (MET, Some(&last)));
        let known = |p: &Pool, n: &Node| p.seen.contains_key(&n.key.serialize());
        assert!(!known(&p, &first) && known(&p, &last) && known(&p, &node(1)));
        // what is remembered of a node goes with it, and does not come back if it is knocked at once more
        let gone = |p: &Pool| p.gone.iter().copied().collect::<Vec<_>>();
        assert_eq!(gone(&p), [last.key.serialize()]);
        no_answer(&mut p, &first);
        assert_eq!(gone(&p), [last.key.serialize()]);
        // it is new when it is named again
        tx.send(first.clone()).unwrap();
        p.take_met(Duration::ZERO);
        assert_eq!((p.met.len(), p.candidates.back()), (MET + 1, Some(&first)));
    }
}
