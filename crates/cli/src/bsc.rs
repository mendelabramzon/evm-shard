//! BNB Smart Chain for `run --network 56`: who may make a block, and which blocks are final -- what its validators sign, proved
//! from one header of an epoch on ([`shard_bsc`]).
//!
//! All of it stands in the headers that the chain's own nodes hand out, so nobody else is asked once there is a beginning. A node that
//! lets this side in is asked for the trusted header, by its hash, and for those of the epochs since ([`Rule::meet`]); from then on
//! the light goes on by the headers of the blocks as they are heard.
//!
//! The beginning: `--trust 0xHASH`, the hash of an epoch's first block that somebody vouches for; or, if none is given, the
//! hash that the public JSON-RPCs of several houses say alike -- which is said in the log, and by the door. `--trust-file` keeps the
//! last epoch that was proved from it, and the next run goes on from there, if it was not away for longer than a day.

use crate::args::Args;
use crate::attest::agreed;
use crate::board::{Not, Rule};
use crate::chain::Block;
use crate::hex::{hex, short, unhex};
use crate::trust::{self, point, written, Point};
use shard_base::header::Header;
use shard_base::json::Val;
use shard_bsc::{sealer, time, Light, Votes, Wrong, EPOCH, LOCKED};
use shard_net::peer::Start;
use shard_net::Peer;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Public JSON-RPCs, each of another house (2026-12-24): so many of them have to say the same hash.
const SERVERS: [&str; 5] = [
    "https://bsc-dataseed.bnbchain.org",
    "https://bsc-rpc.publicnode.com",
    "https://bsc.meowrpc.com",
    "https://bsc-mainnet.public.blastapi.io",
    "https://api.zan.top/bsc-mainnet",
];
const ENOUGH: usize = 3;
const WAIT: Duration = Duration::from_secs(5);
/// The epoch that they are asked for is the last one that began at least so many blocks before the newest: it is final, and its
/// validators judge already.
const SETTLED: u64 = 200;
/// Epochs' headers asked for at once (a node gives up to 1,024 headers, and no more than 2 MB); and the headers from an epoch's first on
/// where the third one does not have the votes that make it final.
const AT_ONCE: u64 = 192;
const RUN: u64 = 16;
/// A block whose time is this many seconds ahead of the clock does not stand yet.
const AHEAD: u64 = 10;
/// Nor does one whose number is greater than the last final one's by more than this and a block for each 0.45 s since: whoever's turn it
/// is could seal one that the chain comes to in hours.
const FAR: u64 = 100;
const BLOCK_MS: u64 = 450;
/// The headers of an epoch that came and did not make its first one final are asked for again after this long.
const AGAIN: Duration = Duration::from_secs(1);
/// The servers that did not agree are asked again after so long.
const ASK_ANEW: Duration = Duration::from_secs(10);

/// What a node is asked for: headers from a number on, so many apart, so many of them. None: it gave no answer.
type Apart<'a> = &'a mut dyn FnMut(u64, u64, u64) -> Option<Vec<Vec<u8>>>;

/// What is known, for whoever judges a block or asks.
#[derive(Default)]
struct Known {
    light: Option<Light>,
    /// Headers heard, from the next epoch's first on, some of each number: what that one is proved by.
    heard: BTreeMap<u64, Vec<Vec<u8>>>,
    /// The highest block heard of that a validator sealed; when the next epoch's headers were last asked for.
    newest: u64,
    asked: Option<Instant>,
    /// The last final block's number, and a time (ms) at which it was final already.
    at: (u64, u64),
    /// How many voted for the last justified block, and of how many.
    voted: (usize, usize),
    /// Where it began: `NUMBER:0xHASH`, and by whose word; and the epoch that is written down.
    from: String,
    by: String,
    kept: u64,
    /// The last thing that went wrong.
    why: String,
}

/// Where to begin: whatever comes first that is not too old.
struct Begin {
    file: Option<trust::Kept>,
    given: Option<[u8; 32]>,
    servers: Vec<String>,
    said: Option<Point>,
    asked: Option<Instant>,
}

/// A beginning: the hash of an epoch's first block; the one that this one was proved from, if it is another; by whose word.
struct Named {
    hash: [u8; 32],
    from: Option<String>,
    by: String,
}

