//! Nodes of the network made up for tests: each at an address of this machine, speaking the real protocol (RLPx, `eth`,
//! `snap`) about a chain whose states are tries of our own ([`World`]). They answer as clients do -- a range is cut as Geth
//! cuts it -- a round trip late, lie or hold back when told to, and remember what they were asked and what transactions they
//! were given.

use crate::chain::{self, Block};
use crate::crew::Crew;
use crate::far::testing::World;
use crate::gloas::ordered_root;
use crate::run::Held;
use crate::watch::Watched;
use secp256k1::{PublicKey, SecretKey};
use shard_base::keccak::keccak256;
use shard_base::rlp;
use shard_net::peer::Lookout;
use shard_net::{snap, Peer};
use shard_p2p::ecies::{new_key, random, secp};
use shard_p2p::frame::Frames;
use shard_p2p::handshake::{make_ack, read_auth, secrets, size_of};
use shard_p2p::wire::{self, Origin};
use shard_state::Account;
use shard_trie::{Trie, EMPTY_ROOT};
use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

type Address = [u8; 20];
type Word = [u8; 32];

/// This process may have more files open from now on. The servers of tests live as long as it does, and each holds two files: the second is that of the
/// next to connect, taken before there is one. With some four hundred servers none was left for the last of the tests of the 1,024 that are usual.
pub fn many_files() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 {
            l.rlim_cur = l.rlim_cur.max(l.rlim_max.min(1 << 14));
            libc::setrlimit(libc::RLIMIT_NOFILE, &l);
        }
    });
}

/// A block, and the state after it.
pub struct Made {
    pub b: Block,
    pub world: World,
    /// Its transactions, each as its hash is taken of it.
    txs: Vec<Vec<u8>>,
    state: Trie,
    /// By the hash of the account.
    storage: HashMap<Word, Trie>,
}

/// The chain the nodes have, the newest block last.
#[derive(Default)]
pub struct Chain {
    pub blocks: Vec<Made>,
    codes: HashMap<Word, Vec<u8>>,
    /// By the hash of the block.
    lists: HashMap<Word, Vec<u8>>,
    /// Each block is of the moment it is made at, or of so many seconds before.
    pub late: u64,
}

/// A header of Ethereum's: of Osaka's fields, or (`list`: what its access list hashes to) of Amsterdam's.
fn header((number, time): (u64, u64), parent: &Word, (root, txs): (&Word, &Word), excess: u64, list: Option<Word>) -> Vec<u8> {
    let (mut f, mut out, z) = (Vec::new(), Vec::new(), [0u8; 256]);
    rlp::put_bytes(parent, &mut f);
    rlp::put_bytes(&z[..32], &mut f);
    rlp::put_bytes(&[0xcb; 20], &mut f);
    rlp::put_bytes(root, &mut f);
    rlp::put_bytes(txs, &mut f);
    rlp::put_bytes(&z[..32], &mut f);
    rlp::put_bytes(&z, &mut f);
    for n in [0, number, 60_000_000, 21_000, time] {
        rlp::put_num(n, &mut f);
    }
    rlp::put_bytes(b"made up", &mut f);
    rlp::put_bytes(&[number as u8; 32], &mut f);
    rlp::put_bytes(&z[..8], &mut f);
    rlp::put_num(20_000_000, &mut f);
    rlp::put_bytes(&z[..32], &mut f);
    rlp::put_num(0, &mut f);
    rlp::put_num(excess, &mut f);
    rlp::put_bytes(&z[..32], &mut f);
    rlp::put_bytes(&z[..32], &mut f);
    if let Some(h) = list {
        rlp::put_bytes(&h, &mut f);
        rlp::put_num(number * 2, &mut f);
    }
    rlp::put_list(&f, &mut out);
    out
}

impl Chain {
    /// The next block (the first is number 1000), whose state is `w`; `list`: its access list, where it is one of Amsterdam's.
    pub fn add(&mut self, w: &World, list: Option<&[u8]>) -> Block {
        self.add_with(w, list, &[])
    }

