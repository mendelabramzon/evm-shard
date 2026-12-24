//! Polygon PoS for `run --network 137`: who may make a block, and which blocks are final -- Heimdall's word, proved.
//!
//! Bor's own state does not say whose turn it is (its validator contract is no longer written to since the upgrade called Rio);
//! Heimdall's does ([`shard_polygon`]). Its public nodes are asked for its newest signed header and for the few things under
//! it that are wanted here: the last spans, the last milestone. Which node says so is all the same: every answer is held to
//! what two thirds of the stake signed, from one header of Heimdall's that is trusted. A node can only be silent, or say what
//! was true a while ago (how old it is, is told): for each round it is asked a bounded number of questions, and then the next.
//!
//! The trusted header: `--trust HEIGHT:0xHASH`; or, if none is given, what two nodes at the least say -- which is said in the
//! log, and by the door. `--trust-file` keeps the last header that was proved from it, and the next run goes on from there: a
//! header can be a beginning only for as long as those who signed after it have a stake to lose.

use crate::args::Args;
use crate::attest::agreed;
use crate::board::{Not, Rule};
use crate::hex::{hex, short, unhex};
use crate::run::STOP;
use crate::trust::{self, point, written, Point};
use crate::web::Kept;
use shard_base::header::Header;
use shard_base::json::Val;
use shard_polygon::{count_key, last_span_key, milestone_key, number, sealer, span_key, Light, Milestone, Root, Span, Spans, Wrong, CHAIN, LOCKED};
use std::collections::HashSet;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Public nodes of Heimdall's (2026-12-24), of two houses.
const NODES: [&str; 2] = ["https://tendermint-api.polygon.technology", "https://polygon-heimdall-rpc.publicnode.com"];
const WAIT: Duration = Duration::from_secs(8);
const MAX: usize = 1 << 20;
/// Heimdall is asked this often (some 11 KB each time), the nodes in turn; and when a block is sealed by one whose turn it is
/// not as far as is known here, sooner: after this long at the least.
const EVERY: Duration = Duration::from_secs(6);
const SOONER: Duration = Duration::from_millis(1500);
/// The trusted header kept in the file is made newer this often.
const KEEP: Duration = Duration::from_secs(60);
/// A block whose time is this many seconds ahead of the clock does not stand yet (Bor's own nodes allow as much).
const AHEAD: u64 = 30;
/// Nor does one whose number is greater than the last final one's by more than this and a block for each second since: whoever's
/// turn it is could seal one that the chain comes to in hours (they come every 1.5 s, the final ones a few seconds behind).
const FAR: u64 = 300;
/// From one header of Heimdall's to its newest there are no more than so many between that are asked for in one round: the way is
/// halved each time, and one that is as long as a header may be old is some 45,000 of them.
const BETWEEN: usize = 64;
/// A header of Heimdall's older than this (seconds) is said to be old.
const STALE: u64 = 60;

/// What is known, for whoever judges a block or asks.
#[derive(Default)]
struct Known {
    spans: Spans,
    /// How often there was a new one.
    version: u64,
    last: Option<Milestone>,
    /// Heimdall's newest signed header that was seen: its height and its time; its validators.
    head: (u64, u64),
    validators: usize,
    /// Where it began: `HEIGHT:0xHASH`, and by whose word.
    from: String,
    by: String,
    /// The last thing that went wrong.
    why: String,
}

struct Heimdall {
    known: Mutex<Known>,
    /// Somebody sealed a block whose turn it is not, as far as is known.
    doubt: Mutex<bool>,
    ask: Condvar,
}

/// The nodes to be asked, each host once: one that is named twice would agree with itself.
fn nodes(given: &[&str]) -> Result<Vec<Node>, String> {
    let (mut hosts, mut all) = (HashSet::new(), Vec::new());
    for n in given {
        if hosts.insert(crate::web::parse(n)?.host.trim_end_matches('.').to_lowercase()) {
            all.push(Node(Kept::new(n)?));
        }
    }
    Ok(all)
}

/// `--trust HEIGHT:0xHASH`, `--trust-file FILE`, `--heimdall URL` (a node's CometBFT RPC, once or more; else two public ones).
pub fn rule(a: &Args) -> Result<Box<dyn Rule>, String> {
    let given = a.all("--heimdall");
    let asked = nodes(if given.is_empty() { &NODES[..] } else { &given[..] })?;
    let trusted = a.get("--trust").map(|s| point(s).ok_or("--trust: a header of Heimdall's is HEIGHT:0xHASH")).transpose()?;
    let start = Start { file: a.get("--trust-file").map(str::to_string), given: trusted };
    let h = Arc::new(Heimdall { known: Mutex::default(), doubt: Mutex::new(false), ask: Condvar::new() });
    let of = h.clone();
    std::thread::Builder::new().name("heimdall".into()).spawn(move || follow(&of, asked, start)).map_err(|e| e.to_string())?;
    Ok(Box::new(Turns(h)))
}