/// The rule: Parlia is what the chain calls its own.
struct Parlia {
    known: Mutex<Known>,
    begin: Mutex<Begin>,
    file: Option<String>,
}

/// `--trust 0xHASH` (or `NUMBER:0xHASH`), `--trust-file FILE`, `--trust-by URL` (a JSON-RPC asked for the hash of an epoch's first
/// block, once or more; else public ones).
pub fn rule(a: &Args) -> Result<Box<dyn Rule>, String> {
    let hash = |s: &str| unhex(s).or_else(|| point(s).map(|p| p.1)).ok_or("--trust: the hash of an epoch's first block is 0x.. of 32 bytes");
    let given = a.get("--trust").map(hash).transpose()?;
    let file = a.get("--trust-file").map(str::to_string);
    // (what was proved from another beginning than the one that is given now is of no use)
    let kept = file.as_deref().and_then(trust::Kept::of).filter(|k| given.is_none_or(|g| point(&k.from).is_some_and(|p| p.1 == g)));
    let servers = a.all("--trust-by");
    let mut hosts = std::collections::HashSet::new();
    let mut all = Vec::new();
    for s in if servers.is_empty() { SERVERS.to_vec() } else { servers } {
        // (one that is named twice would agree with itself)
        if hosts.insert(crate::web::parse(s)?.host.trim_end_matches('.').to_lowercase()) {
            all.push(s.to_string());
        }
    }
    let alone = given.is_none() && kept.is_none();
    let rule = Arc::new(Parlia { known: Mutex::default(), begin: Mutex::new(Begin { file: kept, given, servers: all, said: None, asked: None }), file });
    if alone {
        // (asked while the first nodes are knocked at)
        let r = rule.clone();
        let _ = std::thread::Builder::new().name("trust".into()).spawn(move || r.begin.lock().unwrap().ask());
    }
    Ok(Box::new(Shared(rule)))
}

/// The rule, and those of its threads that hold it too.
struct Shared(Arc<Parlia>);

impl Begin {
    /// The header to begin from, as far as is known now.
    fn now(&mut self) -> Result<Named, &'static str> {
        if let Some(k) = &self.file {
            return Ok(Named { hash: k.last.1, from: Some(k.from.clone()), by: k.by.clone() });
        }
        if let Some(hash) = self.given {
            return Ok(Named { hash, from: None, by: "--trust".into() });
        }
        self.ask();
        let p = self.said.ok_or("where to begin is not known: the public servers do not agree")?;
        Ok(Named { hash: p.1, from: None, by: format!("{} public servers that agree", self.enough()) })
    }

    /// The beginning that was named is none: the next one, if nobody else found that out already.
    fn next(&mut self, not: &[u8; 32]) {
        if self.file.as_ref().is_some_and(|k| k.last.1 == *not) {
            self.file = None;
        } else if self.said.is_some_and(|p| p.1 == *not) {
            self.said = None;
        }
    }

    fn enough(&self) -> usize {
        ENOUGH.min(self.servers.len())
    }

    /// The first block of the last epoch that is settled, by the word of the servers.
    fn ask(&mut self) {
        if self.said.is_some() || self.asked.is_some_and(|t| t.elapsed() < ASK_ANEW) {
            return;
        }
        self.asked = Some(Instant::now());
        let all = |method: &str, params: String| -> Vec<Option<String>> {
            std::thread::scope(|s| {
                let asked: Vec<_> = self.servers.iter().map(|u| s.spawn(|| ask(u, method, &params))).collect();
                asked.into_iter().map(|t| t.join().ok().flatten()).collect()
            })
        };
        let number = |h: String| u64::from_str_radix(h.strip_prefix("0x")?, 16).ok();
        let mut heads: Vec<u64> = all("eth_blockNumber", String::new()).into_iter().flatten().filter_map(number).collect();
        heads.sort_unstable();
        // (the block that enough of them have come to: one that is behind, or says a number of its own, does not count)
        let Some(head) = heads.len().checked_sub(self.enough()).and_then(|i| heads.get(i)) else {
            println!("trust: {} of {} public servers say how far the chain is: too few to begin by", heads.len(), self.servers.len());
            return;
        };
        let epoch = head.saturating_sub(SETTLED) / EPOCH * EPOCH;
        let blocks = all("eth_getBlockByNumber", format!("\"0x{epoch:x}\",false"));
        let said: Vec<(&str, Option<[u8; 32]>)> = blocks.into_iter().map(|h| ("", h.and_then(|h| unhex(&h)))).collect();
        match agreed(&said, self.enough()) {
            // (of a block as old as that there is one hash)
            Some(hash) if said.iter().all(|s| s.1.is_none_or(|h| h == hash)) => {
                println!("trust: block {epoch} is {} by the word of {} public servers", short(&hash), said.iter().filter(|s| s.1.is_some()).count());
                self.said = Some((epoch, hash));
            }
            _ => println!("trust: the public servers do not say the same of block {epoch}: give a hash that you trust (--trust 0xHASH)"),
        }
    }
}