    /// The same, with these transactions. (The state after it is as it is said to be: nothing is run.)
    pub fn add_with(&mut self, w: &World, list: Option<&[u8]>, txs: &[Vec<u8>]) -> Block {
        let (number, parent) = self.blocks.last().map_or((1000, [9; 32]), |m| (m.b.number + 1, m.b.hash));
        let (mut state, mut storage) = (w.state(), HashMap::new());
        for (a, (_, _, code)) in &w.contracts {
            let mut t = w.storage(a);
            t.root();
            storage.insert(keccak256(a), t);
            self.codes.insert(keccak256(code), code.clone());
        }
        let of_txs = if txs.is_empty() { EMPTY_ROOT } else { ordered_root(txs.iter().map(|t| &t[..])).unwrap() };
        let time = shard_base::now_ns() / 1_000_000_000 - self.late;
        let raw = header((number, time), &parent, (&state.root(), &of_txs), w.excess.unwrap_or(0), list.map(keccak256));
        let b = chain::read(&raw).unwrap();
        self.lists.extend(list.map(|l| (b.hash, l.to_vec())));
        self.blocks.push(Made { b: b.clone(), world: w.clone(), txs: txs.to_vec(), state, storage });
        b
    }

    pub fn head(&self) -> Block {
        self.blocks.last().unwrap().b.clone()
    }

    /// The newest block's state of these contracts, held whole as `run` holds them: at the newest block.
    pub fn held(&self, contracts: &[Address]) -> Arc<RwLock<Held>> {
        let watched: Vec<Watched> = contracts.iter().map(|a| Watched::new(*a, "made-up")).collect();
        let by_address = contracts.iter().enumerate().map(|(i, a)| (*a, i)).collect();
        let held = Arc::new(RwLock::new(Held { chain: 1, head: None, gone: std::time::Instant::now(), contracts: watched, by_address, status: String::new(), pools: Default::default(), tokens: Default::default(), attested: None }));
        self.apply(&mut held.write().unwrap());
        held
    }

    /// What is held, brought to the newest block.
    pub fn apply(&self, g: &mut Held) {
        let m = self.blocks.last().unwrap();
        for w in g.contracts.iter_mut() {
            let Some((acct, slots, code)) = m.world.contracts.get(&w.c.address) else { continue };
            w.c.storage = Trie::new();
            for (k, v) in slots {
                w.c.set_slot(k, v);
            }
            w.c.account = Account { storage_root: w.c.root(), code_hash: keccak256(code), ..acct.clone() };
            w.c.code = code.clone();
        }
        g.head = Some(m.b.clone());
    }
}

/// How a node lies, each time it can.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lie {
    /// A byte in the middle of a proof's first node is another; the last byte of its last node (of a slot: its value).
    First,
    Last,
    /// The value handed over is another, the proof beside it the true one.
    Value,
    /// The proof of another key.
    Other,
    /// A whole storage, it says, and proves nothing: a slot is missing.
    Short,
    /// A byte of a code; of a header; of a block's first transaction.
    Code,
    Header,
    Body,
    /// No lie, but little: of the accounts and slots it is asked for together it gives the first, and has not the others, it says.
    Little,
}

/// What a node was asked: keys as the tries have them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Asked {
    Header,
    Account(Word, Word),
    Slot(Word, Word, Word),
    Code(Word),
    List(Word),
    Body(Word),
    Other(u64),
}

/// What a session's thread is to say: when, the message's id and data, and whether it is compressed.
type Says = (Instant, u64, Vec<u8>, bool);

pub struct Node {
    pub chain: Arc<Mutex<Chain>>,
    /// The version of `eth` it speaks.
    eth: u64,
    /// Where it is, for whoever dials it.
    pub at: shard_p2p::nodes::Node,
    pub asked: Mutex<Vec<Asked>>,
    /// When it was last asked for an account or a slot.
    last: Mutex<Option<Instant>>,
    /// The transactions it was given whole, unasked: of each message, all.
    given: Mutex<Vec<Vec<Vec<u8>>>>,
    /// How long after a request its answer goes (ms): those asked together are answered together.
    pub away: AtomicU64,
    pub lies: Mutex<Option<Lie>>,
    /// The newest block it has; and whether it reads what it is asked and says nothing.
    pub knows: AtomicU64,
    pub silent: AtomicBool,
    /// Sessions it was dialled for; and those that began, each with who speaks there.
    dialled: AtomicU64,
    open: Mutex<Vec<(Sender<Says>, TcpStream)>>,
}

