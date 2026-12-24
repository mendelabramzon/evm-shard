//! Sessions from a list of candidates: most nodes of a network are full, so many are knocked at -- twelve at once at
//! the most, each node once in half a minute -- before one lets a stranger in.

use crate::args::Args;
use shard_p2p::nodes::Node;
use secp256k1::SecretKey;
use shard_net::{find, Fail, Peer};
use std::collections::{BTreeMap, HashSet, VecDeque};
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
fn remember(file: &str, enode: &str) {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut lines = vec![enode.to_string()];
    lines.extend(text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#') && *l != enode).take(REMEMBERED - 1).map(str::to_string));
    let new = format!("{file}.new");
    if std::fs::write(&new, lines.join("\n") + "\n").is_ok() {
        let _ = std::fs::rename(&new, file);
    }
}
/// The nodes that let this side in before are put at the front again this often, those not knocked at for this long.
const FAVOURED_EVERY: Duration = Duration::from_secs(15);
const FAVOURED_REST: Duration = Duration::from_secs(30);
/// How long a node that has let this side in is listened to before it is taken for a session.
const SETTLE: Duration = Duration::from_millis(700);
/// A node that let this side in, or said that it has no room, this soon is a near one: that is two or three ways there and back. As
/// many are remembered.
const NEAR: Duration = Duration::from_millis(250);
const NEAR_ONES: usize = 64;
/// Nodes put at the front at a time, and how many of these places are kept for favourites that are not near.
const FAVOURED: (usize, usize) = (8, 3);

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
    /// (`--peers FILE`).
    remember: Option<String>,
    /// `--known FILE`: the nodes the lists named, written after each walk and read at the start -- knocked at after
    /// the favourites, while the list is walked again (a walk takes seconds).
    known: Option<String>,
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
    /// snap offered); `--remember FILE` (the nodes that let this side in, written there for another time).
    pub fn new(a: &Args) -> Pool {
        let (tx, rx) = std::sync::mpsc::channel();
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
            tree: a.get("--tree").map(str::to_string),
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
        if let Some(file) = a.get("--known") {
            match std::fs::read_to_string(file) {
                Ok(text) => {
                    let n = p.add(find::from_text(&text));
                    eprintln!("pool: {file}: {n} nodes the lists named before");
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => eprintln!("pool: {file}: {e}"),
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
            self.seen = self.all.iter().map(|n| (n.key.serialize(), n.addr)).collect();
        }
        self.candidates.len() - before
    }

    /// The list walked on a thread of its own from now on, while the favourites are knocked at: its nodes are
    /// candidates as soon as they are had.
    pub fn walk_ahead(&mut self) {
        let Some(tree) = self.tree.clone() else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let stop = self.stop;
        let walk = move || {
            let _ = tx.send(find::from_tree(&tree, 400, &|| stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed))));
        };
        if std::thread::Builder::new().name("walk".into()).spawn(walk).is_ok() {
            self.ahead = Some(rx);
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
        let rested = |n: &Node| self.knocked.get(&n.key.serialize()).is_none_or(|t| t.elapsed() >= FAVOURED_REST);
        self.candidates = self.all.iter().filter(|n| rested(n)).cloned().collect();
        (self.walks, self.dry) = (0, 0);
    }

    /// The newest `KNOWN` nodes named, written to `--known` whole (then moved into place).
    fn write_known(&self) {
        let Some(file) = &self.known else { return };
        let from = self.all.len().saturating_sub(KNOWN);
        let text: String = self.all[from..].iter().map(|n| n.enode() + "\n").collect();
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
    /// kept for the next call.
    pub fn session(&mut self, good: &dyn Fn(&Peer) -> bool) -> Option<Peer> {
        loop {
            self.take_ahead(false);
            while let Ok(d) = self.rx.try_recv() {
                self.in_flight -= 1;
                if let Some(p) = self.judge(d, good) {
                    return Some(p);
                }
            }
            if self.stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed)) {
                return None;
            }
            let mut wait = self.in_flight > 0;
            if self.in_flight < AT_ONCE && self.dials < self.max_dials {
                self.favour();
                match self.candidates.pop_front() {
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
                    self.in_flight -= 1;
                    if let Some(p) = self.judge(d, good) {
                        return Some(p);
                    }
                }
            }
        }
    }

    /// The near nodes and the favourites again, at the front, every `FAVOURED_EVERY` -- those not waiting there already and not
    /// knocked at for `FAVOURED_REST`, eight at a time, of both those first whose last turn is the longest ago -- once eight other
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
            let rested = |n: &Node| self.knocked.get(&n.key.serialize()).is_none_or(|t| t.elapsed() >= FAVOURED_REST);
            let may = |n: &&Node| !waiting.contains(&n.key.serialize()) && rested(n);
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
        let dial = move |n: Node| {
            let began = Instant::now();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Peer::dial_with(&n, &key, &client, &eths, &snaps, network).and_then(|mut p| p.idle(SETTLE).map(|_| p)))).unwrap_or(Err(Fail::Protocol("the dial failed")));
            let _ = tx.send((n, r, Instant::now(), began));
        };
        let (n, dial_) = (node.clone(), dial.clone());
        if std::thread::Builder::new().name("dial".into()).spawn(move || dial_(n)).is_err() {
            dial(node);
        }
        self.in_flight += 1;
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
            // (one there is a session with already)
            Err(Fail::Disconnected(5)) => {}
            Err(_) => self.took(&node, None),
        }
        match r {
            Ok(mut p) if good(&p) => {
                // one that waited its turn: still there?
                if at.elapsed() >= STALE && p.idle(Duration::from_millis(50)).is_err() {
                    self.note("let in, gone while it waited");
                    return None;
                }
                self.note("session");
                if self.verbose {
                    eprintln!("pool: {} {} eth/{} snap/{}", p.addr, p.client, p.eth, p.snap);
                }
                if let Some(file) = &self.remember {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn node(n: u8) -> Node {
        let key = secp256k1::PublicKey::from_secret_key(shard_p2p::ecies::secp(), &SecretKey::from_slice(&[n; 32]).unwrap());
        Node { key, addr: std::net::SocketAddrV4::new(std::net::Ipv4Addr::new(9, 9, 9, n), 30303), udp: 30303 }
    }

    #[test]
    fn near_nodes_are_knocked_at_again_first_then_those_that_let_this_side_in_before() {
        let mut p = Pool::new(&Args::of("run --tree one.example".split_whitespace().map(str::to_string)));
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
    fn every_near_node_and_every_favourite_has_its_turn() {
        let mut p = Pool::new(&Args::of("run --tree one.example".split_whitespace().map(str::to_string)));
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
}