/// A question to a server: the answer if it is a string, or the `hash` in it.
fn ask(server: &str, method: &str, params: &str) -> Option<String> {
    let body = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{params}]}}");
    let a = crate::web::post(server, &body, WAIT, 1 << 20).ok().filter(|a| a.status == 200)?;
    let r = Val::parse(a.body.as_bytes())?.0.get("result")?;
    Some(std::str::from_utf8(r.str().or_else(|| r.get("hash")?.str())?).ok()?.to_string())
}

impl Known {
    /// A header that a validator sealed: the votes in it, and what it is worth for the next epoch.
    fn hear(&mut self, h: &Header, votes: Option<&Votes>) -> Result<(), Wrong> {
        let (Some(light), n) = (&mut self.light, h.number().unwrap_or(0)) else { return Ok(()) };
        self.newest = self.newest.max(n);
        if let Some(v) = votes {
            let before = light.justified;
            match light.hear(v) {
                Ok(true) => self.at = (light.last.0, time(h).unwrap_or(0).max(self.at.1)),
                // (votes of the validators before the first that are known: nothing is learnt from them)
                Ok(false) | Err(Wrong::NoSet(_)) => {}
                Err(e) => return Err(e),
            }
            if let (true, Ok(set)) = (light.justified != before, light.set(v.target.0)) {
                self.voted = v.count(set);
            }
        }
        // the next epoch's first headers: kept until it is known to be final
        let next = light.next();
        if (next..next + 2 * RUN).contains(&n) {
            let same = self.heard.entry(n).or_default();
            if same.len() < 4 && !same.iter().any(|r| r[..] == *h.raw) {
                same.push(h.raw.to_vec());
            }
        }
        if n >= next + 2 {
            let run: Vec<Header> = self.heard.values().flatten().filter_map(|r| Header::read(r)).collect();
            // (of two first ones it is the one that was voted for)
            let firsts = run.iter().take_while(|h| h.number() == Some(next)).count();
            for i in 0..firsts {
                let of: Vec<Header> = run.iter().enumerate().filter(|(j, _)| *j == i || *j >= firsts).filter_map(|(_, h)| Header::read(h.raw)).collect();
                if light.take(&of).is_ok() {
                    println!("the epoch that began with block {} ({}) is final: {} validators", light.epoch.0, short(&light.epoch.1), light.newest().len());
                    self.heard.clear();
                    self.asked = None;
                    break;
                }
            }
        }
        Ok(())
    }
}

