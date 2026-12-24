//! Polygon PoS for `run --network 137`: who may make a block, and which blocks are final -- Heimdall's word, proved.
//!
//! Bor's own state does not say whose turn it is (its validator contract is no longer written to since the upgrade called Rio);
//! Heimdall's does ([`shard_polygon`]). Its public nodes are asked for its newest signed header and for the few things under
//! it that are wanted here: the last spans, the last milestone. Which node says so is all the same: every answer is held to
//! what two thirds of the stake signed, from one header of Heimdall's that is trusted. A node can only be silent, or say what
//! was true a while ago; how old it is, is told.
//!
//! The trusted header: `--trust HEIGHT:0xHASH`; or, if none is given, what two nodes at the least say -- which is said in the
//! log, and by the door. `--trust-file` keeps the last header that was proved from it, and the next run goes on from there: a
//! header can be a beginning only for as long as those who signed after it have a stake to lose.

use crate::args::Args;
use crate::attest::agreed;
use crate::board::{Not, Rule};
use crate::hex::{hex, short, unhex};
use crate::run::STOP;
use crate::web::Kept;
use shard_base::header::Header;
use shard_base::json::Val;
use shard_polygon::{count_key, last_span_key, milestone_key, number, sealer, span_key, Light, Milestone, Root, Span, Spans, Wrong, CHAIN, LOCKED};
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
/// A header of Heimdall's older than this (seconds) is said to be old.
const STALE: u64 = 60;

/// What is known, for whoever judges a block or asks.
#[derive(Default)]
struct Known {
    spans: Spans,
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

/// `--trust HEIGHT:0xHASH`, `--trust-file FILE`, `--heimdall URL` (a node's CometBFT RPC, once or more; else two public ones).
pub fn rule(a: &Args) -> Result<Box<dyn Rule>, String> {
    let given: Vec<String> = a.all("--heimdall").iter().map(|s| s.to_string()).collect();
    let nodes = if given.is_empty() { NODES.iter().map(|s| s.to_string()).collect() } else { given };
    let mut asked = Vec::new();
    for n in &nodes {
        asked.push(Node(Kept::new(n)?));
    }
    let start = Start { file: a.get("--trust-file").map(str::to_string), given: a.get("--trust").map(point).transpose()? };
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
        let why = match self.0.known.lock().unwrap().spans.of(n) {
            Some(s) if s.producers.contains(&who) => return Ok(()),
            Some(s) => format!("sealed by 0x{}, and it is the turn of 0x{} (span {})", hex(&who), hex(&s.producers[0]), s.id),
            None => "whose turn it is is not known".to_string(),
        };
        // (a turn is taken over at times, and the span that says so may be news)
        *self.0.doubt.lock().unwrap() = true;
        self.0.ask.notify_all();
        Err(Not::Yet(why))
    }

    fn last(&self) -> Option<(u64, [u8; 32])> {
        self.0.known.lock().unwrap().last.map(|m| (m.last, m.hash))
    }

    fn say(&self) -> String {
        let k = self.0.known.lock().unwrap();
        let turn = match k.last.and_then(|m| k.spans.of(m.last)) {
            Some(s) => format!("{{\"span\":{},\"by\":\"0x{}\",\"from\":{},\"to\":{}}}", s.id, hex(&s.producers[0]), s.first, s.last),
            None => "null".into(),
        };
        // (servers' words, and a file's)
        let clean = |s: &str| s.chars().filter(|c| !c.is_control() && *c != '"' && *c != '\\').take(200).collect::<String>();
        let why = if k.why.is_empty() { String::new() } else { format!(",\"trouble\":\"{}\"", clean(&k.why)) };
        format!("\"turn\":{turn},\"heimdall\":{{\"height\":{},\"time\":{},\"validators\":{}{why}}},\"trusted\":\"{}\",\"trusted_by\":\"{}\"", k.head.0, k.head.1, k.validators, clean(&k.from), clean(&k.by))
    }
}

/// A header of Heimdall's as it is written down: `HEIGHT:0xHASH`.
fn point(s: &str) -> Result<(u64, Root), String> {
    let read = || {
        let (height, hash) = s.trim().split_once(':')?;
        Some((height.parse().ok()?, unhex(hash)?))
    };
    read().ok_or_else(|| "a header of Heimdall's is HEIGHT:0xHASH".to_string())
}

