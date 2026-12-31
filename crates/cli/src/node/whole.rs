//! What the node of a part has to do with the contracts that are held whole beside its views ([`crate::wholes`]): the flags that name them, what
//! each new view does for them, and what the door says of a pool that is one of them.
//!
//! A v4 pool is no contract of its own: it lies in the PoolManager, which is not taken. But a swap reads no more of it than its words, its bitmap and
//! the ticks that are in use, and the layout names all these. So `--whole v4:0xID` makes the pool's window as wide as there are ticks: the views
//! hold every one of them, proved at their own block as all that they hold. (What nobody can say so is that this is all that there is of the pool: the
//! positions are not among it.)

use super::*;
use crate::hex::size;
use crate::take::Taker;
use std::cell::RefCell;
use std::collections::HashSet;

/// How far from any price every tick is.
const ALL: i32 = 2 * crate::uni::MAX_TICK;

/// How long before the newest view's block another was heard that `shard_pool` answers of, where not all of the pool is known at the newest: then what
/// lacks there is asked for.
const OLDER: Duration = Duration::from_secs(5);
/// How often what lacks is asked for, for one answer: the price says where to look in the bitmap, and that which ticks there are.
const TIMES: usize = 4;
/// Where a block waits for its view for so long the views are late: no question is then for more than so many slots of the pools that are held whole in the PoolManager
/// beside those in their windows ([`Follower::thin`]). And until they have not been late for a while, these pools go by their windows: what is far from the price is not
/// asked for beside what the views need. (In the tests a block is that late only if it is said to be, however slow the machine is.)
pub(super) const STUCK: Duration = Duration::from_secs(if cfg!(test) { 60 } else { 2 });
const MUCH: usize = 300;
const CALM: Duration = if cfg!(test) { Duration::from_millis(500) } else { Duration::from_secs(10) };
/// What a slot of a contract that is held whole takes of the memory, in bytes (as it was measured).
const A_SLOT: u64 = 290;

/// What is to be held whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum What {
    Contract(Address),
    /// A pool in the PoolManager, by its id.
    Pool(Word),
}

/// What a line of a list begins with.
fn what(line: &str) -> Option<What> {
    let of = line.trim().split('=').next()?;
    of.strip_prefix("v4:").map_or_else(|| unhex(of).map(What::Contract), |id| unhex(id).map(What::Pool))
}

/// Those of `--whole`, each with its line as a list has it (`0xADDRESS` or `v4:0xID`, and `=` with the pool's name where the list does not say it).
pub(super) fn named(a: &Args) -> Result<Vec<(What, String)>, String> {
    let manager = a.get("--manager").and_then(unhex::<20>).map(What::Contract);
    let mut all: Vec<(What, String)> = Vec::new();
    for w in a.all("--whole") {
        let no = |why: &str| Err(format!("--whole {}: {why}", crate::web::shown(w)));
        match what(w) {
            None => return no("0xADDRESS, or 0xADDRESS=v3-A-B-FEE; or a v4 pool, v4:0xID"),
            of if of == manager => return no("that is the PoolManager: every v4 pool there is, in one contract of millions of slots. Name a pool in it, v4:0xID"),
            Some(What::Pool(_)) if manager.is_none() => return no("a v4 pool, with --manager 0xPOOLMANAGER"),
            Some(of) if all.iter().any(|x| x.0 == of) => return no("named twice"),
            Some(of) => all.push((of, w.to_string())),
        }
    }
    if a.has("--whole-most") && all.is_empty() {
        return Err("--whole-most: with --whole 0xADDRESS: a contract with more slots than that is not taken".into());
    }
    Ok(all)
}

/// The list with those of `--whole` that it has not, or does not name.
pub(super) fn listed(a: &Args, list: &mut String) {
    for (of, line) in named(a).unwrap_or_default() {
        let has = |named: bool| list.lines().any(|l| what(l) == Some(of) && (!named || l.contains('=')));
        if !has(line.contains('=')) {
            list.push_str(&format!("\n{line}"));
        }
    }
}

/// The contracts to be held whole, each with what the list calls it and which pool it is, if it is one of the v3 kind; and the ids of the pools in the PoolManager.
type ToHold = (Vec<(Address, String, Option<Def>)>, Vec<Word>);

/// Those of `--whole` as the list (with these: [`listed`]) says what each is; or why one of them cannot be held so.
fn to_hold(a: &Args, list: &str, manager: &Address, tokens: &Tokens) -> Result<ToHold, String> {
    let pool = |x: &What| list.lines().filter(|l| what(l) == Some(*x)).find_map(|l| Def::of_line(l, manager, tokens, &|_| None)).inspect(Def::by_name);
    let (mut contracts, mut pools) = (Vec::new(), Vec::new());
    for (of, line) in named(a)? {
        match (of, pool(&of)) {
            (What::Contract(x), d) => contracts.push((x, d.as_ref().map_or(String::new(), |d| d.name.clone()), d)),
            (What::Pool(id), Some(d)) if d.known_spacing().is_some() => pools.push(id),
            // (its ticks are found by how far apart they are. One of the v3 kind says that itself: there is no contract to ask here)
            (What::Pool(id), Some(d)) => return Err(format!("the list calls v4:0x{} {}, and how far apart its ticks are is not known by that: its line there is to be v4:0xID=v4-A-B-FEE-SPACING", hex(&id), d.name)),
            (What::Pool(_), None) => return Err(format!("{line}: which pool that is says neither the list nor this: {line}=v4-A-B-FEE-SPACING")),
        }
    }
    Ok((contracts, pools))
}

/// Those of `--whole`, to be taken as soon as there is a view. `keep`: at how many of the last blocks they stay known, as many as there are views.
/// `sides`: who is asked, and how each is to be asked.
pub(super) fn begin(a: &Args, list: &str, manager: &Address, tokens: &Tokens, heads: &Arc<Heads>, keep: usize, sides: Vec<(String, Arc<Mutex<Manners>>)>) -> Option<Arc<Wholes>> {
    fn die(why: String) -> ! {
        crate::die(&format!("--whole: {why}"))
    }
    let (contracts, pools) = to_hold(a, list, manager, tokens).unwrap_or_else(|e| die(e));
    if contracts.is_empty() && pools.is_empty() {
        return None;
    }
    let (n, most) = (contracts.len(), a.num("--whole-most", 300_000));
    if n > 0 {
        println!("{n} {} to be held whole, of {most} slots at the most{}: that would be {} of memory", if n == 1 { "contract is" } else { "contracts are" }, if n == 1 { "" } else { " each" }, size(n as u64 * most * A_SLOT));
    }
    let taker = (n > 0).then(|| Taker::new(heads.clone(), sides, most as usize, true).unwrap_or_else(|e| die(e)));
    let wholes = Arc::new(Wholes::new(heads.clone(), taker, contracts, pools, keep));
    wholes.begin(&STOP);
    Some(wholes)
}

impl Node {
    /// A view more: the contracts that are held whole go to its block, with what the forecast on the view before says of the blocks between.
    pub(super) fn whole_goes(&self, before: Option<&View>, v: &View, moved: &[Moved]) {
        let Some(w) = &self.wholes else { return };
        // (what was written since an older view was written since this one, or before it: these are values, not differences. Of several that are of the
        // same view the last counts)
        let told = before.and_then(|b| self.beliefs.lock().unwrap().iter().filter(|(r, n, _)| *n == v.number() && *r <= b.round).max_by_key(|x| x.0).map(|x| x.2.clone()));
        w.view(before, v, moved, told.as_deref());
    }

    /// Of what a call read what is not at hand in a contract that is held whole: that need not be followed for the next call to find it.
    pub(super) fn not_whole(&self, view: &View, mut slots: BTreeMap<Address, BTreeSet<Word>>) -> BTreeMap<Address, BTreeSet<Word>> {
        if self.wholes.is_some() {
            slots.iter_mut().for_each(|(a, s)| s.retain(|k| view.copied(a, k).is_none()));
        }
        slots
    }