/// A message's fields after its request id: `[id, ..]`.
fn with_id(id: u64, rest: &[u8]) -> Vec<u8> {
    let (mut items, mut out) = (Vec::new(), Vec::new());
    rlp::put_num(id, &mut items);
    items.extend_from_slice(rest);
    rlp::put_list(&items, &mut out);
    out
}

/// An account as `snap` sends it: no storage and no code are empty strings.
fn slim(a: &Account) -> Vec<u8> {
    let (mut items, mut out) = (Vec::new(), Vec::new());
    rlp::put_num(a.nonce, &mut items);
    rlp::put_bytes(&a.balance, &mut items);
    rlp::put_bytes(if a.storage_root == EMPTY_ROOT { &[] } else { &a.storage_root[..] }, &mut items);
    rlp::put_bytes(if a.has_code() { &a.code_hash[..] } else { &[] }, &mut items);
    rlp::put_list(&items, &mut out);
    out
}

fn strings(all: &[Vec<u8>]) -> Vec<u8> {
    let (mut items, mut out) = (Vec::new(), Vec::new());
    all.iter().for_each(|x| rlp::put_bytes(x, &mut items));
    rlp::put_list(&items, &mut out);
    out
}

/// The keys of a trie from `origin` to the first at or after `limit`, so many bytes of them, and the proof of both ends.
fn range(t: &Trie, origin: &[u8], limit: &[u8], bytes: u64) -> (Vec<(Word, Vec<u8>)>, Vec<Vec<u8>>) {
    let (mut run, mut size): (Vec<(Word, Vec<u8>)>, u64) = (Vec::new(), 0);
    t.each(&mut |k, v| {
        let over = size > bytes || run.last().is_some_and(|(l, _)| &l[..] >= limit);
        if k >= origin && !over {
            size += (k.len() + v.len()) as u64;
            run.push((k.try_into().unwrap(), v.to_vec()));
        }
    });
    let mut proof = t.prove_ro(origin);
    if let Some((last, _)) = run.last() {
        let more: Vec<Vec<u8>> = t.prove_ro(last).into_iter().filter(|n| !proof.contains(n)).collect();
        proof.extend(more);
    }
    (run, proof)
}

/// `eth/71`'s question for access lists; the answer's id follows it.
const GET_LISTS: u64 = wire::ETH + 0x12;

impl Node {
    /// A node that has the chain, at an address of its own, for as long as the process lives. It speaks `eth/69` and `snap/1`.
    pub fn new(chain: &Arc<Mutex<Chain>>) -> Arc<Node> {
        Node::of(chain, 69)
    }