/// Where to begin.
struct Start {
    file: Option<String>,
    given: Option<(u64, Root)>,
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

    /// The newest signed header (or that of a height), as it came, and its height.
    fn commit(&mut self, height: Option<u64>) -> Result<(String, u64), String> {
        self.ask("commit", &height.map_or(String::new(), |h| format!("\"height\":\"{h}\"")), |r| {
            let at = r.get("signed_header").and_then(|h| h.get("header")?.get("height")?.str()).and_then(|h| Val(h).u64()).ok_or("no signed header")?;
            Ok((String::from_utf8_lossy(r.0).into_owned(), at))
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

    /// The light brought to the newest header, or to that of a height.
    fn advance(&mut self, light: &mut Light, height: Option<u64>) -> Result<(), String> {
        let (commit, at) = self.commit(height)?;
        let taken = match light.next(val(&commit), &[]) {
            Err(Wrong::NoSet) => {
                let pages = self.validators(at)?;
                light.next(val(&commit), &pages.iter().map(|p| val(p)).collect::<Vec<_>>())
            }
            // (asked again within one of its blocks)
            Err(Wrong::Order) if at == light.head.height => Ok(()),
            r => r,
        };
        match taken {
            // too few of those who are known signed it: by way of one in the middle, whose validators more of them know
            Err(Wrong::TooFew(..)) if at > light.head.height + 1 => {
                let middle = light.head.height + (at - light.head.height) / 2;
                self.advance(light, Some(middle))?;
                self.advance(light, Some(at))
            }
            r => r.map_err(|e| format!("{}: Heimdall's header {at}: {e}", crate::web::shown(self.0.addr()))),
        }
    }

    /// What Heimdall keeps under a key, proved by the light's header.
    fn holds<T>(&mut self, light: &Light, store: &str, key: &[u8], read: impl FnOnce(&[u8]) -> Option<T>) -> Result<T, String> {
        self.ask("abci_query", &query(store, key, light.head.height - 1, true), |r| {
            let value = light.holds(store, key, r).map_err(|e| format!("what Heimdall keeps at {}: {e}", light.head.height))?;
            read(&value).ok_or_else(|| "a value that does not read".to_string())
        })
    }
}

fn val(s: &str) -> Val<'_> {
    Val::parse(s.as_bytes()).map_or(Val(b"null"), |(v, _)| v)
}

fn query(store: &str, key: &[u8], height: u64, prove: bool) -> String {
    format!("\"path\":\"/store/{store}/key\",\"data\":\"{}\",\"height\":\"{height}\",\"prove\":{prove}", hex(key))
}

fn written((height, hash): (u64, Root)) -> String {
    format!("{height}:0x{}", hex(&hash))
}

/// What `--trust-file` has: the last header that was proved, and on the next line which one it all began with, and by whose word.
fn read_kept(text: &str) -> Result<((u64, Root), String, String), String> {
    let (last, rest) = text.trim().split_once('\n').unwrap_or((text.trim(), ""));
    let (from, by) = rest.trim().strip_prefix("from ").and_then(|r| r.split_once(" by ")).unwrap_or((last, "--trust-file"));
    Ok((point(last)?, from.into(), by.into()))
}

fn write_kept(light: &Light, from: &str, by: &str) -> String {
    format!("{}\nfrom {from} by {by}\n", written((light.head.height, light.head.hash)))
}

/// Whether a header is too old to go on from: whoever signed after it may have taken its stake away since.
fn unlocked(light: &Light, now: u64) -> bool {
    light.head.time + LOCKED < now
}

/// The light, from the header that is trusted; that header, and by whose word it is.
fn begin(nodes: &mut [Node], start: &Start) -> Result<(Light, String, String), String> {
    let now = shard_base::now_ns() / 1_000_000_000;
    let from = |nodes: &mut [Node], (height, hash): (u64, Root)| -> Result<Light, String> {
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
    let file = start.file.as_deref().unwrap_or("");
    let kept = match start.file.as_ref().map(std::fs::read_to_string) {
        Some(Ok(t)) => Some(read_kept(&t).map_err(|e| format!("{file}: {e}"))?),
        Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{file}: {e}")),
        _ => None,
    };
    // (what was proved from another beginning than the one that is given now is of no use)
    let kept = kept.filter(|(_, of, _)| start.given.is_none_or(|g| *of == written(g)));
    let mut refused = String::new();
    for (p, of, by) in kept.into_iter().chain(start.given.map(|g| (g, written(g), "--trust".into()))) {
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
            let new = format!("{f}.new");
            if let Err(e) = std::fs::write(&new, write_kept(&light, from, by)).and_then(|_| std::fs::rename(&new, f)) {
                println!("{f}: {e}");
            }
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
    n.advance(light, None)?;
    let (mut spans, before) = {
        let k = h.known.lock().unwrap();
        (k.spans.clone(), k.last)
    };
    // (the count is not proved: a wrong one names a milestone that is not there, or an old one, which is seen)
    let count = n.ask("abci_query", &query("milestone", &count_key(), light.head.height - 1, false), |r| {
        let mut b = Vec::new();
        let read = r.get("response").and_then(|x| x.get("value")?.str()).is_some_and(|v| shard_base::b64::decode(v, &mut b));
        number(&b).filter(|_| read).ok_or_else(|| "no count of milestones".to_string())
    })?;
    let m = n.holds(light, "milestone", &milestone_key(count), Milestone::read)?;
    if before.is_some_and(|b| b.last > m.last) {
        return Err(format!("its last milestone ends at {}, and there was a later one", m.last));
    }
    let last = n.holds(light, "bor", &last_span_key(), number)?;
    let new = spans.last().is_none_or(|l| l < last);
    while let Some(id) = spans.missing(last, m.last) {
        spans.add(n.holds(light, "bor", &span_key(id), Span::read)?);
    }
    if new {
        if let Some(s) = spans.of(m.last) {
            println!("heimdall: at {} ({} validators) block {} is final ({}); 0x{} makes blocks {} to {} (span {}; the last that is planned: {last})", light.head.height, light.validators().0, m.last, short(&m.hash), hex(&s.producers[0]), s.first, s.last, s.id);
        }
    }
    let now = shard_base::now_ns() / 1_000_000_000;
    let mut k = h.known.lock().unwrap();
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
    fn a_trusted_header_is_its_height_and_its_hash() {
        let hash = "0x".to_string() + &"ab".repeat(32);
        assert_eq!(point(&format!(" 60919986:{hash}\n")), Ok((60_919_986, [0xab; 32])));
        for bad in ["", "60919986", &hash, "x:0x00", &format!("60919986:{}", &hash[..64])] {
            assert!(point(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_file_says_where_it_all_began_and_an_old_one_is_no_beginning() {
        let read = |name: &str| std::fs::read_to_string(format!("{}/../polygon/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let (commit, validators) = (read("commit.json"), read("validators.json"));
        let hash = unhex(std::str::from_utf8(val(&commit).get("signed_header").unwrap().get("commit").unwrap().get("block_id").unwrap().get("hash").unwrap().str().unwrap()).unwrap()).unwrap();
        let light = Light::start(CHAIN, &hash, val(&commit), &[val(&validators)]).unwrap();
        let first = format!("7:0x{}", "ab".repeat(32));
        let text = write_kept(&light, &first, "2 public nodes that agree");
        assert_eq!(read_kept(&text), Ok(((light.head.height, hash), first, "2 public nodes that agree".into())));
        // a file of one line: by a hand, or by an earlier version of this
        let one = written((light.head.height, hash));
        assert_eq!(read_kept(&(one.clone() + "\n")), Ok(((light.head.height, hash), one, "--trust-file".into())));
        assert!(read_kept("").is_err());
        assert!(!unlocked(&light, light.head.time + LOCKED) && unlocked(&light, light.head.time + LOCKED + 1));
    }

    #[test]
    fn what_there_is_to_say_is_json() {
        let t = turns(1, 10, [7; 20]);
        {
            let mut k = t.0.known.lock().unwrap();
            (k.last, k.why) = (Some(Milestone { first: 1, last: 5, hash: [1; 32] }), "a \"word\"\n of a server".into());
        }
        let s = format!("{{{}}}", t.say());
        assert!(shard_base::json::valid(s.as_bytes()) && s.contains("\"turn\":{\"span\":5") && s.contains("a word of a server"), "{s}");
    }
}