struct Turns(Arc<Heimdall>);

impl Rule for Turns {
    fn judge(&self, h: &Header, now: u64) -> Result<(), Not> {
        let who = sealer(h).map_err(|e| Not::Ever(e.into()))?;
        let (Some(n), Some(time)) = (h.number(), h.time()) else { return Err(Not::Ever("no number or no time".into())) };
        if time > now + AHEAD {
            return Err(Not::Yet(format!("its time is {} s ahead of the clock here", time - now)));
        }
        let k = self.0.known.lock().unwrap();
        if let Some(m) = k.last.filter(|m| n > m.last.saturating_add(FAR + now.saturating_sub(m.time))) {
            return Err(Not::Yet(format!("the chain cannot have come to it: #{} was final {} s ago", m.last, now.saturating_sub(m.time))));
        }
        let why = match k.spans.of(n) {
            Some(s) if s.producers.contains(&who) => return Ok(()),
            Some(s) => format!("sealed by 0x{}, and it is the turn of 0x{} (span {})", hex(&who), hex(&s.producers[0]), s.id),
            None => "whose turn it is is not known".to_string(),
        };
        drop(k);
        // (a turn is taken over at times, and the span that says so may be news)
        *self.0.doubt.lock().unwrap() = true;
        self.0.ask.notify_all();
        Err(Not::Yet(why))
    }

    fn last(&self) -> Option<(u64, [u8; 32])> {
        self.0.known.lock().unwrap().last.map(|m| (m.last, m.hash))
    }

    fn version(&self) -> u64 {
        self.0.known.lock().unwrap().version
    }

    fn say(&self) -> String {
        let k = self.0.known.lock().unwrap();
        let turn = match k.last.and_then(|m| k.spans.of(m.last + 1)) {
            Some(s) => format!("{{\"span\":{},\"by\":\"0x{}\",\"from\":{},\"to\":{}}}", s.id, hex(&s.producers[0]), s.first, s.last),
            None => "null".into(),
        };
        // (servers' words, and a file's)
        let clean = |s: &str| s.chars().filter(|c| !c.is_control() && *c != '"' && *c != '\\').take(200).collect::<String>();
        let why = if k.why.is_empty() { String::new() } else { format!(",\"trouble\":\"{}\"", clean(&k.why)) };
        format!("\"turn\":{turn},\"heimdall\":{{\"height\":{},\"time\":{},\"validators\":{}{why}}},\"trusted\":\"{}\",\"trusted_by\":\"{}\"", k.head.0, k.head.1, k.validators, clean(&k.from), clean(&k.by))
    }
}

/// Where to begin.
struct Start {
    file: Option<String>,
    given: Option<Point>,
}

/// A node of Heimdall's, asked over one connection.
struct Node(Kept);