    /// The same, with another version of `eth` (71: it gives access lists).
    pub fn of(chain: &Arc<Mutex<Chain>>, eth: u64) -> Arc<Node> {
        many_files();
        let (l, key) = (TcpListener::bind("127.0.0.1:0").unwrap(), new_key());
        let SocketAddr::V4(addr) = l.local_addr().unwrap() else { panic!("an address of the fourth version") };
        let node = Arc::new(Node {
            chain: chain.clone(),
            eth,
            at: shard_p2p::nodes::Node { key: PublicKey::from_secret_key(secp(), &key), addr, udp: addr.port() },
            asked: Mutex::default(),
            last: Mutex::default(),
            given: Mutex::default(),
            away: AtomicU64::new(0),
            lies: Mutex::default(),
            knows: AtomicU64::new(u64::MAX),
            silent: AtomicBool::new(false),
            dialled: AtomicU64::new(0),
            open: Mutex::default(),
        });
        let n = node.clone();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let n = n.clone();
                std::thread::spawn(move || n.serve(s, key));
            }
        });
        node
    }

    /// What it was asked since the last time this was looked at.
    pub fn told(&self) -> Vec<Asked> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }

    /// The transactions it was given since the last time this was looked at: of each message, all.
    pub fn given(&self) -> Vec<Vec<Vec<u8>>> {
        std::mem::take(&mut self.given.lock().unwrap())
    }

    /// It tells whoever it has a session with that it has these transactions.
    pub fn tell(&self, hashes: &[Word]) {
        let (mut sizes, mut all, mut items, mut out) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for h in hashes {
            rlp::put_num(120, &mut sizes);
            rlp::put_bytes(h, &mut all);
        }
        rlp::put_bytes(&vec![2; hashes.len()], &mut items);
        rlp::put_list(&sizes, &mut items);
        rlp::put_list(&all, &mut items);
        if self.eth >= 72 {
            items.push(0x80);
        }
        rlp::put_list(&items, &mut out);
        self.open.lock().unwrap().iter().for_each(|(to, _)| _ = to.send((Instant::now(), wire::NEW_POOLED, out.clone(), true)));
    }

    /// It ends its sessions, and none comes back before [`Node::back`].
    pub fn hang_up(&self) {
        self.open.lock().unwrap().drain(..).for_each(|(_, s)| _ = s.shutdown(Shutdown::Both));
    }

    /// The crew may dial it again.
    pub fn back(&self) {
        self.dialled.store(0, Relaxed);
    }

    /// One session. It ends when the other side does.
    fn serve(&self, mut s: TcpStream, key: SecretKey) -> Option<()> {
        let mut auth = vec![0u8; 2];
        s.read_exact(&mut auth).ok()?;
        auth.resize(2 + size_of(&[auth[0], auth[1]]), 0);
        s.read_exact(&mut auth[2..]).ok()?;
        let (who, eph, nonce) = read_auth(&key, &auth)?;
        let (my_eph, mut my_nonce) = (new_key(), [0u8; 32]);
        random(&mut my_nonce);
        let ack = make_ack(&who, &my_eph, &my_nonce);
        s.write_all(&ack).ok()?;
        let frames = Arc::new(Mutex::new(Frames::new(secrets(false, &my_eph, &eph, &nonce, &my_nonce, &auth, &ack))));
        // (what it says goes out on a thread of its own, each thing at its time)
        let (tx, rx) = channel::<Says>();
        let (line, mut out, f) = (s.try_clone().ok()?, s.try_clone().ok()?, frames.clone());
        std::thread::spawn(move || {
            for (when, id, data, packed) in rx {
                std::thread::sleep(when.saturating_duration_since(Instant::now()));
                let mut bytes = Vec::new();
                f.lock().unwrap().write(&wire::message(id, &data, packed), &mut bytes);
                if out.write_all(&bytes).is_err() {
                    return;
                }
            }
        });
        let mut recv = |hello: bool| -> Option<(u64, Vec<u8>)> {
            let mut head = [0u8; 32];
            s.read_exact(&mut head).ok()?;
            let size = frames.lock().unwrap().read_header(&head)?;
            let mut body = vec![0u8; Frames::body_len(size)];
            s.read_exact(&mut body).ok()?;
            let mut f = frames.lock().unwrap();
            wire::parse(f.read_body(&mut body, size)?, hello)
        };
        recv(false)?;
        tx.send((Instant::now(), wire::HELLO, hello(self.eth), false)).ok()?;
        let head = self.chain.lock().unwrap().head();
        self.open.lock().unwrap().push((tx.clone(), line));
        tx.send((Instant::now(), wire::STATUS, status(self.eth, &head), true)).ok()?;
        loop {
            let (id, q) = recv(true)?;
            let answer = match id {
                wire::STATUS | wire::PONG => None,
                wire::PING => Some((wire::PONG, vec![0xc0])),
                wire::DISCONNECT => return None,
                wire::TRANSACTIONS => {
                    let mut all = Vec::new();
                    wire::read_txs(&q, false, |raw| all.push(raw.to_vec()))?;
                    self.given.lock().unwrap().push(all);
                    None
                }
                _ => self.answer(id, &q),
            };
            if let Some((id, a)) = answer.filter(|_| !self.silent.load(Relaxed)) {
                tx.send((Instant::now() + Duration::from_millis(self.away.load(Relaxed)), id, a, true)).ok()?;
            }
        }
    }

    fn answer(&self, id: u64, q: &[u8]) -> Option<(u64, Vec<u8>)> {
        // (`snap`'s ids follow those of the `eth` spoken)
        let first_of_snap = wire::ETH + match self.eth { 68 => 17, 69 | 70 => 18, 71 => 20, _ => 22 };
        let (g, lie) = (self.chain.lock().unwrap(), *self.lies.lock().unwrap());
        let known: Vec<&Made> = g.blocks.iter().filter(|m| m.b.number <= self.knows.load(Relaxed)).collect();
        let request = wire::request_id(q)?;
        let mut fields = rlp::item(q)?.0.body;
        rlp::take(&mut fields)?;
        let asked = |a: Asked| self.asked.lock().unwrap().push(a);
        let flip = |b: &mut Vec<u8>, at: usize| b[at] ^= 1;
        // (what a lie does to a proof)
        let twist = |mut p: Vec<Vec<u8>>, other: &dyn Fn() -> Vec<Vec<u8>>| {
            match lie {
                Some(Lie::First) if !p.is_empty() => {
                    let at = p[0].len() / 2;
                    flip(&mut p[0], at);
                }
                Some(Lie::Last) if !p.is_empty() => {
                    let last = p.last_mut().unwrap();
                    let at = last.len() - 1;
                    flip(last, at);
                }
                Some(Lie::Other) => return other(),
                _ => {}
            }
            p
        };
        if id == wire::GET_BLOCK_HEADERS {
            asked(Asked::Header);
            let (_, from, amount, _, reverse) = wire::read_get_headers(q)?;
            let first = known.iter().position(|m| match from {
                Origin::Hash(h) => m.b.hash == h,
                Origin::Number(n) => m.b.number == n,
            });
            let some = first.into_iter().flat_map(|i| (0..amount as usize).map_while(move |k| if reverse { i.checked_sub(k) } else { Some(i + k) })).map_while(|i| known.get(i));
            let raws: Vec<Vec<u8>> = some.map(|m| m.b.raw.to_vec()).collect();
            let raws = if lie == Some(Lie::Header) { raws.into_iter().map(|mut r| { let n = r.len() - 40; flip(&mut r, n); r }).collect() } else { raws };
            return Some((wire::BLOCK_HEADERS, wire::reply_items(request, &raws)));
        }
        if id == wire::GET_BLOCK_BODIES {
            let (mut hashes, mut bodies) = (rlp::take(&mut fields)?.body, Vec::new());
            while !hashes.is_empty() {
                let h: Word = rlp::take(&mut hashes)?.bytes()?.try_into().ok()?;
                asked(Asked::Body(h));
                bodies.extend(known.iter().find(|m| m.b.hash == h).map(|m| body(&m.txs, lie == Some(Lie::Body))));
            }
            return Some((wire::BLOCK_BODIES, wire::reply_items(request, &bodies)));
        }
        if id == GET_LISTS && self.eth >= 71 {
            let (mut hashes, mut lists, mut rest) = (rlp::take(&mut fields)?.body, Vec::new(), Vec::new());
            while !hashes.is_empty() {
                let h: Word = rlp::take(&mut hashes)?.bytes()?.try_into().ok()?;
                asked(Asked::List(h));
                lists.extend_from_slice(g.lists.get(&h).filter(|_| known.iter().any(|m| m.b.hash == h)).map_or(&[0x80], |l| l));
            }
            rlp::put_list(&lists, &mut rest);
            return Some((GET_LISTS + 1, with_id(request, &rest)));
        }
        let mut word = || -> Option<Word> { rlp::take(&mut fields)?.bytes()?.try_into().ok() };
        let Some(snap_id) = id.checked_sub(first_of_snap) else {
            asked(Asked::Other(id));
            return None;
        };
        // (what is asked for together comes at once: only the first of it has nothing right before it)
        let states = matches!(snap_id, snap::GET_ACCOUNT_RANGE | snap::GET_STORAGE_RANGES);
        let alone = !states || self.last.lock().unwrap().replace(Instant::now()).is_none_or(|t| t.elapsed() >= Duration::from_millis(4));
        let gives = lie != Some(Lie::Little) || alone;
        match snap_id {
            snap::GET_ACCOUNT_RANGE => {
                let (root, origin, limit) = (word()?, word()?, word()?);
                asked(Asked::Account(root, origin));
                let bytes = rlp::take(&mut fields)?.uint()?;
                let Some(m) = known.iter().find(|m| gives && m.b.state_root == root) else { return Some((first_of_snap + snap::ACCOUNT_RANGE, with_id(request, &[0xc0, 0xc0]))) };
                let (run, proof) = range(&m.state, &origin, &limit, bytes);
                let (mut items, mut rest) = (Vec::new(), Vec::new());
                for (k, v) in run {
                    let mut pair = Vec::new();
                    rlp::put_bytes(&k, &mut pair);
                    let a = Account::read(&v)?;
                    pair.extend_from_slice(&slim(&if lie == Some(Lie::Value) { Account { nonce: 77, ..a } } else { a }));
                    rlp::put_list(&pair, &mut items);
                }
                rlp::put_list(&items, &mut rest);
                rest.extend(strings(&twist(proof, &|| m.state.prove_ro(&[7; 32]))));
                Some((first_of_snap + snap::ACCOUNT_RANGE, with_id(request, &rest)))
            }
            snap::GET_STORAGE_RANGES => {
                let root = word()?;
                let accounts = rlp::take(&mut fields)?;
                let account: Word = rlp::take(&mut &accounts.body[..])?.bytes()?.try_into().ok()?;
                let mut word = || -> Option<Word> { rlp::take(&mut fields)?.bytes()?.try_into().ok() };
                let (origin, limit) = (word()?, word()?);
                asked(Asked::Slot(root, account, origin));
                let bytes = rlp::take(&mut fields)?.uint()?;
                let storage = known.iter().find(|m| gives && m.b.state_root == root).and_then(|m| m.storage.get(&account)).filter(|t| !t.is_empty());
                let Some(t) = storage else { return Some((first_of_snap + snap::STORAGE_RANGES, with_id(request, &[0xc0, 0xc0]))) };
                let (run, proof) = if lie == Some(Lie::Short) {
                    (range(t, &[0; 32], &[0xff; 32], u64::MAX).0.into_iter().filter(|(k, _)| *k != origin).collect(), Vec::new())
                } else {
                    range(t, &origin, &limit, bytes)
                };
                let (mut slots, mut runs, mut rest) = (Vec::new(), Vec::new(), Vec::new());
                for (k, v) in run {
                    let mut pair = Vec::new();
                    rlp::put_bytes(&k, &mut pair);
                    rlp::put_bytes(if lie == Some(Lie::Value) { &[0x77] } else { &v }, &mut pair);
                    rlp::put_list(&pair, &mut slots);
                }
                if !slots.is_empty() {
                    rlp::put_list(&slots, &mut runs);
                }
                rlp::put_list(&runs, &mut rest);
                rest.extend(strings(&twist(proof, &|| t.prove_ro(&[7; 32]))));
                Some((first_of_snap + snap::STORAGE_RANGES, with_id(request, &rest)))
            }
            snap::GET_BYTE_CODES => {
                let (mut hashes, mut codes) = (rlp::take(&mut fields)?.body, Vec::new());
                while !hashes.is_empty() {
                    let h: Word = rlp::take(&mut hashes)?.bytes()?.try_into().ok()?;
                    asked(Asked::Code(h));
                    codes.extend(g.codes.get(&h).cloned());
                }
                if lie == Some(Lie::Code) {
                    codes.iter_mut().for_each(|c| *c.last_mut().unwrap() ^= 1);
                }
                Some((first_of_snap + snap::BYTE_CODES, with_id(request, &strings(&codes))))
            }
            other => {
                asked(Asked::Other(other));
                snap::empty_answer(other).map(|(id, rest)| (first_of_snap + id, with_id(request, rest)))
            }
        }
    }
}

