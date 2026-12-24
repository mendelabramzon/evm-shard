//! The nodes of one chain, where many chains share one discovery.
//!
//! Ethereum, Polygon, BSC and some dozens more speak the same discv4, and the nodes of each have nodes of all the others in
//! their tables: a walk from Polygon's names nine strangers for one of its own. What tells them apart is a node's record
//! (EIP-868): under `eth` it has the fork id of its chain (EIP-2124), and it has an entry `snap` if it serves pieces of the
//! state. So whoever is named is greeted and asked for its record, and only the nodes of the chain that serve state are
//! handed on.
//!
//! A node gives its record only to whom it has pinged and had an answer from. Nobody is asked for it more than twice, and no
//! more than a packet goes out in [`PACE`].

use shard_base::rlp;
use shard_p2p::discv4::{self, decode, ENR_RESPONSE, NEIGHBORS, PING, PONG};
use shard_p2p::ecies::{new_key, pub64, random};
use shard_p2p::nodes::{self, Node};
use secp256k1::SecretKey;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

pub const PACE: Duration = Duration::from_millis(4);
/// A packet of this side's is good for this long (seconds).
const EXPIRY: u64 = 20;
/// After its pong a node is asked for its record once its own ping was answered; if none comes, after this long.
const BOND_WAIT: Duration = Duration::from_millis(400);
/// A record that has not come is asked for once more, after this long.
const AGAIN: Duration = Duration::from_millis(1500);
/// While more names than this wait for their turn, nobody is asked for others.
const NAMES: usize = 300;
/// One node is asked for others this many times at the most, this long apart.
const ASKS: u8 = 4;
const APART: Duration = Duration::from_secs(1);
/// Names taken in one walk, at the most.
const MOST: usize = 30_000;

type Id = [u8; 64];

/// What a walk did: nodes named to it, those that answered, the records it was given, and the chain's own among them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Roamed {
    pub named: u32,
    pub answered: u32,
    pub records: u32,
    pub found: u32,
}

struct Met {
    node: Node,
    ping: [u8; 32],
    ponged: bool,
    /// The last request for its record, and how many there were; and whether the record came.
    asked: [u8; 32],
    asks: u8,
    told: bool,
    /// How often it was asked for others, and when last.
    finds: u8,
    found_at: Option<Instant>,
}

/// What a record says of a node: its chain's fork id, whether it serves state, its port for connections.
fn read_record(raw: &[u8]) -> Option<(Option<[u8; 4]>, bool, Option<u16>)> {
    let (list, _) = rlp::item(raw)?;
    let mut f = list.list.then_some(list.body)?;
    rlp::take(&mut f)?; // its signature (the packet it came in is signed with the same key)
    rlp::take(&mut f)?; // its number
    let (mut fork, mut snap, mut tcp) = (None, false, None);
    while !f.is_empty() {
        let (k, v) = (rlp::take(&mut f)?.bytes()?, rlp::take(&mut f)?);
        match k {
            // `[[hash, next] ..]`
            b"eth" if v.list => fork = rlp::item(v.body).filter(|(id, _)| id.list).and_then(|(id, _)| rlp::item(id.body)?.0.bytes()?.try_into().ok()),
            b"snap" => snap = true,
            b"tcp" => tcp = v.uint().and_then(|p| u16::try_from(p).ok()).filter(|p| *p != 0),
            _ => {}
        }
    }
    Some((fork, snap, tcp))
}

/// A walk from `boot` (whose addresses are taken as given), for `time` at the most or until `stop` says so: `each` is handed
/// every node whose record names one of `forks` and that serves state, until it says that it wants no more.
pub fn walk(boot: &[Node], forks: &[[u8; 4]], time: Duration, stop: &dyn Fn() -> bool, each: &mut dyn FnMut(Node) -> bool) -> std::io::Result<Roamed> {
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))?;
    walk_on(&sock, &new_key(), boot, forks, time, nodes::dialable, stop, each)
}