impl Node {
    /// What `take` makes of the `result` of a question.
    fn ask<T>(&mut self, method: &str, params: &str, take: impl FnOnce(Val) -> Result<T, String>) -> Result<T, String> {
        let body = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":{{{params}}}}}");
        let who = crate::web::shown(self.0.addr());
        let answer = self.0.post(&body, WAIT, MAX)?;
        let whole = Val::parse(answer.body.as_bytes()).map(|(v, _)| v);
        let said = || crate::web::words(self.0.addr(), &answer.body.split_whitespace().collect::<Vec<_>>().join(" "), 120);
        match whole.and_then(|v| v.get("result")).filter(|r| r.is_object()) {
            Some(r) if answer.status == 200 => take(r).map_err(|e| format!("{who}: {e}")),
            _ => Err(format!("{who}: {} {}", answer.status, said())),
        }
    }

    /// The newest signed header (or that of a height, and no other), as it came, and its height.
    fn commit(&mut self, height: Option<u64>) -> Result<(String, u64), String> {
        self.ask("commit", &height.map_or(String::new(), |h| format!("\"height\":\"{h}\"")), |r| {
            let at = r.get("signed_header").and_then(|h| h.get("header")?.get("height")?.str()).and_then(|h| Val(h).u64()).ok_or("no signed header")?;
            match height {
                Some(h) if h != at => Err(format!("asked for the header {h} it gives {at}")),
                _ => Ok((String::from_utf8_lossy(r.0).into_owned(), at)),
            }
        })
    }

    /// The validators at a height, in as many answers as they come in.
    fn validators(&mut self, height: u64) -> Result<Vec<String>, String> {
        let (mut pages, mut had) = (Vec::new(), 0);
        loop {
            let (text, n, total) = self.ask("validators", &format!("\"height\":\"{height}\",\"per_page\":\"100\",\"page\":\"{}\"", pages.len() + 1), |r| {
                let count = |k: &str| r.get(k).and_then(|v| Val(v.str()?).u64()).ok_or("no validators");
                Ok((String::from_utf8_lossy(r.0).into_owned(), count("count")?, count("total")?))
            })?;
            pages.push(text);
            had += n;
            if n == 0 || had >= total || pages.len() == 10 {
                return Ok(pages);
            }
        }
    }

    /// The light brought to the newest header. Where too few of those who are known signed it: by way of one in the middle, whose
    /// validators more of them know, and of one in the middle of that way, and so on.
    fn advance(&mut self, light: &mut Light) -> Result<(), String> {
        let (mut ways, mut between) = (vec![self.commit(None)?], 0);
        while let Some((commit, at)) = ways.last() {
            let at = *at;
            let taken = match light.next(val(commit), &[]) {
                Err(Wrong::NoSet) => {
                    let pages = self.validators(at)?;
                    light.next(val(commit), &pages.iter().map(|p| val(p)).collect::<Vec<_>>())
                }
                r => r,
            };
            match taken {
                Ok(()) => {
                    ways.pop();
                }
                Err(Wrong::TooFew(..)) if at > light.head.height + 1 && between < BETWEEN => {
                    between += 1;
                    ways.push(self.commit(Some(light.head.height + (at - light.head.height) / 2))?);
                }
                Err(e) => return Err(format!("{}: Heimdall's header {at}: {e}", crate::web::shown(self.0.addr()))),
            }
        }
        Ok(())
    }

    /// What Heimdall keeps under a key, proved by the light's header.
    fn holds<T>(&mut self, light: &Light, store: &str, key: &[u8], read: impl FnOnce(&[u8]) -> Option<T>) -> Result<T, String> {
        self.ask("abci_query", &format!("\"path\":\"/store/{store}/key\",\"data\":\"{}\",\"height\":\"{}\",\"prove\":true", hex(key), light.head.height - 1), |r| {
            let value = light.holds(store, key, r).map_err(|e| format!("what Heimdall keeps at {}: {e}", light.head.height))?;
            read(&value).ok_or_else(|| "a value that does not read".to_string())
        })
    }
}

fn val(s: &str) -> Val<'_> {
    Val::parse(s.as_bytes()).map_or(Val(b"null"), |(v, _)| v)
}

/// Whether a header is too old to go on from: whoever signed after it may have taken its stake away since.
fn unlocked(light: &Light, now: u64) -> bool {
    light.head.time + LOCKED < now
}