fn hello(eth: u64) -> Vec<u8> {
    let (mut caps, mut items, mut out) = (Vec::new(), Vec::new(), Vec::new());
    for (name, version) in [("eth", eth), ("snap", 1)] {
        let mut cap = Vec::new();
        rlp::put_bytes(name.as_bytes(), &mut cap);
        rlp::put_num(version, &mut cap);
        rlp::put_list(&cap, &mut caps);
    }
    rlp::put_num(5, &mut items);
    rlp::put_bytes(b"made-up/v1", &mut items);
    rlp::put_list(&caps, &mut items);
    rlp::put_num(0, &mut items);
    rlp::put_bytes(&[3u8; 64], &mut items);
    rlp::put_list(&items, &mut out);
    out
}

/// The Status of network 1. Since eth/69: version, network, genesis, fork id, earliest, latest, latest's hash; before it: version,
/// network, difficulty, head, genesis, fork id.
fn status(eth: u64, head: &Block) -> Vec<u8> {
    let (mut b, mut fork, mut out) = (Vec::new(), Vec::new(), Vec::new());
    rlp::put_num(eth, &mut b);
    rlp::put_num(1, &mut b);
    if eth <= 68 {
        rlp::put_num(17, &mut b);
        rlp::put_bytes(&head.hash, &mut b);
    }
    rlp::put_bytes(&[0x25; 32], &mut b);
    rlp::put_bytes(&[1, 2, 3, 4], &mut fork);
    rlp::put_num(0, &mut fork);
    rlp::put_list(&fork, &mut b);
    if eth >= 69 {
        rlp::put_num(0, &mut b);
        rlp::put_num(head.number, &mut b);
        rlp::put_bytes(&head.hash, &mut b);
    }
    rlp::put_list(&b, &mut out);
    out
}