impl Parlia {
    /// The light: as it is, or begun by the header that is trusted, for which this node is asked (`ask`). `now`: seconds since 1970.
    fn light(&self, now: u64, ask: &mut dyn FnMut([u8; 32]) -> Option<Vec<u8>>) -> Result<Light, &'static str> {
        const LACKS: &str = "it does not have the header that is trusted";
        loop {
            let old = |ms: u64| now.saturating_sub(ms / 1000);
            {
                let mut k = self.known.lock().unwrap();
                match &k.light {
                    Some(l) if old(k.at.1) <= LOCKED => return Ok(l.clone()),
                    // (its validators may have left the chain meanwhile, and lose nothing by whatever they sign for it now)
                    Some(_) => println!("trust: nothing was final for {} hours: where to begin is looked for anew", old(k.at.1) / 3600),
                    None => {}
                }
                k.light = None;
            }
            let named = self.begin.lock().unwrap().now()?;
            let raw = ask(named.hash).ok_or(LACKS)?;
            let h = Header::read(&raw).filter(|h| h.hash() == named.hash).ok_or(LACKS)?;
            let (at, ms) = ((h.number().unwrap_or(0), h.hash()), time(&h).unwrap_or(0));
            let what = format!("block {} ({}; {})", at.0, short(&at.1), named.by);
            let why = match Light::start(&h) {
                Ok(light) if old(ms) <= LOCKED => {
                    let mut k = self.known.lock().unwrap();
                    if let Some(l) = &k.light {
                        return Ok(l.clone());
                    }
                    let kept = if named.from.is_some() { at.0 } else { 0 };
                    let from = named.from.unwrap_or_else(|| written(at));
                    let of = light.newest().len();
                    println!(
                        "trust: the epoch that began with block {} ({}), {} s ago, with {of} validators; it all began from {from} ({})",
                        at.0,
                        short(&at.1),
                        old(ms),
                        named.by
                    );
                    *k = Known { light: Some(light.clone()), newest: at.0, at: (at.0, ms), from, by: named.by, kept, ..Known::default() };
                    return Ok(light);
                }
                Ok(_) => {
                    let hours = old(ms) / 3600;
                    format!("trust: {what} is {hours} hours old: whoever signed after it may lose nothing by it any more, so it is no beginning")
                }
                Err(e) => format!("trust: {what} is none to begin from: {e} (an epoch's first block is one whose number {EPOCH} divides)"),
            };
            if named.from.is_none() && self.begin.lock().unwrap().given == Some(at.1) {
                crate::die(&format!("{why}. Give another --trust"));
            }
            println!("{why}");
            self.begin.lock().unwrap().next(&at.1);
        }
    }

    /// The epochs between what the light knows and block `head`, by this node (`ask`): when the last of them began (ms), if there was one.
    fn catch_up(light: &mut Light, head: u64, ask: Apart) -> Result<Option<u64>, &'static str> {
        const SILENT: &str = "it does not give the headers of the epochs since";
        let mut began = None;
        while light.next() + 2 <= head {
            let (first, n) = (light.next(), ((head - 2 - light.next()) / EPOCH + 1).min(AT_ONCE));
            // (two blocks after an epoch's first its header is final by the votes in this one, as good as always)
            let (epochs, after) = (ask(first, EPOCH, n).ok_or(SILENT)?, ask(first + 2, EPOCH, n).ok_or(SILENT)?);
            if epochs.is_empty() || after.is_empty() {
                return Err(SILENT);
            }
            for (e, a) in epochs.iter().zip(&after) {
                let read = |raw: &[&Vec<u8>], light: &mut Light| light.take(&raw.iter().filter_map(|r| Header::read(r)).collect::<Vec<_>>());
                if read(&[e, a], light).is_err() {
                    let run = ask(light.next(), 1, RUN).ok_or(SILENT)?;
                    read(&run.iter().collect::<Vec<_>>(), light).map_err(|_| "it gives an epoch that its validators did not vote for")?;
                    began = run.first().and_then(|r| time(&Header::read(r)?));
                } else {
                    began = Header::read(e).and_then(|h| time(&h));
                }
            }
        }
        Ok(began)
    }

    /// What one node knows of the epochs since, taken over if nobody knew as much before.
    fn since(&self, mut light: Light, head: u64, ask: Apart) -> Result<(), &'static str> {
        let before = light.epoch.0;
        let Some(began) = Parlia::catch_up(&mut light, head, ask)? else { return Ok(()) };
        let mut k = self.known.lock().unwrap();
        if k.light.as_ref().is_some_and(|l| l.epoch.0 < light.epoch.0) {
            let (n, at, of) = ((light.epoch.0 - before) / EPOCH, light.epoch, light.newest().len());
            println!("the validators' votes for the epochs since hold ({n}): the last began with block {} ({}), with {of} validators", at.0, short(&at.1));
            // (the time in a header that is final: what a node says besides is only its word)
            (k.at, k.newest) = ((light.epoch.0, began), k.newest.max(light.last.0));
            k.heard.clear();
            k.light = Some(light);
        }
        Ok(())
    }

    /// The last epoch whose validators judge already, written down if it is another.
    fn keep(&self, k: &mut Known) {
        let (Some(file), Some(light)) = (&self.file, &k.light) else { return };
        if light.epoch.0 > k.kept && light.settled() {
            k.kept = light.epoch.0;
            let (kept, file) = (trust::Kept { last: light.epoch, from: k.from.clone(), by: k.by.clone() }, file.clone());
            // (down to the disk: nobody is to wait for that)
            let _ = std::thread::Builder::new().name("trust".into()).spawn(move || kept.keep(&file));
        }
    }
}