/// The light, from the header that is trusted; that header, and by whose word it is.
fn begin(nodes: &mut [Node], start: &Start) -> Result<(Light, String, String), String> {
    let now = shard_base::now_ns() / 1_000_000_000;
    let from = |nodes: &mut [Node], (height, hash): Point| -> Result<Light, String> {
        let mut why = String::new();
        for n in nodes {
            let got = n.commit(Some(height)).and_then(|(c, _)| {
                let pages = n.validators(height)?;
                Light::start(CHAIN, &hash, val(&c), &pages.iter().map(|p| val(p)).collect::<Vec<_>>()).map_err(|e| e.to_string())
            });
            match got {
                Ok(l) if unlocked(&l, now) => return Err(format!("{} is {} hours old: whoever signed after it may have taken its stake away since", written((height, hash)), (now - l.head.time) / 3600)),
                Ok(l) => return Ok(l),
                Err(e) => why = e,
            }
        }
        Err(why)
    };
    // (what was proved from another beginning than the one that is given now is of no use)
    let kept = start.file.as_deref().and_then(trust::Kept::of).filter(|k| start.given.is_none_or(|g| k.from == written(g)));
    let mut refused = String::new();
    for (p, of, by) in kept.map(|k| (k.last, k.from, k.by)).into_iter().chain(start.given.map(|g| (g, written(g), "--trust".into()))) {
        match from(nodes, p) {
            Ok(l) => return Ok((l, of, by)),
            Err(e) => refused = e,
        }
    }
    // (who gives a header to trust does not want the word of servers instead)
    if start.given.is_some() {
        return Err(format!("{refused}. Give a newer one"));
    }
    if !refused.is_empty() {
        println!("heimdall: {refused}: the public nodes are asked where to begin");
    }
    // a header a little behind the newest, so that all have it, as each says it
    let tops: Vec<u64> = nodes.iter_mut().filter_map(|n| n.commit(None).ok()).map(|(_, h)| h).collect();
    let height = tops.iter().min().ok_or("no node of Heimdall's answers")?.saturating_sub(2);
    let said: Vec<(&str, Option<Root>)> = nodes
        .iter_mut()
        .map(|n| {
            let hash = n.commit(Some(height)).ok().and_then(|(c, _)| unhex(std::str::from_utf8(val(&c).get("signed_header")?.get("commit")?.get("block_id")?.get("hash")?.str()?).ok()?));
            ("", hash)
        })
        .collect();
    let hash = agreed(&said, 2).ok_or("no two nodes of Heimdall's say the same: give a header that you trust (--trust HEIGHT:0xHASH)")?;
    let n = said.iter().filter(|s| s.1 == Some(hash)).count();
    Ok((from(nodes, (height, hash))?, written((height, hash)), format!("{n} public nodes that agree")))
}

/// The thread that keeps what is known new.
fn follow(h: &Heimdall, mut nodes: Vec<Node>, start: Start) {
    while !STOP.load(Relaxed) {
        if let Some((light, from, by)) = first(h, &mut nodes, &start) {
            go_on(h, &mut nodes, light, start.file.as_deref(), &from, &by);
        }
    }
}