#[allow(clippy::too_many_arguments)]
fn walk_on(sock: &UdpSocket, key: &SecretKey, boot: &[Node], forks: &[[u8; 4]], time: Duration, ok: fn(&SocketAddrV4) -> bool, stop: &dyn Fn() -> bool, each: &mut dyn FnMut(Node) -> bool) -> std::io::Result<Roamed> {
    sock.set_read_timeout(Some(Duration::from_millis(2)))?;
    let me = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, sock.local_addr()?.port());
    let now_secs = || shard_base::now_ns() / 1_000_000_000;
    let mut met: HashMap<Id, Met> = HashMap::new();
    let mut to_ping: VecDeque<Node> = boot.iter().cloned().collect();
    let mut named: HashSet<Id> = boot.iter().map(|n| pub64(&n.key)).collect();
    // when each node's record is to be asked for; those who can be asked for others, the chain's own first
    let mut due: BinaryHeap<Reverse<(Instant, Id)>> = BinaryHeap::new();
    let mut helpers: VecDeque<Id> = VecDeque::new();
    let (until, mut next_send, mut w, mut buf) = (Instant::now() + time, Instant::now(), Roamed::default(), [0u8; discv4::MAX_PACKET]);
    w.named = named.len() as u32;
    while Instant::now() < until && !stop() {
        match sock.recv_from(&mut buf) {
            Ok((n, SocketAddr::V4(src))) => {
                let Some(p) = decode(&buf[..n]) else { continue };
                let (id, now) = (pub64(&p.from), now_secs());
                if p.ty == PING {
                    // answered, whoever it is: it is how a node learns that we are where we say
                    if discv4::read_ping(&p.data).is_some_and(|e| e >= now) {
                        let _ = sock.send_to(&discv4::pong(key, &src, &p.hash, now + EXPIRY), src);
                        if met.get(&id).is_some_and(|m| m.ponged && m.asks == 0) {
                            due.push(Reverse((Instant::now(), id)));
                        }
                    }
                    continue;
                }
                let Some(m) = met.get_mut(&id).filter(|m| m.node.addr.ip() == src.ip()) else { continue };
                match p.ty {
                    PONG if !m.ponged && discv4::read_pong(&p.data).is_some_and(|(h, e)| h == m.ping && e >= now) => {
                        m.ponged = true;
                        w.answered += 1;
                        due.push(Reverse((Instant::now() + BOND_WAIT, id)));
                    }
                    ENR_RESPONSE if !m.told => {
                        let Some((_, raw)) = discv4::read_enr_response(&p.data).filter(|(h, _)| m.asks > 0 && *h == m.asked) else { continue };
                        m.told = true;
                        w.records += 1;
                        let Some((fork, snap, tcp)) = read_record(raw) else { continue };
                        let ours = fork.is_some_and(|f| forks.contains(&f));
                        if ours { helpers.push_front(id) } else { helpers.push_back(id) }
                        let at = SocketAddrV4::new(*src.ip(), tcp.unwrap_or(m.node.addr.port()));
                        if ours && snap && ok(&at) {
                            w.found += 1;
                            if !each(Node { key: p.from, addr: at, udp: src.port() }) {
                                break;
                            }
                        }
                    }
                    NEIGHBORS if m.found_at.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) => {
                        let Some((found, _)) = discv4::read_neighbors(&p.data).filter(|(_, e)| *e >= now) else { continue };
                        for n in found {
                            if n.addr.port() != 0 && ok(&n.addr) && ok(&SocketAddrV4::new(*n.addr.ip(), n.udp)) && named.len() < MOST && named.insert(pub64(&n.key)) {
                                w.named += 1;
                                to_ping.push_back(n);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(_) => {}
            // (an ICMP "port unreachable" from an earlier send comes back as an error of this read)
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset | ErrorKind::Interrupted) => {}
            Err(e) => return Err(e),
        }
        let now = Instant::now();
        if now < next_send {
            continue;
        }
        next_send = now + PACE;
        // one packet: a record that is due, else others asked for if few names wait, else the next one named is greeted
        if due.peek().is_some_and(|Reverse((t, _))| *t <= now) {
            let Reverse((_, id)) = due.pop().unwrap();
            if let Some(m) = met.get_mut(&id).filter(|m| !m.told && m.asks < 2) {
                let packet = discv4::enr_request(key, now_secs() + EXPIRY);
                m.asked = packet[..32].try_into().unwrap();
                m.asks += 1;
                let _ = sock.send_to(&packet, SocketAddrV4::new(*m.node.addr.ip(), m.node.udp));
                due.push(Reverse((now + AGAIN, id)));
            }
        } else if let Some(id) = (to_ping.len() < NAMES).then(|| helpers.iter().position(|h| met[h].found_at.is_none_or(|t| t.elapsed() >= APART))).flatten().and_then(|i| helpers.remove(i)) {
            let (m, mut target) = (met.get_mut(&id).unwrap(), [0u8; 64]);
            random(&mut target);
            (m.finds, m.found_at) = (m.finds + 1, Some(now));
            let _ = sock.send_to(&discv4::find_node(key, &target, now_secs() + EXPIRY), SocketAddrV4::new(*m.node.addr.ip(), m.node.udp));
            if m.finds < ASKS {
                helpers.push_back(id);
            }
        } else if let Some(node) = to_ping.pop_front() {
            let to = SocketAddrV4::new(*node.addr.ip(), node.udp);
            let packet = discv4::ping(key, &me, &to, node.addr.port(), now_secs() + EXPIRY);
            if sock.send_to(&packet, to).is_ok() {
                met.insert(pub64(&node.key), Met { node, ping: packet[..32].try_into().unwrap(), ponged: false, asked: [0; 32], asks: 0, told: false, finds: 0, found_at: None });
            }
        }
    }
    Ok(w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use secp256k1::PublicKey;
    use shard_p2p::ecies::secp;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    const OURS: [u8; 4] = [0xf9, 0x7d, 0xd2, 0x3d];

    /// A node's record: of a chain by its fork id, serving state or not, its port.
    fn record(fork: Option<[u8; 4]>, snap: bool, tcp: u16) -> Vec<u8> {
        let (mut items, mut out) = (Vec::new(), Vec::new());
        rlp::put_bytes(&[7; 64], &mut items);
        rlp::put_num(5, &mut items);
        if let Some(f) = fork {
            let (mut id, mut ids, mut all) = (Vec::new(), Vec::new(), Vec::new());
            rlp::put_bytes(&f, &mut id);
            rlp::put_num(0, &mut id);
            rlp::put_list(&id, &mut ids);
            rlp::put_list(&ids, &mut all);
            rlp::put_bytes(b"eth", &mut items);
            items.extend(all);
        }
        if snap {
            rlp::put_bytes(b"snap", &mut items);
            rlp::put_list(&[], &mut items);
        }
        rlp::put_bytes(b"tcp", &mut items);
        rlp::put_num(tcp as u64, &mut items);
        rlp::put_list(&items, &mut out);
        out
    }

    /// A node that behaves: it gives its record and its neighbours only to one that has answered its own ping.
    fn node(record: Vec<u8>, knows: Vec<Node>, stop: &'static AtomicBool) -> (Node, std::thread::JoinHandle<u32>) {
        let (sock, key) = (UdpSocket::bind("127.0.0.1:0").unwrap(), new_key());
        let SocketAddr::V4(at) = sock.local_addr().unwrap() else { panic!() };
        sock.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let me = Node { key: PublicKey::from_secret_key(secp(), &key), addr: at, udp: at.port() };
        let run = move || {
            let (mut buf, mut bonded, mut records, later) = ([0u8; 1280], HashSet::new(), 0, shard_base::now_ns() / 1_000_000_000 + 60);
            while !stop.load(Relaxed) {
                let Ok((n, SocketAddr::V4(src))) = sock.recv_from(&mut buf) else { continue };
                let p = decode(&buf[..n]).unwrap();
                let say = |b: Vec<u8>| sock.send_to(&b, src).unwrap();
                match p.ty {
                    PING => {
                        say(discv4::pong(&key, &src, &p.hash, later));
                        say(discv4::ping(&key, &at, &src, 0, later));
                    }
                    PONG => {
                        bonded.insert(src);
                    }
                    discv4::ENR_REQUEST if bonded.contains(&src) => {
                        records += 1;
                        say(discv4::enr_response(&key, &p.hash, &record));
                    }
                    discv4::FIND_NODE if bonded.contains(&src) => {
                        say(discv4::neighbors(&key, &knows, later));
                    }
                    _ => {}
                }
            }
            records
        };
        (me, std::thread::spawn(run))
    }

    #[test]
    fn of_all_who_are_named_only_the_chains_own_that_serve_state_are_handed_on() {
        let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        let far: Vec<_> = [(Some(OURS), true, 4001), (Some([1, 2, 3, 4]), true, 4002), (Some(OURS), false, 4003), (None, true, 4004), (Some(OURS), true, 4005)].map(|(f, s, p)| node(record(f, s, p), Vec::new(), stop)).into_iter().collect();
        // a node of another chain begins, and knows the others: it is asked for them all the same
        let (boot, t) = node(record(Some([9; 4]), true, 4000), far.iter().map(|(n, _)| n.clone()).collect(), stop);
        let mut got = Vec::new();
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let w = walk_on(&sock, &new_key(), &[boot], &[OURS], Duration::from_secs(3), |_| true, &|| false, &mut |n| {
            got.push((n.key, n.addr.port()));
            true
        })
        .unwrap();
        stop.store(true, Relaxed);
        got.sort_by_key(|g| g.1);
        // (the port for connections is the one the record has)
        assert_eq!(got, [(far[0].0.key, 4001), (far[4].0.key, 4005)]);
        assert_eq!((w.named, w.answered, w.records, w.found), (6, 6, 6, 2));
        assert_eq!(t.join().unwrap(), 1);
        assert!(far.into_iter().all(|(_, t)| t.join().unwrap() == 1), "each was asked for its record once");
    }

    #[test]
    fn a_record_says_the_chain_and_what_is_cut_says_nothing() {
        let r = record(Some(OURS), true, 30303);
        assert_eq!(read_record(&r), Some((Some(OURS), true, Some(30303))));
        assert_eq!(read_record(&record(None, false, 1)), Some((None, false, Some(1))));
        assert!((0..r.len()).all(|n| read_record(&r[..n]).is_none()));
    }
}