impl Rule for Shared {
    fn meet(&self, p: &mut Peer, head: &Block) -> Result<(), &'static str> {
        let light = self.0.light(shard_base::now_ns() / 1_000_000_000, &mut |hash| p.headers(Start::Hash(hash), 1, false, WAIT).ok()?.into_iter().next())?;
        self.0.since(light, head.number, &mut |first, step, n| p.headers_apart(first, step, n, WAIT).ok())
    }

    fn judge(&self, h: &Header, now: u64) -> Result<(), Not> {
        let ever = |e: Wrong| Not::Ever(e.to_string());
        let who = sealer(h).map_err(ever)?;
        let votes = Votes::of(h).map_err(ever)?;
        let (n, ms) = (h.number().unwrap_or(0), time(h).unwrap_or(0));
        if ms > (now + AHEAD) * 1000 {
            return Err(Not::Yet(format!("its time is {} s ahead of the clock here", ms / 1000 - now)));
        }
        let mut k = self.0.known.lock().unwrap();
        let (last, since) = (k.at.0, (now * 1000).saturating_sub(k.at.1));
        if n > last.saturating_add(FAR + since / BLOCK_MS) {
            return Err(Not::Yet(format!("the chain cannot have come to it: #{last} was final {} s ago", since / 1000)));
        }
        let Some(light) = &k.light else { return Err(Not::Yet("where to begin is not known yet".into())) };
        // (the next epoch's validators may be on their way: the headers that prove them are being asked for)
        light.set(n).map_err(|e| Not::Yet(e.to_string()))?.may(&who, h).map_err(ever)?;
        k.hear(h, votes.as_ref()).map_err(ever)?;
        k.why.clear();
        self.0.keep(&mut k);
        Ok(())
    }

    fn last(&self) -> Option<Point> {
        self.0.known.lock().unwrap().light.as_ref().map(|l| l.last)
    }

    fn wants(&self) -> Option<(Start, u64)> {
        let mut k = self.0.known.lock().unwrap();
        let next = k.light.as_ref()?.next();
        let due = k.newest >= next + 4 && k.asked.is_none_or(|t| t.elapsed() >= AGAIN);
        due.then(|| {
            k.asked = Some(Instant::now());
            (Start::Number(next), RUN)
        })
    }

    fn learn(&self, h: &Header) {
        let Ok(votes) = Votes::of(h) else { return };
        let mut k = self.0.known.lock().unwrap();
        // (only of the next epoch's first blocks is anything to be learnt before the block itself is judged)
        let due = k.light.as_ref().is_some_and(|l| {
            let sealed = |n| l.set(n).is_ok_and(|s| sealer(h).is_ok_and(|w| s.may(&w, h).is_ok()));
            h.number().is_some_and(|n| (l.next()..l.next() + 2 * RUN).contains(&n) && sealed(n))
        });
        if due {
            if let Err(e) = k.hear(h, votes.as_ref()) {
                k.why = format!("a header of block {}: {e}", h.number().unwrap_or(0));
            }
            self.0.keep(&mut k);
        }
    }

    fn time(&self, h: &Header) -> u64 {
        time(h).unwrap_or(0)
    }

    fn say(&self) -> String {
        let k = self.0.known.lock().unwrap();
        let Some(l) = &k.light else { return "\"turn\":null,\"validators\":null,\"justified\":null,\"trusted\":null,\"trusted_by\":null".into() };
        let turn = l.set(l.justified.0 + 1).map_or("null".into(), |s| {
            let (first, last) = s.turn(l.justified.0 + 1);
            format!("{{\"by\":\"0x{}\",\"from\":{first},\"to\":{last}}}", hex(&s.in_turn(first)))
        });
        // (servers' words, and a file's)
        let clean = |s: &str| s.chars().filter(|c| !c.is_control() && *c != '"' && *c != '\\').take(200).collect::<String>();
        let why = if k.why.is_empty() { String::new() } else { format!(",\"trouble\":\"{}\"", clean(&k.why)) };
        format!(
            "\"turn\":{turn},\"validators\":{{\"epoch\":{},\"number\":{}{why}}},\
             \"justified\":{{\"block\":{},\"hash\":\"0x{}\",\"votes\":{},\"of\":{}}},\"trusted\":\"{}\",\"trusted_by\":\"{}\"",
            l.epoch.0,
            l.newest().len(),
            l.justified.0,
            hex(&l.justified.1),
            k.voted.0,
            k.voted.1,
            clean(&k.from),
            clean(&k.by)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! header {
        ($n:literal) => {
            include_bytes!(concat!("../../bsc/tests/data/header-", $n, ".rlp")).as_slice()
        };
    }

    /// The first headers of two epochs, and those at which their validators begin to judge.
    const ALL: [&[u8]; 10] = [
        header!(141227000),
        header!(141227001),
        header!(141227002),
        header!(141227087),
        header!(141227088),
        header!(141228000),
        header!(141228001),
        header!(141228002),
        header!(141228087),
        header!(141228088),
    ];

    fn read(n: u64) -> Header<'static> {
        ALL.iter().filter_map(|r| Header::read(r)).find(|h| h.number() == Some(n)).unwrap()
    }

    fn seconds(n: u64) -> u64 {
        read(n).time().unwrap()
    }

    fn parlia(given: Option<[u8; 32]>) -> Parlia {
        Parlia { known: Mutex::default(), begin: Mutex::new(Begin { file: None, given, servers: Vec::new(), said: None, asked: None }), file: None }
    }

    /// A node that has these headers.
    fn node(first: u64, step: u64, n: u64) -> Option<Vec<Vec<u8>>> {
        Some((0..n).map_while(|i| ALL.iter().find(|r| Header::read(r).unwrap().number() == Some(first + i * step))).map(|r| r.to_vec()).collect())
    }

    /// The rule, begun from the first of the two epochs.
    fn begun() -> Shared {
        let first = read(141_227_000);
        let rule = parlia(Some(first.hash()));
        rule.light(seconds(141_227_000) + 5, &mut |hash| (hash == first.hash()).then(|| first.raw.to_vec())).unwrap();
        Shared(Arc::new(rule))
    }

    #[test]
    fn a_block_stands_if_a_validator_made_it_who_may_and_else_never_or_not_yet() {
        let r = begun();
        let judge = |raw: &[u8], now: u64| r.judge(&Header::read(raw).unwrap(), now);
        let now = seconds(141_227_088) + 1;
        // (the votes in it are for the one before, by the validators of the epoch before: nothing is learnt from them)
        assert_eq!((judge(header!(141227088), now), r.last().map(|l| l.0)), (Ok(()), Some(141_227_000)));
        // one that the validators of the epoch before made: they are not known
        assert!(matches!(judge(header!(141227087), now), Err(Not::Yet(w)) if w.contains("141227087")));
        // another byte of what its maker signed: somebody else made it, or nobody
        let mut raw = header!(141227088).to_vec();
        raw[40] ^= 1;
        assert!(matches!(judge(&raw, now), Err(Not::Ever(_))));
        // a clock that is behind, and a number that the chain cannot have come to by now
        assert!(matches!(judge(header!(141228087), now), Err(Not::Yet(w)) if w.contains("ahead of the clock")));
        let late = seconds(141_228_087);
        r.0.known.lock().unwrap().at.1 = late * 1000;
        assert!(matches!(judge(header!(141228087), late), Err(Not::Yet(w)) if w.contains("cannot have come")));
        r.0.known.lock().unwrap().at.1 = seconds(141_227_000) * 1000;
        // the block before it has two thirds of the votes, and the one before that is final by them
        assert_eq!((judge(header!(141228087), late), r.last()), (Ok(()), Some((141_228_085, r.0.known.lock().unwrap().light.as_ref().unwrap().last.1))));
        assert_eq!(r.last().map(|l| l.0), Some(141_228_085));
        // votes that are not what its validators signed
        let mut raw = header!(141228000).to_vec();
        let at = read(141_228_000).fields[12].body.as_ptr() as usize + read(141_228_000).fields[12].body.len() - 65 - 60 - header!(141228000).as_ptr() as usize;
        raw[at] ^= 1;
        assert!(matches!(judge(&raw, late), Err(Not::Ever(_))));
    }

    #[test]
    fn the_validators_of_the_next_epoch_are_learnt_from_the_blocks_that_are_heard() {
        let r = begun();
        for n in [141_228_000, 141_228_001, 141_228_002] {
            assert_eq!(r.judge(&read(n), seconds(n) + 1), Ok(()), "{n}");
            let epoch = r.0.known.lock().unwrap().light.as_ref().unwrap().epoch.0;
            assert_eq!(epoch, if n == 141_228_002 { 141_228_000 } else { 141_227_000 }, "{n}");
        }
        assert!(r.wants().is_none(), "nothing is missing");
        assert_eq!(r.judge(&read(141_228_088), seconds(141_228_088)), Ok(()));
        assert_eq!(r.last(), Some((141_228_086, read(141_228_087).parent())));
    }

    #[test]
    fn an_epoch_whose_first_blocks_were_not_heard_is_asked_for() {
        let r = begun();
        assert!(r.wants().is_none());
        assert_eq!(r.judge(&read(141_228_087), seconds(141_228_087)), Ok(()), "the old ones judge still");
        assert!(matches!(r.wants(), Some((Start::Number(141_228_000), RUN))) && r.wants().is_none(), "once, and again after a while");
        // until then nobody knows who may make block 88
        assert!(matches!(r.judge(&read(141_228_088), seconds(141_228_088)), Err(Not::Yet(_))));
        for h in node(141_228_000, 1, RUN).unwrap() {
            r.learn(&Header::read(&h).unwrap());
        }
        assert_eq!(r.judge(&read(141_228_088), seconds(141_228_088)), Ok(()));
    }

    #[test]
    fn a_node_is_asked_for_the_trusted_header_and_for_the_epochs_since_and_one_that_lies_is_of_no_use() {
        let (r, now) = (begun(), seconds(141_228_088));
        let begun_by = |ask: &mut dyn FnMut([u8; 32]) -> Option<Vec<u8>>| parlia(Some(read(141_227_000).hash())).light(now, ask).map(|l| l.epoch.0);
        assert_eq!(begun_by(&mut |_| Some(header!(141227000).to_vec())), Ok(141_227_000));
        assert!(begun_by(&mut |_| None).is_err() && begun_by(&mut |_| Some(header!(141228000).to_vec())).is_err() && begun_by(&mut |_| Some(vec![1, 2])).is_err());
        // the epochs since: a node without them; one with another epoch than the validators voted for; one that has them
        let light = || r.0.light(now, &mut |_| unreachable!("it is known")).unwrap();
        let epoch = || light().epoch.0;
        assert!(r.0.since(light(), 141_228_088, &mut |_, _, _| Some(Vec::new())).is_err() && r.0.since(light(), 141_228_088, &mut |_, _, _| None).is_err());
        let mut other = header!(141228000).to_vec();
        let at = read(141_228_000).fields[12].body.as_ptr() as usize - header!(141228000).as_ptr() as usize;
        other[at + 40] ^= 1;
        let mut liar = |first: u64, step: u64, n: u64| if first == 141_228_000 { Some(vec![other.clone()]) } else { node(first, step, n) };
        assert!(r.0.since(light(), 141_228_088, &mut liar).unwrap_err().contains("did not vote"));
        assert_eq!(epoch(), 141_227_000);
        // (nothing to ask for before the epoch's third block)
        assert_eq!(r.0.since(light(), 141_228_001, &mut |_, _, _| unreachable!()), Ok(()));
        assert_eq!((r.0.since(light(), 141_228_088, &mut node), epoch()), (Ok(()), 141_228_000));
        assert_eq!(r.judge(&read(141_228_088), now), Ok(()));
        // one that gives the first two only where the third has no votes: by the run
        let r = begun();
        let light = || r.0.light(now, &mut |_| unreachable!()).unwrap();
        let mut gaps = |first: u64, step: u64, n: u64| if first == 141_228_002 { node(141_228_001, 1, 1) } else { node(first, step, n) };
        assert_eq!((r.0.since(light(), 141_228_088, &mut gaps), light().epoch.0), (Ok(()), 141_228_000));
    }

    #[test]
    fn a_beginning_that_is_older_than_a_day_is_none_and_so_is_a_light_that_was_cut_off_for_as_long() {
        let (first, second) = (read(141_227_000), read(141_228_000));
        let rule = parlia(None);
        let known = |h: &Header| trust::Kept { last: (h.number().unwrap(), h.hash()), from: "5:0x01".into(), by: "somebody".into() };
        rule.begin.lock().unwrap().file = Some(known(&first));
        let mut ask = |hash: [u8; 32]| [&first, &second].into_iter().find(|h| h.hash() == hash).map(|h| h.raw.to_vec());
        let (day, t) = (LOCKED, seconds(141_227_000));
        // the file's block, a day old and a second; the next beginning would be the servers' (none here)
        assert!(rule.light(t + day + 1, &mut ask).unwrap_err().contains("not known") && rule.begin.lock().unwrap().file.is_none());
        rule.begin.lock().unwrap().file = Some(known(&first));
        assert_eq!(rule.light(t + day, &mut ask).map(|l| l.epoch.0), Ok(141_227_000));
        let began = |rule: &Parlia| {
            let k = rule.known.lock().unwrap();
            (k.from.clone(), k.kept)
        };
        assert_eq!(began(&rule), ("5:0x01".to_string(), 141_227_000));
        // it runs, and hears of nothing that is final for longer: what the servers say by then is another beginning
        rule.begin.lock().unwrap().said = Some((141_228_000, second.hash()));
        assert_eq!(rule.light(t + day, &mut ask).map(|l| l.epoch.0), Ok(141_227_000));
        assert_eq!(rule.light(t + day + 1, &mut ask).map(|l| l.epoch.0), Ok(141_228_000));
        assert_eq!(began(&rule), (written((141_228_000, second.hash())), 0));
    }

    #[test]
    fn the_last_epoch_is_written_down_once_its_validators_judge() {
        let file = std::env::temp_dir().join(format!("evm-shard-parlia-{}", std::process::id())).to_string_lossy().into_owned();
        let mut rule = parlia(None);
        rule.file = Some(file.clone());
        let first = read(141_227_000);
        rule.begin.lock().unwrap().said = Some((141_227_000, first.hash()));
        rule.light(seconds(141_227_000), &mut |_| Some(first.raw.to_vec())).unwrap();
        let r = Shared(Arc::new(rule));
        // (from the 88th on they judge: that one is not final yet)
        r.judge(&read(141_227_088), seconds(141_227_088)).unwrap();
        assert_eq!(r.0.known.lock().unwrap().kept, 0);
        for n in [141_228_000, 141_228_001] {
            r.judge(&read(n), seconds(n)).unwrap();
        }
        assert_eq!(r.0.known.lock().unwrap().kept, 141_227_000);
        let until = Instant::now() + Duration::from_secs(10);
        while !std::path::Path::new(&file).exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let kept = trust::Kept::of(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        let at = (141_227_000, first.hash());
        assert_eq!((kept.last, kept.from, kept.by), (at, written(at), "0 public servers that agree".to_string()));
    }

    #[test]
    fn what_there_is_to_say_is_json() {
        let r = begun();
        r.judge(&read(141_228_087), seconds(141_228_087)).unwrap();
        r.0.known.lock().unwrap().why = "a \"word\"\n of a server".into();
        let s = format!("{{{}}}", r.say());
        assert!(shard_base::json::valid(s.as_bytes()), "{s}");
        for part in ["\"justified\":{\"block\":141228086,", "\"votes\":21,\"of\":21", "\"from\":141228080,\"to\":141228087", "a word of a server"] {
            assert!(s.contains(part), "{part} in {s}");
        }
        assert!(shard_base::json::valid(format!("{{{}}}", Shared(Arc::new(parlia(None))).say()).as_bytes()));
    }
}