/// The header to begin from, looked for until there is one.
fn first(h: &Heimdall, nodes: &mut [Node], start: &Start) -> Option<(Light, String, String)> {
    while !STOP.load(Relaxed) {
        match begin(nodes, start) {
            Ok((l, from, by)) => {
                println!("heimdall: at {}, {} s old, {} validators; it began from {from} ({by})", l.head.height, (shard_base::now_ns() / 1_000_000_000).saturating_sub(l.head.time), l.validators().0);
                let mut k = h.known.lock().unwrap();
                (k.from, k.by) = (from.clone(), by.clone());
                return Some((l, from, by));
            }
            Err(e) => {
                let mut k = h.known.lock().unwrap();
                if k.why != e {
                    println!("heimdall: no header to begin from: {e}: asked again every 10 s");
                }
                k.why = e;
            }
        }
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(10) && !STOP.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    None
}

/// From header to header, as long as the last one is not too old to go on from.
fn go_on(h: &Heimdall, nodes: &mut [Node], mut light: Light, file: Option<&str>, from: &str, by: &str) {
    let (mut turn, mut kept, mut failed) = (0, None::<Instant>, 0);
    while !STOP.load(Relaxed) && !unlocked(&light, shard_base::now_ns() / 1_000_000_000) {
        let t0 = Instant::now();
        let which = turn % nodes.len();
        turn += 1;
        match round(h, &mut nodes[which], &mut light) {
            Ok(()) => failed = 0,
            Err(e) => {
                failed += 1;
                // (one that lags a block behind the other is nothing to speak of)
                if failed == 2 * nodes.len() {
                    println!("heimdall: {e}");
                }
                h.known.lock().unwrap().why = e;
                // the next one at once, the first time round
                if failed < nodes.len() {
                    continue;
                }
            }
        }
        if let Some(f) = file.filter(|_| kept.is_none_or(|t| t.elapsed() >= KEEP)) {
            kept = Some(Instant::now());
            trust::Kept { last: (light.head.height, light.head.hash), from: from.into(), by: by.into() }.keep(f);
        }
        // till it is time again, or sooner if a block is in doubt
        let mut doubt = h.doubt.lock().unwrap();
        while t0.elapsed() < if *doubt { SOONER } else { EVERY } && !STOP.load(Relaxed) {
            doubt = h.ask.wait_timeout(doubt, Duration::from_millis(200)).unwrap().0;
        }
        *doubt = false;
    }
}

/// One node asked for all that is wanted: the newest header, the spans that are new, the last milestone.
fn round(h: &Heimdall, n: &mut Node, light: &mut Light) -> Result<(), String> {
    n.advance(light)?;
    let (mut spans, before) = {
        let k = h.known.lock().unwrap();
        (k.spans.clone(), k.last)
    };
    let count = n.holds(light, "milestone", &count_key(), number)?;
    let m = n.holds(light, "milestone", &milestone_key(count), Milestone::read)?;
    if before.is_some_and(|b| b.last > m.last) {
        return Err(format!("its last milestone ends at {}, and there was a later one", m.last));
    }
    let last = n.holds(light, "bor", &last_span_key(), number)?;
    let new = spans.last().is_none_or(|l| l < last);
    // (what is final stands without anybody's turn: the blocks after it are those to be judged)
    while let Some(id) = spans.missing(last, m.last + 1) {
        spans.add(n.holds(light, "bor", &span_key(id), |v| Span::read(v).filter(|s| s.id == id))?);
    }
    if new {
        if let Some(s) = spans.of(m.last + 1) {
            println!("heimdall: at {} ({} validators) block {} is final ({}); 0x{} makes blocks {} to {} (span {}; the last that is planned: {last})", light.head.height, light.validators().0, m.last, short(&m.hash), hex(&s.producers[0]), s.first, s.last, s.id);
        }
    }
    let now = shard_base::now_ns() / 1_000_000_000;
    let mut k = h.known.lock().unwrap();
    k.version += new as u64;
    (k.spans, k.last, k.head, k.validators) = (spans, Some(m), (light.head.height, light.head.time), light.validators().0);
    k.why = if light.head.time + STALE < now { format!("its newest header is {} s old", now - light.head.time) } else { String::new() };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &[u8] = include_bytes!("../../polygon/tests/data/header-99599573.rlp");

    fn turns(first: u64, last: u64, who: [u8; 20]) -> Turns {
        let mut k = Known::default();
        k.spans.add(Span { id: 5, first, last, producers: vec![who] });
        Turns(Arc::new(Heimdall { known: Mutex::new(k), doubt: Mutex::new(false), ask: Condvar::new() }))
    }

    #[test]
    fn a_block_stands_if_its_seal_is_that_of_whose_turn_it_is_and_else_heimdall_is_asked_again() {
        let h = Header::read(HEADER).unwrap();
        let (who, now) = (sealer(&h).unwrap(), h.time().unwrap() + 1);
        let doubt = |t: &Turns| *t.0.doubt.lock().unwrap();
        let t = turns(99_598_656, 99_605_055, who);
        assert_eq!((t.judge(&h, now), doubt(&t)), (Ok(()), false));
        // another's turn; a block of no span that is known
        let t = turns(99_598_656, 99_605_055, [7; 20]);
        assert!(matches!(t.judge(&h, now), Err(Not::Yet(w)) if w.contains("it is the turn of 0x0707")) && doubt(&t));
        let t = turns(99_605_056, 99_611_455, who);
        assert!(matches!(t.judge(&h, now), Err(Not::Yet(w)) if w.contains("not known")) && doubt(&t));
        // a clock that is behind, or a block of the future: not yet, and nobody is asked
        let t = turns(99_598_656, 99_605_055, who);
        assert!(matches!(t.judge(&h, now - 100), Err(Not::Yet(_))) && !doubt(&t));
        // a seal that does not read is never one
        let mut raw = HEADER.to_vec();
        let at = h.fields[12].body.as_ptr() as usize + h.fields[12].body.len() - 1 - HEADER.as_ptr() as usize;
        raw[at] = 9;
        assert!(matches!(t.judge(&Header::read(&raw).unwrap(), now), Err(Not::Ever(_))));
    }

    #[test]
    fn a_number_that_the_chain_cannot_have_come_to_does_not_stand_whoever_seals_it() {
        let h = Header::read(HEADER).unwrap();
        let (who, now, n) = (sealer(&h).unwrap(), h.time().unwrap() + 1, h.number().unwrap());
        let final_at = |last: u64, time: u64| {
            let t = turns(99_598_656, 99_605_055, who);
            t.0.known.lock().unwrap().last = Some(Milestone { first: last - 5, last, hash: [1; 32], time });
            let said = t.judge(&h, now);
            let doubt = *t.0.doubt.lock().unwrap();
            (said, doubt)
        };
        assert_eq!(final_at(n - 7, now - 9).0, Ok(()));
        assert_eq!(final_at(n + 3, now).0, Ok(()), "one that is final already");
        // thousands ahead of it: only once as much time went by, and it is no reason to ask Heimdall for a new turn
        let (said, doubt) = final_at(n - 4000, now - 9);
        assert!(matches!(said, Err(Not::Yet(w)) if w.contains("cannot have come to it")) && !doubt);
        assert_eq!(final_at(n - 4000, now - 6000).0, Ok(()));
    }

    #[test]
    fn an_old_header_is_no_beginning() {
        let light = light();
        assert!(!unlocked(&light, light.head.time + LOCKED) && unlocked(&light, light.head.time + LOCKED + 1));
    }

    #[test]
    fn a_node_that_is_named_twice_does_not_agree_with_itself() {
        assert_eq!(nodes(&NODES).unwrap().len(), 2);
        let twice = nodes(&["https://One.example/a?key=1", "http://one.example.:8080", "https://one.example"]).unwrap();
        assert_eq!(twice.iter().map(|n| n.0.addr().to_string()).collect::<Vec<_>>(), ["https://One.example/a?key=1"]);
        assert!(nodes(&["https://"]).is_err());
    }

    fn data(name: &str) -> String {
        std::fs::read_to_string(format!("{}/../polygon/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    /// The light at the height that the test's data is of.
    fn light() -> Light {
        let (commit, validators) = (data("commit.json"), data("validators.json"));
        let hash = val(&commit).get("signed_header").unwrap().get("commit").unwrap().get("block_id").unwrap().get("hash").unwrap().str().unwrap();
        Light::start(CHAIN, &unhex(std::str::from_utf8(hash).unwrap()).unwrap(), val(&commit), &[val(&validators)]).unwrap()
    }

    /// A node of Heimdall's that answers each question with what `answer` makes of it, and how often it was asked.
    fn stand_in(answer: impl Fn(&str) -> String + Send + 'static) -> (Node, Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (node, asked) = (Node(Kept::new(&format!("http://{}", l.local_addr().unwrap())).unwrap()), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        let n = asked.clone();
        std::thread::spawn(move || {
            for mut s in l.incoming().map_while(Result::ok) {
                let (mut b, mut raw) = ([0u8; 4096], Vec::new());
                while let Ok(k) = s.read(&mut b) {
                    raw.extend(&b[..k]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    let whole = text.split_once("\r\n\r\n").filter(|(head, body)| {
                        let long = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()));
                        long.is_some_and(|l| body.len() >= l)
                    });
                    if let Some((_, body)) = whole {
                        n.fetch_add(1, Relaxed);
                        let said = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}}", answer(body));
                        let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{said}", said.len()).as_bytes());
                        raw.clear();
                    }
                    if k == 0 {
                        break;
                    }
                }
            }
        });
        (node, asked)
    }

    #[test]
    fn a_node_that_answers_every_question_with_one_header_nobody_signed_is_left() {
        // the header as it is, and the votes for it taken away
        let commit = data("commit.json");
        let unsigned = format!("{}\"signatures\":[]}}}}}}", &commit[..commit.find("\"signatures\":").unwrap()]);
        assert_eq!(light().next(val(&unsigned), &[]), Ok(()), "it reads (and is the one that is held)");
        let (mut n, asked) = stand_in(move |_| unsigned.clone());
        let mut l = light();
        (l.head.height, l.head.time, l.head.hash) = (l.head.height - 1000, l.head.time - 1500, [1; 32]);
        let e = n.advance(&mut l).unwrap_err();
        assert!(e.contains("asked for the header 60919486 it gives 60919986"), "{e}");
        assert_eq!(asked.load(Relaxed), 2);
    }

    #[test]
    fn a_file_that_does_not_read_is_no_end() {
        let file = std::env::temp_dir().join(format!("evm-shard-heimdall-{}", std::process::id())).to_string_lossy().into_owned();
        std::fs::write(&file, "").unwrap();
        let e = begin(&mut [], &Start { file: Some(file.clone()), given: None }).err().unwrap();
        assert_eq!(e, "no node of Heimdall's answers", "it went on to ask them");
        assert!(!std::path::Path::new(&file).exists());
        std::fs::remove_file(format!("{file}.set-aside")).unwrap();
    }

    #[test]
    fn what_there_is_to_say_is_json() {
        let t = turns(1, 10, [7; 20]);
        {
            let mut k = t.0.known.lock().unwrap();
            (k.last, k.why) = (Some(Milestone { first: 1, last: 5, hash: [1; 32], time: 9 }), "a \"word\"\n of a server".into());
        }
        let s = format!("{{{}}}", t.say());
        assert!(shard_base::json::valid(s.as_bytes()) && s.contains("\"turn\":{\"span\":5") && s.contains("a word of a server"), "{s}");
    }
}