    /// How many ticks either side of its price the views follow of a pool: all there are of one that is to be whole in the PoolManager.
    pub(super) fn width(&self, d: &Def) -> i32 {
        if self.by_window(d) { self.window } else { self.stays(d) }
    }

    /// And how many are not let go, though its window may be a narrow one for now ([`Node::narrow`]).
    pub(super) fn stays(&self, d: &Def) -> i32 {
        if self.inside(d) && self.touched.as_ref().is_none_or(|t| t.follows(d)) { ALL } else { self.window }
    }

    fn inside(&self, d: &Def) -> bool {
        d.v4 && self.wholes.as_ref().is_some_and(|w| w.inside(&d.id))
    }

    /// Whether such a pool goes by its window for now: where what is touched is known by receipts, and nobody gives them (each block that touched it would cost
    /// all of its slots, thousands of them), or the views are late, or were just now. (Where nothing is known by receipts all is asked for with each view as it is.)
    fn by_window(&self, d: &Def) -> bool {
        self.touched.as_ref().is_some_and(|t| !t.follows(d) || self.narrow())
    }

    /// Whether the views are late, or were just now.
    pub(super) fn narrow(&self) -> bool {
        Duration::from_nanos(shard_base::now_ns().saturating_sub(self.late.load(Relaxed))) < CALM
    }

    /// The slots that such pools have in a view of which nobody says what is done to them: what is not in their windows is to be let go at once.
    pub(super) fn waiting(&self) -> HashSet<Word> {
        let Some((t, pools)) = self.touched.as_ref().zip(self.pools()) else { return HashSet::new() };
        let ids: BTreeSet<Word> = pools.0.defs.iter().filter(|d| self.inside(d) && !t.follows(d)).map(|d| d.id).collect();
        if ids.is_empty() { HashSet::new() } else { t.of_pools(&ids) }
    }

    /// How they stand, the contracts and then the pools in the PoolManager. (`all`: with how each was taken.)
    pub(super) fn whole_json(&self, all: bool) -> Option<String> {
        let w = self.wholes.as_ref()?;
        let (view, pools) = (self.newest(), self.pools());
        let inside = |d: &Def| {
            let v = view.as_ref()?;
            let get = |k: &Word| v.pieces.get(&d.holder).and_then(|p| p.slot(k));
            let need: BTreeSet<Word> = d.window(&get, ALL).into_iter().collect();
            let has = need.iter().filter(|k| get(k).is_some()).count();
            let is = if has == need.len() && d.known_spacing().is_some() {
                "whole"
            } else if self.by_window(d) {
                "waits"
            } else {
                "taking"
            };
            Some(format!("{{\"pool\":{},\"name\":{},\"is\":\"{is}\",\"slots\":{has},\"lacks\":{},\"block\":{}}}", data(&d.id), rpc::text(&d.name), need.len() - has, v.number()))
        };
        let defs = pools.iter().flat_map(|x| &x.0.defs).filter(|d| self.inside(d));
        Some(format!("[{}]", w.json(all).into_iter().chain(defs.filter_map(inside)).collect::<Vec<_>>().join(",")))
    }

    /// `shard_pool` (pool, ticks): one pool that is held whole, with the ticks in use around its price and what moving that takes, as the node of whole
    /// contracts tells it. All of it is of one block, which it names: that of the newest view, or where not all is known of that yet, of one shortly before.
    pub(super) fn deep(&self, r: &Request, until: Instant) -> Result<String, Refusal> {
        let (newest, pools) = (self.view(None)?, self.pools());
        let key = r.params.first().ok_or(Refusal::from((-32602, "a pool is asked for: a v3 pool's address, a v4 pool's id, or its name".to_string())))?;
        let found = pools.as_deref().and_then(|(p, t)| Some((p.find(key)?, t)));
        let (Some((d, tokens)), Some(wholes)) = (found, &self.wholes) else { return refuse(-32001, format!("{key}: no pool this node keeps")) };
        if d.v4 && !(wholes.inside(&d.id) && d.known_spacing().is_some()) {
            return refuse(-32001, format!("{key}: not all of its ticks are held here (--whole v4:0x{})", hex(&d.id)));
        }
        if let Some(why) = wholes.lacks(&d.holder).filter(|_| !d.v4) {
            return Err(why.into());
        }
        if d.known_spacing().is_none() {
            self.asks_spacing(&newest, d, until)?;
        }
        let width = rpc::width_of(r.params.get(1).map(String::as_str));
        let of = |v: &View| Self::around(v, d, rpc::reach_of(width, d.known_spacing()));
        let said = |v: &View, c: &Contract| rpc::deep_json(d, c, (v.number(), &v.hash(), v.head.block.time), width, tokens);
        let lately: Vec<Arc<View>> = self.views.read().unwrap().iter().rev().take_while(|v| v.heard + OLDER.as_nanos() as u64 >= newest.heard).cloned().collect();
        for v in std::iter::once(&newest).chain(&lately) {
            if let Ok(c) = of(v) {
                return Ok(said(v, &c));
            }
        }
        for _ in 0..TIMES {
            match of(&newest) {
                Ok(c) => return Ok(said(&newest, &c)),
                Err(lacks) => self.fetch(&newest, &Keys { slots: [(d.holder, lacks)].into(), ..Keys::default() }, until)?,
            }
        }
        refuse(-32010, format!("{key}: not all of it is known at this moment: ask again"))
    }

    /// How far apart the ticks of a v3 pool are, where neither its fee nor its name says it: by its own code, which is proved, and in which that is a constant. (Its
    /// bitmap would say it as well, but only where a tick is in use, and all of the bitmap is known. A pool told without it would be one that has no ticks.)
    fn asks_spacing(&self, v: &View, d: &Def, until: Instant) -> Result<(), Refusal> {
        let call = Call { to: Some(d.holder), data: keccak256(b"tickSpacing()")[..4].to_vec(), gas: 1_000_000, ..Call::default() };
        let said = match self.call(v, None, &call, until)?.0.out {
            Out::Returned(b) => Word::try_from(b).ok().and_then(|w| crate::uni::small(&w)).filter(|s| (1..=crate::uni::MAX_SPACING as u128).contains(s)),
            _ => None,
        };
        let Some(s) = said else {
            return refuse(-32001, format!("{}: how far apart its ticks are says neither its code nor its name (its line would be 0xADDRESS=v3-A-B-FEE-SPACING)", d.name));
        };
        d.set_spacing(s as i32);
        Ok(())
    }

    /// A pool's own words and its ticks so far either side of the price after a view's block, as a contract that the pools' readers read; or
    /// the slots of these that are not known.
    fn around(v: &View, d: &Def, reach: i32) -> Result<Contract, BTreeSet<Word>> {
        let (lacks, mut c) = (RefCell::new(BTreeSet::new()), Contract::new(d.holder));
        let get = |k: &Word| {
            let is = v.slot(&d.holder, k);
            if is.is_none() {
                lacks.borrow_mut().insert(*k);
            }
            is
        };
        for k in d.window(&get, reach) {
            if let Some(is) = get(&k) {
                c.set_slot(&k, &is);
            }
        }
        let lacks = lacks.into_inner();
        if lacks.is_empty() { Ok(c) } else { Err(lacks) }
    }
}

impl Follower {
    /// Whether the views are late: a block after the newest one waits for so long already. (That is remembered for a while: [`Node::narrow`].)
    pub(super) fn late(&self, above: u64) -> bool {
        let late = self.waits(above).is_some_and(|since| since.elapsed() >= STUCK);
        if late {
            self.node.late.store(shard_base::now_ns(), Relaxed);
        }
        late
    }