/// A block's body: `[transactions, uncles, withdrawals]`, a transaction with a type as a string, one without as the list it is.
pub fn body(txs: &[Vec<u8>], lies: bool) -> Vec<u8> {
    let (mut all, mut items, mut out) = (Vec::new(), Vec::new(), Vec::new());
    for (i, t) in txs.iter().enumerate() {
        let mut t = t.clone();
        if lies && i == 0 {
            *t.last_mut().unwrap() ^= 1;
        }
        if t[0] < 0x80 {
            rlp::put_bytes(&t, &mut all);
        } else {
            all.extend(t);
        }
    }
    rlp::put_list(&all, &mut items);
    items.extend([0xc0, 0xc0]);
    rlp::put_list(&items, &mut out);
    out
}

/// A crew of one session with each of these nodes, the first the nearest to it, and what ends it. One that is let go does not
/// come back.
pub fn crew_of(nodes: &[Arc<Node>]) -> (Arc<Crew<Peer>>, &'static AtomicBool) {
    crew_that_looks(nodes, &Default::default())
}

/// The same, its sessions looking out for transactions there.
pub fn crew_that_looks(nodes: &[Arc<Node>], looked: &Arc<Lookout>) -> (Arc<Crew<Peer>>, &'static AtomicBool) {
    let (all, looked, stop) = (nodes.to_vec(), looked.clone(), &*Box::leak(Box::new(AtomicBool::new(false))));
    let dial = move |_: &AtomicBool| {
        let n = all.iter().find(|n| n.dialled.load(Relaxed) == 0)?;
        n.dialled.fetch_add(1, Relaxed);
        let mut p = Peer::dial(&n.at, &new_key(), "evm-shard/test", &[1], Some(1)).expect("a made-up node lets everybody in");
        p.look_out(looked.clone());
        Some(p)
    };
    let crew = Arc::new(Crew::new(nodes.len(), None, Box::new(dial), stop));
    let t = Instant::now();
    while crew.seen().len() < nodes.len() {
        assert!(t.elapsed() < Duration::from_secs(20), "the sessions did not begin");
        std::thread::sleep(Duration::from_millis(5));
    }
    (crew, stop)
}

/// Whether anything was asked twice of these: the same thing of the same state.
pub fn twice(asked: &[Asked]) -> bool {
    let mut seen = std::collections::HashSet::new();
    asked.iter().any(|a| !matches!(a, Asked::Header | Asked::Other(_)) && !seen.insert(*a))
}

/// The slots asked for among these, as the tries have them.
pub fn slots_of(asked: &[Asked]) -> BTreeSet<Word> {
    asked.iter().filter_map(|a| if let Asked::Slot(_, _, k) = a { Some(*k) } else { None }).collect()
}