    /// What the next view, of the block `to` or of the `newest` one, is to be without so that it comes soon, where the views are late: of the pools held whole in the
    /// PoolManager what is not in their windows, as far as it would have to be asked for, if that is much. (All of a pool has to be where a block may have touched it
    /// and nobody gives the receipts, and where it logged more than is followed.) What the door was asked for of late stays. Found on the running node, in a minute
    /// in which the market moved as seldom and the machine had too much to do: 5,000 slots with every question, no answer to that in the time there is, and no view
    /// for 50 s.
    pub(super) fn thin(&self, v: &View, to: &Said, newest: bool) -> Wanted {
        let Some((t, pools)) = self.node.touched.as_ref().zip(self.node.pools()) else { return Wanted::new() };
        let inside: Vec<&Def> = pools.0.defs.iter().filter(|d| self.node.inside(d)).collect();
        let Some(p) = v.pieces.get(&self.manager).filter(|_| !inside.is_empty()) else { return Wanted::new() };
        let last = self.node.heads.newest().filter(|_| newest).and_then(|(n, _)| Some((n, self.node.heads.hash_of(n)?))).unwrap_or((to.number, to.hash));
        t.catch_up(&self.node.heads, v.number(), last.0);
        let known = t.known(v, &last.1, false);
        let asked = known.moves.get(&self.manager);
        let get = |k: &Word| p.slot(k);
        let near: HashSet<Word> = inside.iter().flat_map(|d| d.window(&get, self.node.window)).collect();
        let uses = self.node.uses.lock().unwrap();
        let goes = |k: &Word| p.follows(k) && asked.is_none_or(|m| m.contains(k)) && !near.contains(k) && !uses.contains_key(&(self.manager, *k));
        let far: BTreeSet<Word> = t.of_pools(&inside.iter().map(|d| d.id).collect()).into_iter().filter(goes).collect();
        if far.len() > MUCH { [(self.manager, far)].into() } else { Wanted::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{follower, n, node, said, view};
    use super::*;
    use crate::far::testing::{serve, Chain, Leaf, World};
    use crate::take::{alike, quick, End};
    use shard_state::Account;

    const A: Address = [0xaa; 20];
    const B: Address = [0xbb; 20];
    /// The PoolManager, where there is one.
    const M: Address = [0x44; 20];
    static GO: AtomicBool = AtomicBool::new(false);

    type Slots = BTreeMap<Word, Word>;

    /// A node of one far side, with contracts that are held whole beside its views; and the world as it is now.
    struct Trial {
        chain: Arc<Mutex<Chain>>,
        heads: Arc<Heads>,
        node: Arc<Node>,
        wholes: Arc<Wholes>,
        taker: Arc<Taker>,
        f: Follower,
        w: World,
    }

    /// Some slots, numbered from nothing on.
    fn slots(many: u64) -> Slots {
        (0..many).map(|i| (n(i), n(3 * i + 1))).collect()
    }

    /// Adds up its first `many` slots.
    fn adds(many: u16) -> Vec<u8> {
        let [a, b] = many.to_be_bytes();
        vec![0x5f, 0x5f, 0x5b, 0x80, 0x54, 0x82, 0x01, 0x91, 0x50, 0x60, 1, 0x01, 0x80, 0x61, a, b, 0x11, 0x60, 2, 0x57, 0x50, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3]
    }

    fn world(all: Vec<(Address, Slots, Vec<u8>)>) -> World {
        World { contracts: all.into_iter().map(|(a, s, code)| (a, (Account { nonce: 1, balance: vec![1], ..Account::default() }, s, code))).collect(), ..World::default() }
    }

    /// A far side that gives pages, as they are.
    fn pages() -> Chain {
        Chain { ranges: Some(|_: &mut Vec<Leaf>| {}), ..Chain::default() }
    }

    fn ask(node: &Node, method: &str, params: &str) -> String {
        rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{params}]}}"), node)
    }

    impl Trial {
        /// The first view is there, of a list of these lines, and nothing is taken yet of the contracts that are to be held whole.
        fn new(w: World, list: &str, whole: &[What], side: Chain, most: usize) -> Trial {
            Trial::with(w, list, whole, side, most, |_| {})
        }

        /// The same, with something else set of whoever keeps the copies.
        fn with(w: World, list: &str, whole: &[What], side: Chain, most: usize, set: impl FnOnce(&mut Wholes)) -> Trial {
            let (chain, heads) = (Arc::new(Mutex::new(side)), Arc::new(Heads::default()));
            let mut of = Arc::into_inner(node(vec![serve(chain.clone())], heads.clone(), vec![])).unwrap();
            of.manners = vec![Arc::new(Mutex::new(Manners::new(PURSE.0 * 25.0)))];
            let taker = quick(heads.clone(), vec![(of.fars[0].clone(), of.manners[0].clone())], most);
            let pool = |x: &What| list.lines().filter(|l| what(l) == Some(*x)).find_map(|l| Def::of_line(l, &M, &Tokens::default(), &|_| None));
            let contracts = whole.iter().filter_map(|x| if let What::Contract(a) = x { Some((*a, String::new(), pool(x))) } else { None }).collect();
            let pools = whole.iter().filter_map(|x| if let What::Pool(id) = x { Some(*id) } else { None }).collect();
            let mut wholes = Wholes::new(heads.clone(), Some(taker.clone()), contracts, pools, of.keep);
            wholes.pause = Duration::from_millis(50);
            set(&mut wholes);
            let wholes = Arc::new(wholes);
            of.wholes = Some(wholes.clone());
            let node = Arc::new(of);
            let mut f = follower(node.clone(), w.contracts.keys().copied().collect());
            (f.list_text, f.manager) = (list.to_string(), M);
            let mut t = Trial { chain, heads, node, wholes, taker, f, w };
            t.adds(1);
            t.block(None);
            t
        }

        /// So many blocks more, of the world as it is, each of them heard. (No view.)
        fn adds(&self, many: usize) -> u64 {
            for _ in 0..many {
                self.chain.lock().unwrap().add(self.w.clone());
                self.heads.say(said(&self.chain, vec![]));
            }
            self.chain.lock().unwrap().blocks.last().unwrap().0
        }

        /// One more, and the view after it. `told`: what the forecast says that the blocks since the last view wrote (None: there is no forecast).
        fn block(&mut self, told: Option<&[(Address, Word, Word)]>) -> Arc<View> {
            let (number, last) = (self.adds(1), self.node.newest().map_or(0, |v| v.round));
            if let Some(all) = told {
                let mut w = Written::new();
                all.iter().for_each(|(a, k, v)| {
                    w.entry(*a).or_default().insert(*k, *v);
                });
                self.node.beliefs.lock().unwrap().push_back((last, number, Arc::new(w)));
            }
            let v = view(&mut self.f);
            assert_eq!(v.number(), number);
            v
        }

        fn set(&mut self, a: Address, k: Word, v: Word) {
            self.w.contracts.get_mut(&a).unwrap().1.insert(k, v);
        }

        /// What is open of the first of them is asked for. (On a slow machine a view may have had no answer in time. Then its far side is left alone
        /// for a while, and by a walk before all others: that one ends with nothing done, and the next is as good.)
        fn walk(&self) -> Option<End> {
            let began = Instant::now();
            loop {
                let end = self.wholes.walk(0, &GO);
                if end != Some(End::Stopped) || began.elapsed() > Duration::from_secs(120) {
                    return end;
                }
            }
        }

        /// What a view says of these slots is what the contract has after the view's own block, or nothing. How many it does not know.
        fn right(&self, v: &View, a: &Address, of: impl Iterator<Item = Word>) -> usize {
            let c = self.chain.lock().unwrap();
            let is = &c.blocks.iter().find(|b| b.1 == v.hash()).expect("a block of the chain").2.contracts[a].1;
            of.filter(|k| {
                let told = v.slot(a, k);
                assert!(told.is_none_or(|x| x == is.get(k).copied().unwrap_or([0; 32])), "slot 0x{} after block {}", hex(k), v.number());
                told.is_none()
            })
            .count()
        }

        /// What `shard_whole` says of the first of them: a number of a group.
        fn count(&self, of: &str, what: &str) -> u64 {
            let one = &self.wholes.json(true)[0];
            rpc::member(rpc::member(one, of).unwrap(), what).unwrap().parse().unwrap()
        }

        /// The door is asked for some slots, each number so far from the one before: so the next views follow them.
        fn follow(&self, a: Address, many: u64, apart: u64) {
            for k in (0..many).map(|i| i * apart) {
                assert!(ask(&self.node, "eth_getStorageAt", &format!("\"0x{}\",\"0x{k:x}\"", hex(&a))).contains(&hex(&n(3 * k + 1))));
            }
        }

        /// How many questions of this kind the far side had since that was last asked.
        fn asked(&self, what: &str) -> usize {
            let mut c = self.chain.lock().unwrap();
            let all = c.asked.len();
            c.asked.retain(|q| !q.starts_with(what));
            all - c.asked.len()
        }
    }

    #[test]
    fn where_the_forecast_knew_what_was_written_every_slot_is_proved_and_nobody_is_asked() {
        const MANY: u64 = 3000;
        let mut t = Trial::new(world(vec![(A, slots(MANY), adds(MANY as u16))]), "", &[What::Contract(A)], pages(), 10_000);
        assert!(t.node.newest().unwrap().slot(&A, &n(7)).is_none());
        assert!(t.wholes.first(0, &GO));
        // (the copy may stand at the block before the view's: the next one has it at its own)
        t.block(Some(&[]));
        t.asked("");
        for i in 0..6u64 {
            // three are written, one is put back to nothing, and one is new
            let told = [(A, n(i), n(900 + i)), (A, n(100 + i), n(1 << 40)), (A, n(200 + i), n(0)), (A, n(MANY + 5 + i), n(i + 1))];
            told.iter().for_each(|(a, k, v)| t.set(*a, *k, *v));
            let v = t.block(Some(&told));
            assert_eq!(t.right(&v, &A, (0..MANY + 20).map(n)), 0);
        }
        assert_eq!([t.count("views", "alone") >= 6, t.count("views", "open") == 0, t.count("walks", "walks") == 0], [true; 3], "{:?}", t.wholes.json(true));
        // a call that reads three thousand slots, a slot that nobody named before, and one that is known to be nothing: no slot is asked for
        assert_eq!(t.asked("debug_"), 0);
        t.asked("");
        let sum: u64 = t.w.contracts[&A].1.iter().filter(|(k, _)| **k < n(MANY)).map(|(_, v)| u64::from_be_bytes(v[24..].try_into().unwrap())).sum();
        let a = hex(&A);
        assert!(ask(&t.node, "eth_call", &format!("{{\"to\":\"0x{a}\"}},\"latest\"")).contains(&hex(&n(sum))));
        assert!(ask(&t.node, "eth_getStorageAt", &format!("\"0x{a}\",\"0x4d2\"")).contains(&hex(&n(3 * 0x4d2 + 1))));
        assert!(ask(&t.node, "eth_getStorageAt", &format!("\"0x{a}\",\"0xffffffff\"")).contains(&hex(&n(0))));
        assert!(t.chain.lock().unwrap().asked.iter().all(|q| q.starts_with("eth_getProof") && q.contains(",[],") || q.starts_with("eth_getCode")), "{:?}", t.chain.lock().unwrap().asked);
        // what such a call read is not followed slot by slot from now on; what was asked for by its number is, as it always was
        let wanted = t.node.wanted.lock().unwrap().get(&A).cloned().unwrap_or_default();
        assert!(wanted.iter().all(|k| [n(0x4d2), n(0xffffffff)].contains(k)), "{} slots", wanted.len());
        // and each block that is still kept at the door is told as it was
        for v in t.node.views.read().unwrap().iter().rev().take(6) {
            assert_eq!(t.right(v, &A, (0..MANY + 20).map(n)), 0, "block {}", v.number());
        }
    }

    #[test]
    fn a_change_that_nobody_foresaw_is_asked_for_and_the_older_value_is_never_told_as_the_newest() {
        const MANY: u64 = 3000;
        let mut t = Trial::new(world(vec![(A, slots(MANY), vec![0])]), "", &[What::Contract(A)], pages(), 10_000);
        t.follow(A, 20, 90);
        assert!(t.wholes.first(0, &GO));
        let before = t.block(None);
        assert_eq!(t.right(&before, &A, (0..MANY).map(n)), 0);
        // one slot was written, and it is told that another was
        t.set(A, n(77), n(5555));
        t.asked("");
        let v = t.block(Some(&[(A, n(78), n(6666))]));
        let not = t.right(&v, &A, (0..MANY).map(n));
        // (what is said to be written the view asks for itself, and what came for that the copy has as well)
        assert!((2..MANY as usize).contains(&not) && v.slot(&A, &n(77)).is_none() && v.slot(&A, &n(78)) == Some(n(3 * 78 + 1)), "{not} are not known");
        // the door has it all the same: with its proof, as any slot that is not held. And the block before as it was
        let at = |t: &Trial, k: u64, tag: &str| ask(&t.node, "eth_getStorageAt", &format!("\"0x{}\",\"0x{k:x}\",\"{tag}\"", hex(&A)));
        assert!(at(&t, 77, "latest").contains(&hex(&n(5555))) && at(&t, 78, "latest").contains(&hex(&n(3 * 78 + 1))));
        assert!(at(&t, 77, &format!("0x{:x}", before.number())).contains(&hex(&n(3 * 77 + 1))));
        // a walk shows what changed, for a few questions, at the same block
        assert_eq!((t.walk(), t.right(&v, &A, (0..MANY).map(n))), (Some(End::Whole), 0));
        assert!(t.count("walks", "walks") == 1 && t.count("walks", "requests") < 6, "{:?}", t.wholes.json(true));
        assert_eq!((t.walk(), t.right(&before, &A, (0..MANY).map(n))), (None, 0));
        // what was asked for at the door is followed: the next change of it is the view's own to prove, with no forecast and no walk
        t.block(None);
        t.set(A, n(77), n(5556));
        let (open, v) = (t.count("views", "open"), t.block(None));
        assert_eq!((t.right(&v, &A, (0..MANY).map(n)), t.count("views", "open")), (0, open), "{:?}", t.wholes.json(true));
    }

    /// Where nobody gives pages a place stays open that no number is found for. It costs a view nothing, and no walk: only what lies there is not known.
    #[test]
    fn a_place_that_no_number_is_found_for_stays_open_and_the_copy_goes_with_the_views_all_the_same() {
        const MANY: u64 = 300;
        // two slots whose keys part after eight nibbles
        let mut seen: std::collections::HashMap<[u8; 4], u64> = Default::default();
        let (a, b) = (1u64 << 40..).find_map(|i| seen.insert(keccak256(&n(i))[..4].try_into().unwrap(), i).map(|j| (n(j), n(i)))).unwrap();
        let mut all = slots(MANY);
        all.extend([(a, n(5)), (b, n(6))]);
        let mut t = Trial::with(world(vec![(A, all, vec![0])]), "", &[What::Contract(A)], Chain::default(), 10_000, |w| w.longest = Duration::from_secs(2));
        t.follow(A, 10, 1);
        assert!(t.wholes.first(0, &GO));
        t.block(None);
        let (known, same) = (|t: &Trial, v: &View| (t.right(v, &A, (0..MANY).map(n)), t.right(v, &A, [a, b].into_iter())), t.count("views", "same"));
        for i in 0..6u64 {
            // nothing was written; and then one of the slots that the views hold
            let v = t.block(None);
            assert_eq!(known(&t, &v), (0, 2));
            t.set(A, n(i), n(900 + i));
            let v = t.block(None);
            assert_eq!(known(&t, &v), (0, 2), "{i}: {:?}", t.wholes.json(true));
        }
        assert_eq!([t.count("views", "same") - same, t.count("views", "alone") + t.count("views", "shown"), t.count("views", "open")], [6, 6, 0], "{:?}", t.wholes.json(true));
        assert_eq!(t.walk(), Some(End::TooDeep(1)));
        let all = t.wholes.json(false).remove(0);
        assert!(all.contains("\"is\":\"open\",\"slots\":300,") && all.contains(",\"open\":1,\"whole_at\":0,"), "{all}");
        // what lies there the door has with its proof, as any slot that is not held. The view follows it from then on, and by that proof the copy has both:
        // leaves as small as these are written into the node above them
        assert!(ask(&t.node, "eth_getStorageAt", &format!("\"0x{0}\",\"0x{1}\"", hex(&A), hex(&a))).contains(&hex(&n(5))));
        t.block(None);
        let v = t.block(None);
        assert_eq!((known(&t, &v), v.slot(&A, &a), v.copied(&A, &a)), ((0, 0), Some(n(5)), Some(n(5))), "{:?}", t.wholes.json(true));
    }

    /// Whoever takes a contract has its copy for long at a time, while much comes. No view waits for that, nor whoever reads a slot or asks how it stands.
    #[test]
    fn a_view_does_not_wait_for_a_copy_that_is_still_being_taken() {
        const MANY: u64 = 300;
        let mut t = Trial::new(world(vec![(A, slots(MANY), vec![0])]), "", &[What::Contract(A)], pages(), 10_000);
        assert!(t.wholes.first(0, &GO));
        let before = t.block(None);
        let (copy, has, over, long) = (t.wholes.taking(0), AtomicBool::new(false), AtomicBool::new(false), Duration::from_secs(20));
        std::thread::scope(|s| {
            s.spawn(|| {
                let _copy = copy.lock().unwrap();
                has.store(true, Relaxed);
                let since = Instant::now();
                while !over.load(Relaxed) && since.elapsed() < long {
                    std::thread::sleep(Duration::from_millis(2));
                }
            });
            while !has.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let since = Instant::now();
            let (v, said) = (t.block(None), t.wholes.json(true).remove(0));
            // (it was not there for that block, so it tells nothing of it; and nothing of the one before while it is not to be had)
            let not = [&v, &before].map(|v| t.right(v, &A, (0..MANY).map(n)));
            let took = since.elapsed();
            over.store(true, Relaxed);
            assert!(took < long && said.contains("\"is\":\"taking\",\"slots\":300,"), "{took:?}: {said}");
            assert_eq!(not, [MANY as usize; 2]);
        });
        assert_eq!(t.right(&before, &A, (0..MANY).map(n)), 0);
        let v = t.block(None);
        assert_eq!(t.right(&v, &A, (0..MANY).map(n)), 0);
    }

    /// Whatever the forecast says, be it nothing, half of it or wrong, and whoever walks meanwhile.
    #[test]
    fn a_slot_is_told_as_it_is_after_the_block_that_is_asked_about_or_not_at_all() {
        const MANY: u64 = 1200;
        let mut t = Trial::new(world(vec![(A, slots(MANY), vec![0])]), "", &[What::Contract(A)], pages(), 10_000);
        t.follow(A, 20, 1);
        assert!(t.wholes.first(0, &GO));
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut r = |n: u64| {
            (x ^= x << 13, x ^= x >> 7, x ^= x << 17);
            (x >> 11) % n
        };
        let (mut last, mut walked) = (BTreeSet::new(), 0);
        for i in 0..70 {
            let mut told = Vec::new();
            for _ in 0..r(10) {
                let (k, v) = (n(r(MANY + 200)), n(if r(4) == 0 { 0 } else { 1 + r(1 << 40) }));
                t.set(A, k, v);
                last.insert(k);
                match r(10) {
                    0 => {}
                    1 => told.push((A, k, n(r(99)))),
                    _ => told.push((A, k, v)),
                }
            }
            if r(6) == 0 {
                // (one that was not written)
                told.push((A, n(r(MANY)), n(r(99))));
            }
            let v = t.block(if r(5) == 0 { None } else { Some(&told) });
            t.right(&v, &A, (0..MANY + 200).map(n));
            if r(3) == 0 {
                walked += t.walk().map_or(0, |end| {
                    assert_eq!(end, End::Whole, "{:?}", t.wholes.json(true));
                    1
                });
                assert_eq!(t.right(&v, &A, (0..MANY + 200).map(n)), 0, "{i}");
            }
            for v in t.node.views.read().unwrap().iter() {
                t.right(v, &A, last.iter().copied());
            }
        }
        assert!(walked > 3 && t.count("views", "alone") > 5 && t.count("views", "open") > 5, "{walked}: {:?}", t.wholes.json(true));
    }

    #[test]
    fn a_chain_that_turned_and_a_feed_that_stopped_are_a_walk_and_no_more() {
        const MANY: u64 = 3000;
        let mut t = Trial::new(world(vec![(A, slots(MANY), vec![0])]), "", &[What::Contract(A)], pages(), 10_000);
        t.follow(A, 20, 90);
        assert!(t.wholes.first(0, &GO));
        let was = t.w.clone();
        (0..5).for_each(|i| t.set(A, n(i * 100), n(1)));
        let told: Vec<_> = (0..5).map(|i| (A, n(i * 100), n(1))).collect();
        let v = t.block(Some(&told));
        assert_eq!(t.right(&v, &A, (0..MANY).map(n)), 0);
        // the last block is another: what was written in the one that is gone was not, and something else was
        t.chain.lock().unwrap().blocks.pop();
        t.w = was;
        t.set(A, n(2999), n(2));
        let number = t.adds(1);
        assert_eq!(number, v.number());
        let other = view(&mut t.f);
        assert!(other.number() == number && other.hash() != v.hash());
        let not = t.right(&other, &A, (0..MANY).map(n));
        assert!((6..MANY as usize).contains(&not), "{not}");
        assert_eq!((t.walk(), t.right(&other, &A, (0..MANY).map(n))), (Some(End::Whole), 0));
        // nothing is heard while forty blocks are made
        for i in 0..40 {
            t.set(A, n(i * 70 + 1), n(9 + i));
            t.chain.lock().unwrap().add(t.w.clone());
        }
        let v = t.block(None);
        assert_eq!(v.number(), number + 41);
        assert!((40..MANY as usize).contains(&t.right(&v, &A, (0..MANY).map(n))));
        t.asked("");
        assert_eq!((t.walk(), t.right(&v, &A, (0..MANY).map(n))), (Some(End::Whole), 0));
        assert!(t.asked("eth_getProof") + t.asked("debug_") < 20);
    }

    /// A walk that finds the copy's block too old for its far side goes to the newest: the views come to that a moment later.
    #[test]
    fn a_copy_that_is_ahead_of_the_views_waits_for_them() {
        const MANY: u64 = 3000;
        let mut t = Trial::new(world(vec![(A, slots(MANY), vec![0])]), "", &[What::Contract(A)], pages(), 10_000);
        t.follow(A, 20, 90);
        assert!(t.wholes.first(0, &GO));
        t.block(None);
        t.set(A, n(1), n(11));
        let v = t.block(None);
        std::thread::sleep(Duration::from_millis(500));
        t.set(A, n(2), n(22));
        let number = t.adds(1);
        assert_eq!(t.walk(), Some(End::Whole));
        let one = &t.wholes.json(true)[0];
        assert_eq!(rpc::member(one, "block"), Some(&*number.to_string()), "{one}");
        // (what the view's block had there is not known, but for what was right when the copy left it)
        assert!((1..MANY as usize).contains(&t.right(&v, &A, (0..MANY).map(n))) && v.slot(&A, &n(1)).is_none());
        t.wholes.view(None, &v, &[], None);
        assert_eq!(t.count("views", "later"), 1);
        let v = view(&mut t.f);
        assert_eq!((v.number(), t.right(&v, &A, (0..MANY).map(n))), (number, 0));
    }

    /// Two at once, one of them without a slot; one that is too large for this; and a far side that gives no pages. Each on its own thread, as the
    /// service has them, while blocks come that nobody foresees.
    #[test]
    fn several_are_taken_and_followed_beside_the_views_and_one_too_large_is_let_be() {
        let (c, large) = ([0xcc; 20], [0xdd; 20]);
        let w = world(vec![(A, slots(800), vec![0]), (B, Slots::new(), vec![0]), (c, slots(300), vec![0]), (large, slots(5000), vec![0])]);
        let mut t = Trial::new(w, "", &[A, B, c, large].map(What::Contract), Chain::default(), 1500);
        t.wholes.begin(&GO);
        let (began, mut i) = (Instant::now(), 0u64);
        let is = |t: &Trial, k: usize, what: &str| rpc::member(&t.wholes.json(true)[k], "is") == Some(&*format!("\"{what}\""));
        while !(is(&t, 3, "too large") && t.count("walks", "walks") > 1 && is(&t, 0, "whole") && is(&t, 1, "whole") && is(&t, 2, "whole")) {
            assert!(began.elapsed() < Duration::from_secs(240), "{:?}", t.wholes.json(true));
            i += 1;
            if i.is_multiple_of(8) {
                t.set(A, n(i % 800), n(i));
                t.set(c, n(i % 300), n(i));
            }
            let v = t.block(None);
            t.right(&v, &A, (0..800).map(n));
            t.right(&v, &c, (0..300).map(n));
            t.right(&v, &large, (0..50).map(n));
            std::thread::sleep(Duration::from_millis(60));
        }
        let v = t.block(None);
        assert_eq!([v.slot(&B, &n(5)), v.slot(&large, &n(5))], [Some(n(0)), None]);
        // what is not held whole is answered as it always was
        assert!(ask(&t.node, "eth_getStorageAt", &format!("\"0x{}\",\"0x5\"", hex(&large))).contains(&hex(&n(16))));
        assert!(t.wholes.json(true)[3].contains("\"slots\":0,") && t.wholes.lacks(&large).is_some_and(|(code, why)| code == -32001 && why.contains("more than 1500 are not taken")));
    }

    /// The keys of two slots part so late that none is found that leads there: these two are not known. What changes elsewhere is, though all of the contract is open
    /// until it is asked for.
    #[test]
    fn a_place_that_no_key_leads_to_does_not_hide_what_changes_around_it() {
        let ((a, b), mut s) = (alike(1000), slots(300));
        s.extend([(n(a), n(5)), (n(b), n(6))]);
        let taken = |follow: u64| {
            let slow = |w: &mut Wholes| (w.longest, w.pause) = (Duration::from_millis(500), Duration::from_secs(20));
            let mut t = Trial::with(world(vec![(A, s.clone(), vec![0])]), "", &[What::Contract(A)], Chain::default(), 10_000, slow);
            t.follow(A, follow, 1);
            t.block(None);
            // (both are among the first numbers that are tried for a key: these are over before the place is wanted)
            while t.taker.tried() <= b {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(t.wholes.first(0, &GO));
            t
        };
        let all = || (0..300).chain([a, b]).map(n);
        let mut t = taken(0);
        let v = t.block(None);
        assert_eq!(t.right(&v, &A, all()), 2, "{:?}", t.wholes.json(true));
        for i in 1..4 {
            t.set(A, n(7 * i), n(i));
            let v = t.block(None);
            assert_eq!(t.right(&v, &A, all()), 302, "nobody foresaw it, and nobody follows a slot of it");
            // (on a slow machine the far side may rest for a while)
            let began = Instant::now();
            while t.right(&v, &A, all()) > 2 {
                assert!(began.elapsed() < Duration::from_secs(60), "{:?}", t.wholes.json(true));
                t.wholes.walk(0, &GO);
            }
        }
        // where no more is open than that no walk begins for a while
        while !matches!(t.wholes.walk(0, &GO), None | Some(End::TooDeep(1))) {}
        assert_eq!(t.wholes.walk(0, &GO), None);
        // where the views follow a slot of it they have the root's node: so what they know to have changed is all that did, and nobody is asked
        let mut t = taken(1);
        for i in 1..4 {
            t.set(A, n(0), n(10 + i));
            let v = t.block(None);
            assert_eq!(t.right(&v, &A, all()), 2, "{:?}", t.wholes.json(true));
        }
        assert_eq!(t.count("walks", "requests"), 0);
    }

    /// Each block changes some slots of it that nobody foresaw, and to see which takes some questions, each as long as a block: whenever it is looked at
    /// something is open.
    #[test]
    fn a_contract_that_is_never_whole_is_of_use_all_the_same_and_is_not_asked_for_without_end() {
        const MANY: u64 = 1500;
        let mut t = Trial::with(world(vec![(A, slots(MANY), vec![0])]), "", &[What::Contract(A)], Chain::default(), 10_000, |w| w.longest = Duration::from_secs(2));
        // (the views have the ways to these slots, and so they see where something changed)
        t.follow(A, 40, 37);
        t.block(None);
        t.chain.lock().unwrap().halts = Duration::from_millis(100);
        let mut i = 0;
        let mut goes = |t: &mut Trial, what: fn(&Wholes) -> bool| {
            let (w, began) = (t.wholes.clone(), Instant::now());
            let does = std::thread::spawn(move || what(&w));
            while !does.is_finished() {
                assert!(began.elapsed() < Duration::from_secs(90), "{:?}", t.wholes.json(true));
                i += 1;
                (0..3).for_each(|k| t.set(A, n((i * 41 + k * 500) % MANY), n(i)));
                let v = t.block(None);
                t.right(&v, &A, (0..MANY).map(n));
            }
            does.join().unwrap()
        };
        assert!(goes(&mut t, |w| w.first(0, &GO)), "it is held, though not all of it");
        let before = (t.count("walks", "requests"), t.count("walks", "failed"));
        assert!(goes(&mut t, |w| w.walk(0, &GO).is_some()));
        let after = (t.count("walks", "requests"), t.count("walks", "failed"));
        assert!(after.0 - before.0 <= after.1 - before.1 + 10, "{:?}", t.wholes.json(true));
        // (what is open at the newest block is fetched as any slot that is not held)
        let v = t.node.newest().unwrap();
        assert!(t.right(&v, &A, (0..MANY).map(n)) < MANY as usize / 2, "{:?}", t.wholes.json(true));
    }

    /// A pool with a tick spacing of 10 whose price is 1: 10^12 of liquidity in range, and ticks in use, each with what crossing it adds. Its slots are
    /// for its price, its liquidity, its ticks, its bitmap.
    fn laid([price, liquidity, of_ticks, bitmap]: [Word; 4], ticks: &[(i32, i128)]) -> Slots {
        let of_map = |key: i32, at: &Word| keccak256(&[crate::uni::int_word(key as i64), *at].concat());
        let mut slot0 = [0u8; 32];
        slot0[19] = 1;
        let mut all: Slots = [(price, slot0), (liquidity, n(1_000_000_000_000))].into();
        for (t, net) in ticks {
            let c = t.div_euclid(10);
            all.entry(of_map(c.div_euclid(256), &bitmap)).or_insert([0; 32])[31 - c.rem_euclid(256) as usize / 8] |= 1 << (c.rem_euclid(256) % 8);
            let mut info = [0u8; 32];
            info[..16].copy_from_slice(&net.to_be_bytes());
            info[16..].copy_from_slice(&net.unsigned_abs().to_be_bytes());
            all.insert(of_map(*t, &of_ticks), info);
        }
        all
    }

    /// One of v3's.
    fn pool(ticks: &[(i32, i128)]) -> Slots {
        laid([n(0), n(4), n(5), n(6)], ticks)
    }

    /// What the node of whole contracts would say of the first pool of the list after a view's block, holding all of its contract.
    fn whole(t: &Trial, v: &View, width: i32) -> String {
        let pools = t.node.pools().unwrap();
        let d = &pools.0.defs[0];
        let mut c = Contract::new(d.holder);
        t.chain.lock().unwrap().blocks.iter().find(|b| b.1 == v.hash()).unwrap().2.contracts[&d.holder].1.iter().for_each(|(k, v)| {
            c.set_slot(k, v);
        });
        format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}}", rpc::deep_json(d, &c, (v.number(), &v.hash(), v.head.block.time), width, &pools.1))
    }

    #[test]
    fn a_pool_that_is_held_whole_is_told_with_its_ticks_and_its_depth_as_the_node_of_whole_contracts_tells_it() {
        let ticks: Vec<(i32, i128)> = (1..=12).flat_map(|i| [(-15 * i * 10, 7_000_000_000 * i as i128), (15 * i * 10, -7_000_000_000 * i as i128)]).collect();
        let list = format!("0x{}=v3-A-B-500\n0x{}\n", hex(&A), hex(&B));
        let mut t = Trial::new(world(vec![(A, pool(&ticks), vec![0]), (B, slots(3), vec![0])]), &list, &[What::Contract(A)], pages(), 10_000);
        let a = format!("\"0x{}\"", hex(&A));
        assert!(ask(&t.node, "shard_pool", &a).contains("-32010"), "it is not taken yet");
        assert!(t.wholes.first(0, &GO));
        let v = t.block(None);
        let told = ask(&t.node, "shard_pool", &a);
        assert_eq!(told, whole(&t, &v, 2000));
        assert!(told.contains("\"width\":2000,\"ticks\":[[-1800,\"84000000000\"],[-1650,") && told.contains("[1800,\"-84000000000\"]],\"depth\":[{\"bp\":1,"), "{told}");
        assert_eq!(ask(&t.node, "shard_pool", "\"v3-A-B-500\",\"400\""), whole(&t, &v, 400));
        // somebody opens a position that nobody foresaw, far from the ticks that the views follow: until it is seen the pool is told as it was a
        // moment before, by that block's name
        let far = pool(&ticks.iter().copied().chain([(-30_000, 9), (30_000, -9)]).collect::<Vec<_>>());
        t.w.contracts.get_mut(&A).unwrap().1 = far.clone();
        let newer = t.block(None);
        assert!(t.right(&newer, &A, far.into_keys()) > 0, "{:?}", t.wholes.json(true));
        assert_eq!(ask(&t.node, "shard_pool", &format!("{a},\"40000\"")), whole(&t, &v, 40_000));
        // and where that is long ago what lacks is asked for, with its proof
        t.node.views.write().unwrap().retain(|x| x.number() == newer.number());
        assert_eq!(ask(&t.node, "shard_pool", &format!("{a},\"40000\"")), whole(&t, &newer, 40_000));
        assert!(whole(&t, &newer, 40_000).contains("[30000,\"-9\"]"));
        // who is no pool of this kind, or is not held whole
        for (params, code) in [("", "-32602"), ("\"v3-NONE\"", "-32001"), (&*format!("\"0x{}\"", hex(&B)), "-32001")] {
            assert!(ask(&t.node, "shard_pool", params).contains(code), "{params}");
        }
    }

    /// Its fee is none of those whose tick spacing everybody knows, and its name does not say it: without it a pool looks like one that has no ticks. Its code
    /// says it, at the view's own block; and what the copy has at another block says nothing of this one.
    #[test]
    fn a_pool_whose_tick_spacing_nobody_knows_is_told_as_its_code_says_it_or_not_at_all() {
        // it returns ten, whatever it is asked; and one that returns nothing
        const TEN: &[u8] = &[0x60, 10, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3];
        let (with, without) = (pool(&[(-600, 7), (600, -7)]), pool(&[]));
        let (list, a) = (format!("0x{}=v3-A-B-300", hex(&A)), format!("\"0x{}\"", hex(&A)));
        for (code, order) in [TEN, &[0]].into_iter().flat_map(|c| [0, 1, 2].map(|o| (c, o))) {
            // at the view's block it has ticks, and at the copy's it had none: that is a later one; or one before; or the copy went with the view, and it is known
            // that something changed, but not what
            let (first, then) = if order == 0 { (&with, &without) } else { (&without, &with) };
            let mut t = Trial::new(world(vec![(A, first.clone(), code.to_vec())]), &list, &[What::Contract(A)], pages(), 10_000);
            let mut v = t.node.newest().unwrap();
            if order == 2 {
                assert!(t.wholes.first(0, &GO));
            }
            t.w.contracts.get_mut(&A).unwrap().1 = then.clone();
            if order == 0 {
                t.adds(2);
            } else {
                v = t.block(None);
            }
            if order < 2 {
                assert!(t.wholes.first(0, &GO));
            }
            // (else a view of a moment ago might be told, of which all is known)
            t.node.views.write().unwrap().retain(|x| x.number() == v.number());
            let (one, told) = (t.wholes.json(true).remove(0), ask(&t.node, "shard_pool", &a));
            let at: u64 = rpc::member(&one, "block").unwrap().parse().unwrap();
            assert_eq!((at.cmp(&v.number()) as i8, one.contains("\"is\":\"open\"")), ([1, -1, 0][order], order == 2), "{one}");
            if code == TEN {
                assert_eq!(told, whole(&t, &v, 2000));
                assert!(told.contains("\"ticks\":[[-600,\"7\"],[600,\"-7\"]]"), "{told}");
            } else {
                assert!(told.contains("-32001") && told.contains("0xADDRESS=v3-A-B-FEE-SPACING"), "{told}");
            }
        }
    }

    /// What it takes of what a swap pays is in a slot of its own there, and part of what is told of a pool.
    #[test]
    fn a_pancakeswap_pool_is_told_with_what_the_protocol_takes() {
        // (as Uniswap's, but all after the first slot is one later)
        let mut s = laid([n(0), n(5), n(6), n(7)], &[(-600, 7), (600, -7)]);
        s.insert(n(1), n(0x0c80_0c80));
        let mut t = Trial::new(world(vec![(A, s, vec![0])]), &format!("0x{}=pancake3-A-B-500", hex(&A)), &[What::Contract(A)], pages(), 10_000);
        t.block(None);
        let v = t.block(None);
        let told = ask(&t.node, "shard_pools", "");
        assert!(told.contains(&format!("\"block\":{}", v.number())) && told.contains("\"pancake\":true") && told.contains("\"liquidity\":\"1000000000000\"") && told.contains("\"protocolFee\":209718400,"), "{told}");
        assert!(t.wholes.first(0, &GO));
        let v = t.block(None);
        assert_eq!(ask(&t.node, "shard_pool", "\"pancake3-A-B-500\""), whole(&t, &v, 2000));
        assert!(whole(&t, &v, 2000).contains("\"protocolFee\":209718400,"));
    }

    /// The views themselves hold all that the pool's layout names, however far from the price: so the depth is of all ticks, and a swap finds what it reads.
    #[test]
    fn a_v4_pool_is_whole_inside_a_pool_manager_that_is_not() {
        let id = [0x1d; 32];
        let base = keccak256(&[id, n(6)].concat());
        let plus = |i: u8| {
            let mut w = base;
            w[31] = w[31].checked_add(i).expect("no carry with this id");
            w
        };
        let slots_of = |ticks: &[(i32, i128)]| laid([base, plus(3), plus(4), plus(5)], ticks);
        let mut ticks: Vec<(i32, i128)> = (1..=40).flat_map(|i| [(-2000 * i, 7_000_000 * i as i128), (2000 * i, -7_000_000 * i as i128)]).collect();
        // (one from end to end, as many are)
        ticks.extend([(-887_270, 3), (887_270, -3)]);
        let w = world(vec![(M, slots_of(&ticks).into_iter().chain(slots(2000)).collect(), vec![0]), (A, slots(9), vec![0])]);
        let pool = format!("\"0x{}\"", hex(&id));
        // without `--whole` the views have what is near the price
        let list = format!("v4:0x{}=v4-A-B-500-10", hex(&id));
        let mut t = Trial::new(w.clone(), &list, &[What::Contract(A)], pages(), 10_000);
        (0..6).for_each(|_| drop(t.block(None)));
        let few = t.node.newest().unwrap().slots();
        assert!(ask(&t.node, "shard_pool", &pool).contains("-32001"));
        // with it all: some hundred words of its bitmap and its ticks, a few views later
        let mut t = Trial::new(w, &list, &[What::Pool(id)], pages(), 10_000);
        let is = |t: &Trial| t.node.whole_json(true).unwrap();
        for _ in 0..12 {
            t.block(None);
        }
        assert!(is(&t).contains(&format!("[{{\"pool\":{pool},\"name\":\"v4-A-B-500-10\",\"is\":\"whole\",\"slots\":")) && is(&t).contains("\"lacks\":0,") && Val::parse(is(&t).as_bytes()).is_some(), "{}", is(&t));
        let v = t.node.newest().unwrap();
        assert!((600..2000).contains(&v.slots()) && few < 60, "{} slots, and {few} without", v.slots());
        let all = ALL;
        assert_eq!(ask(&t.node, "shard_pool", &format!("{pool},\"{all}\"")), whole(&t, &v, all));
        assert!(whole(&t, &v, all).contains("[[-887270,\"3\"],[-80000,\"280000000\"],[-78000,"));
        // one more position far away: its place in the bitmap is seen with the next view, and its ticks with the one after. Until then the pool is told
        // as it was a moment before
        ticks.extend([(-500_000, 5), (500_000, -5)]);
        t.w.contracts.get_mut(&M).unwrap().1.extend(slots_of(&ticks));
        let newer = t.block(None);
        assert_eq!(ask(&t.node, "shard_pool", &format!("{pool},\"{all}\"")), whole(&t, &v, all));
        assert!(is(&t).contains("\"is\":\"taking\"") && is(&t).contains("\"lacks\":6,"), "{}", is(&t));
        // (or, where that is long ago, what lacks is asked for)
        t.node.views.write().unwrap().retain(|x| x.number() == newer.number());
        assert_eq!(ask(&t.node, "shard_pool", &format!("{pool},\"{all}\"")), whole(&t, &newer, all));
        let v = t.block(None);
        assert!(is(&t).contains("\"lacks\":0,") && ask(&t.node, "shard_pool", &format!("{pool},\"{all}\"")) == whole(&t, &v, all));
        // and nothing of it is let go when the price has gone far away
        t.f.left = Duration::from_millis(100);
        let mut slot0 = t.w.contracts[&M].1[&base];
        slot0[9..12].copy_from_slice(&100_000i32.to_be_bytes()[1..]);
        t.set(M, base, slot0);
        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(40));
            t.block(None);
        }
        assert!(is(&t).contains("\"is\":\"whole\"") && ask(&t.node, "shard_pool", &format!("{pool},\"{all}\"")).contains("[887270,\"-3\"]"), "{}", is(&t));
    }

    #[test]
    fn without_the_flag_the_door_and_the_status_are_what_they_were() {
        let w = world(vec![(A, slots(10), vec![0])]);
        let (chain, heads) = (Arc::new(Mutex::new(Chain::default())), Arc::new(Heads::default()));
        let plain = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        for m in ["shard_whole", "shard_pool"] {
            assert_eq!(ask(&plain, m, "\"0x00\""), format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{{\"code\":-32601,\"message\":\"{m}: not a method of this node\"}}}}"));
        }
        chain.lock().unwrap().add(w.clone());
        heads.say(said(&chain, vec![]));
        let mut f = follower(plain.clone(), vec![A]);
        let v = view(&mut f);
        assert!(v.whole.is_none() && v.copied(&A, &n(1)).is_none() && f.say().ends_with("\"send\":[]}"), "{}", f.say());
        // with it there is one member more at the end of the status, and one method that says all
        let t = Trial::new(w, "", &[What::Contract(A)], pages(), 10_000);
        let (short, all) = (t.f.say(), ask(&t.node, "shard_whole", ""));
        assert!(short.contains("\"send\":[],\"whole\":[{\"address\":\"0xaaaa") && short.contains("\"is\":\"taking\",\"slots\":0,\"block\":0,\"open\":0,\"whole_at\":0,\"views\":{\"same\":0,") && short.ends_with(",\"taken\":{\"requests\":0,\"received\":0,\"took_ms\":0}}]}"), "{short}");
        assert!(all.contains("\"root\":\"0x") && all.contains("\"taken\":{\"address\":\"0xaaaa"), "{all}");
        assert!([&short, &all].iter().all(|j| Val::parse(j.as_bytes()).is_some()));
    }

    #[test]
    fn what_is_to_be_held_whole_is_a_contract_or_a_pool_in_the_pool_manager_and_not_that_one() {
        let of = |w: &str| Args::of(format!("part --chain base {w}").split_whitespace().map(str::to_string));
        let read = crate::args::read_in(include_str!("whole.rs"));
        assert!(read.contains("--whole") && read.iter().all(|f| VALUED.contains(f) || SWITCHES.contains(f)), "{read:?}");
        let (a, b) = (format!("0x{}", hex(&A)), format!("0x{}", hex(&B)));
        for (w, why) in [("--whole 0x12".to_string(), "0xADDRESS"), (format!("--whole {a} --whole {a}=v3-X-Y-500"), "named twice"), (format!("--manager {a} --whole {a}"), "that is the PoolManager"), (format!("--whole v4:0x{}", "1d".repeat(32)), "with --manager"), ("--whole-most 5".into(), "with --whole")] {
            assert!(flags_ok(&of(&w)).is_err_and(|e| e.contains(why)), "{w}");
        }
        let c = format!("v4:0x{}", "1d".repeat(32));
        let both = of(&format!("--manager 0x{} --whole {a} --whole {b}=v3-X-Y-500 --whole {c} --whole-most 5", "11".repeat(20)));
        assert_eq!((flags_ok(&both), named(&both).unwrap()), (Ok(()), vec![(What::Contract(A), a.clone()), (What::Contract(B), format!("{b}=v3-X-Y-500")), (What::Pool([0x1d; 32]), c.clone())]));
        // one that the list has already, with its pool's name, stays as it is there
        let mut list = format!("{a}=v3-P-Q-3000\n{b}\n{c}=v4-X-Y-500-10\n");
        listed(&both, &mut list);
        let all = format!("{a}=v3-P-Q-3000\n{b}\n{c}=v4-X-Y-500-10\n\n{b}=v3-X-Y-500");
        assert_eq!(list, all);
        listed(&of(&format!("--whole {a}=v3-X-Y-500")), &mut list);
        assert_eq!(list, all, "a pool has one name, and is told once");
    }

    /// The ticks of a pool are found by how far apart they are. A pool in the PoolManager of which that is not known would be told as one that is being taken, for
    /// ever.
    #[test]
    fn a_v4_pool_is_held_whole_only_if_it_is_known_how_far_apart_its_ticks_are() {
        let (a, id) = (format!("0x{}", hex(&A)), format!("v4:0x{}", "1d".repeat(32)));
        let of = |whole: &str, list: &str| {
            let a = Args::of(format!("part --chain base --manager 0x{} --whole {whole}", hex(&M)).split_whitespace().map(str::to_string));
            let mut list = list.to_string();
            listed(&a, &mut list);
            to_hold(&a, &list, &M, &Tokens::default()).map(|(c, p)| (c.iter().map(|x| x.2.as_ref().and_then(Def::known_spacing)).collect::<Vec<_>>(), p.len()))
        };
        assert_eq!(of(&id, &format!("{id}=v4-A-B-500-10")), Ok((vec![], 1)));
        assert_eq!(of(&format!("{id}=v4-A-B-500-10"), ""), Ok((vec![], 1)));
        // one with hooks, as the lists name it; and it is the list's name that counts, so there it is to be mended
        for whole in [id.clone(), format!("{id}=v4-A-B-0-60")] {
            assert!(of(&whole, &format!("{id}=v4-A-B-0-k12ab34cd")).is_err_and(|e| e.contains("v4:0x1d1d") && e.contains("its line there") && e.contains("=v4-A-B-FEE-SPACING")));
        }
        assert!(of(&id, "").is_err_and(|e| e.contains("which pool that is")));
        // one of the v3 kind may say it in its name, or it is asked itself; and any contract may be held
        assert_eq!([of(&a, &format!("{a}=v3-A-B-300-7")), of(&a, &format!("{a}=v3-A-B-300")), of(&a, &a)], [Ok((vec![Some(7)], 0)), Ok((vec![None], 0)), Ok((vec![None], 0))]);
    }
}
