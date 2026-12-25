//! What the door does for whoever sends transactions: it hands them to the sequencer and tells what came of that, counts them
//! until a block has them, tells what one costs before it is signed or sent, what others pay for their place, and writes and
//! passes on Base's conditions.
//!
//! What is told of a transaction has to be true as far as it goes: whoever is told that one was refused signs another in its
//! place, and pays twice if the first was taken all the same. So "refused" (-32000) is said only where every sequencer that got it
//! said so of its first coming from here, in words that are known to say it, and its number is not used (by their words or by the
//! newest proof), or where a block has another one of its sender's with its number.
//! Everything else that is no yes is told as not known (-32007). And whatever anybody said, if a block has it by the feed, it was
//! taken.

use super::*;
use crate::cost::{self, Unsigned, L1, L1_BLOCK, L1_SLOTS};
use crate::offer;
use crate::sent;
use crate::tips::{self, What};
use crate::txs::{self, Tx};
use crate::uni::small;
use crate::validity;
use crate::web;
use std::sync::mpsc::RecvTimeoutError;

/// How long a sequencer's answer is waited for, whoever asked at the door being gone by then: to end the connection early takes
/// the transaction out of the queue of one of Arbitrum's kind. And how long an answer may be.
const ANSWER: (Duration, usize) = (Duration::from_secs(60), 1 << 20);
/// How long the feed is waited for, which may show in a block what was refused; and how long it may take to fetch what is told of
/// an account.
const SHOWS: Duration = Duration::from_secs(1);
/// Blocks whose tips are told, if nobody says how many; and at the most (as many as are remembered).
const TIPS_OF: (u64, u64) = (100, 1024);
/// For so many blocks a price is a condition, if nobody says for how many.
const PRICED: u64 = 10;

/// A transaction signed for this chain.
struct Signed {
    raw: Vec<u8>,
    hash: Word,
    /// What it says and whose it is. None: its signature does not read (that is the sequencer's to say).
    tx: Option<Tx>,
}

/// What a sequencer said of one.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Taken,
    /// It has it already.
    Known(String),
    Refused(String),
    /// It did not answer, or not whether it took it.
    Unsure(String),
}

fn verdict(to: &str, answer: Result<web::Answer, String>) -> Verdict {
    let (status, e) = match answer.map(|a| (a.status, rpc::read_answer(to, &a, true))) {
        Ok((_, Ok(_))) => return Verdict::Taken,
        Err(e) | Ok((_, Err(rpc::Failure::Other(e)))) => return Verdict::Unsure(e),
        Ok((status, Err(rpc::Failure::Rpc(e)))) => (status, e),
    };
    let said = text_of(rpc::member(&e, "message").unwrap_or(&e));
    let (why, low, all) = (format!("{}: {}", web::shown(to), web::words(to, &said, usize::MAX)), txs::words_of(&said), txs::words_of(&e));
    let has = |words: &[&str]| words.iter().any(|w| low.contains(w));
    if has(&["already known", "known transaction", "already imported"]) {
        return Verdict::Known(why);
    }
    let code = rpc::member(&e, "code").map_or("", str::trim);
    // its own failure, or its own time that was over: where the transaction was by then it does not say. (A used number that its message
    // tells of is judged by whoever asked; one that only its `data` tells of is not seen there)
    let not_said = code == "-32603" || txs::MAY_HAVE.iter().any(|w| all.contains(w) && !(*w == "nonce too low" && low.contains(w)));
    // (that the question does not read, or was one too many, is said before anything is done with it)
    let not_read = status == 429 || ["-32700", "-32600", "-32601", "-32602"].contains(&code);
    if !not_said && (not_read || has(&txs::REFUSALS)) { Verdict::Refused(why) } else { Verdict::Unsure(why) }
}

/// An amount of wei, as the door's own answers write one: digits, as text (it may be more than others' numbers hold).
fn wei(w: &Word) -> String {
    small(w).map_or_else(|| format!("\"0x{}\"", hex(w)), |x| format!("\"{x}\""))
}

fn or_null<T: ToString>(x: Option<T>) -> String {
    x.map_or("null".into(), |x| x.to_string())
}

impl Node {
    /// The number of an account's next transaction as `pending` counts it: `next` by the view, then what was heard of it in the
    /// blocks after that, then what went from here and is in no block yet. `ran`: the number by what was run after the view (0:
    /// nothing was).
    pub(super) fn counted(&self, v: &View, a: &Address, next: u64, ran: u64) -> u64 {
        // (one whose block is heard only once these were gone through is not said by them: it counts as on its way)
        let seen = self.heads.newest().map_or(0, |x| x.0);
        let (next, came) = self.next_nonce(v, a, next);
        let (now, mut book) = (shard_base::now_ns(), self.out.book());
        book.in_blocks(now, |h| self.heads.wait_for(h, Instant::now()).is_some_and(|p| p.block <= seen));
        book.next(a, next.max(ran), came, sent::times(self.nitro).1, now)
    }

    fn signed(&self, raw_hex: &str) -> Result<Signed, Refusal> {
        let mut raw = Vec::new();
        if !raw_hex.starts_with("0x") || !shard_base::put::unhex(raw_hex.as_bytes(), &mut raw) || raw.is_empty() {
            return refuse(-32602, "a signed transaction's bytes are asked for");
        }
        match txs::chain_of(&raw) {
            Some(Some(c)) if c == self.chain => {}
            Some(None) => return refuse(-32602, "a transaction signed for no chain (before EIP-155): not passed on"),
            Some(Some(c)) => return refuse(-32602, format!("a transaction of chain {c}: this is chain {}", self.chain)),
            None => return refuse(-32602, "not a signed transaction"),
        }
        Ok(Signed { hash: keccak256(&raw), tx: txs::read(&raw, self.chain), raw })
    }

    /// A signed transaction handed to the sequencer (every `--send-to` at once: the first that takes it answers).
    pub(super) fn send(&self, raw_hex: &str, until: Instant) -> Result<String, Refusal> {
        let s = self.signed(raw_hex)?;
        self.pass_on(&s, "eth_sendRawTransaction", &[text(raw_hex)], sent::times(self.nitro).0, until)
    }

    /// The numbers that a transaction uses if it runs, and whose: its sender's, and those of whoever takes on code by it.
    fn uses(&self, s: &Signed) -> Vec<(Address, u64)> {
        let Some(t) = &s.tx else { return Vec::new() };
        let mut all = vec![(t.from, t.nonce)];
        for x in txs::authorizations(&s.raw, self.chain).iter().take(AUTHORIZED) {
            let Some(by) = x.by() else { continue };
            // (of the sender, or of one who authorized before, nothing comes of any but the number after that)
            if all.iter().rev().find(|u| u.0 == by).is_none_or(|u| u.1.checked_add(1) == Some(x.number)) {
                all.push((by, x.number));
            }
        }
        all
    }

    /// `lasts`: for how long it may still come into a block, and is counted.
    fn pass_on(&self, s: &Signed, method: &str, params: &[String], lasts: Duration, until: Instant) -> Result<String, Refusal> {
        if self.out.to.is_empty() {
            return refuse(-32006, "nowhere to send it (--send-to)");
        }
        let in_a_block = |by: Instant| self.heads.wait_for(&s.hash, by).is_some();
        if in_a_block(Instant::now()) {
            return Ok(data(&s.hash));
        }
        if let Some(t) = &s.tx {
            self.not_used(t)?;
        }
        // (known from before it goes: a block may have it before anybody answers)
        let uses = self.uses(s);
        let (went, before) = {
            let (mut book, went) = (self.out.book(), shard_base::now_ns());
            // (whoever was told so may have signed another by now)
            if book.refused_since(&s.hash, rpc::came(until)) {
                return refuse(-32010, "it was refused a moment ago where it was sent, for another who sent the same: ask again");
            }
            (went, book.goes(s.hash, uses, lasts, went))
        };
        let body: Arc<str> = rpc::call_body(method, params).into();
        let (mut why, mut asked, mut unsure, mut looked) = (Vec::new(), 0, false, false);
        let (tell, told) = channel();
        for to in &self.out.to {
            let (addr, to, tell, body) = (web::shown(&to.addr), to.clone(), tell.clone(), body.clone());
            let asks = std::thread::Builder::new().name("send-to".into()).spawn(move || {
                let posted = to.post(&body, ANSWER.0, ANSWER.1);
                // (nobody waits for it any more)
                let _ = tell.send((to, posted));
            });
            match asks {
                Ok(_) => asked += 1,
                Err(e) => why.push(format!("{addr}: no thread here to send it with: {e}")),
            }
        }
        drop(tell);
        if asked == 0 {
            self.out.book().refused(&s.hash, went);
            return refuse(-32010, format!("it has not gone: {}: ask again", why.join("; ")));
        }
        // (its sender's next transactions are judged by what is held of him; and the next base fee is told with a refusal)
        if let (Some(t), Some(v)) = (&s.tx, self.newest()) {
            let fee = self.nitro.then(|| (nitro::ARBOS, [nitro::arbos_slot(nitro::NEXT_BASE_FEE)].into()));
            self.keep(&v, &Keys { accounts: [t.from].into(), slots: fee.into_iter().collect(), ..Keys::default() });
        }
        // it went before, and nobody refused it for certain: what is said against its second coming is not said of the first, however
        // long ago that was. (Nor is that its price is too low now: they look at that before they look at its number)
        let (mut again, mut doubt) = (before, false);
        loop {
            let (to, posted) = match told.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(x) => x,
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    unsure = true;
                    why.push("no answer in time".to_string());
                    break;
                }
            };
            doubt |= posted.twice;
            match verdict(&to.addr, posted.answer) {
                Verdict::Refused(e) => {
                    let low = e.to_ascii_lowercase();
                    // (its number is used: perhaps by itself, whoever sent it and however long ago)
                    doubt |= low.contains("nonce too low");
                    // (these are said only of one whose number was looked at, and is not used)
                    looked |= ["nonce too high", "insufficient funds"].iter().any(|w| low.contains(w));
                    why.push(e);
                }
                Verdict::Unsure(e) => {
                    unsure = true;
                    why.push(e);
                }
                // (conditions go with it: it has it with those that it came with first, and nothing is said of these)
                Verdict::Known(e) if params.len() > 1 && (before || !posted.twice) => {
                    unsure = true;
                    why.push(e);
                }
                // (that it has it is no refusal, though it is written as one: programs take it for a used number, and sign another)
                Verdict::Taken | Verdict::Known(_) => {
                    self.out.book().taken(&s.hash, shard_base::now_ns());
                    return Ok(data(&s.hash));
                }
            }
        }
        // (the same bytes went once more meanwhile, for another call: what is said of these is not said of those)
        again |= self.out.book().of(&s.hash).is_some_and(|x| x.last() != went);
        // it may have gone before without this process knowing it (before its start, or another way): what is said of it refuses it only
        // if its number is proved not to be used; or, where no proof is to be had, if they looked at that
        if !unsure && !doubt && !again {
            again = s.tx.as_ref().is_some_and(|t| self.may_be_used(t, looked, until));
        }
        let passed = || s.tx.as_ref().filter(|t| self.passed_by(t).is_some());
        let shown = if (doubt || again) && !unsure && passed().is_none() { until.min(Instant::now() + SHOWS) } else { Instant::now() };
        if in_a_block(shown) {
            return Ok(data(&s.hash));
        }
        let mut why = why.join("; ");
        // (each of them refused this coming, and none because its number is used: it counts for its other comings, and no longer for this
        // one. There may be another by now: the proof was waited for, or the feed)
        let alone = !unsure && !doubt && self.out.book().refused(&s.hash, went);
        // (what is told of its sender may have to be fetched. After that it is looked once more whether the same went again meanwhile)
        let mut here = s.tx.as_ref().filter(|_| alone && !again).and_then(|t| self.known(t, until));
        if again || !alone || !self.out.book().ends(&s.hash) {
            let Some(t) = passed() else {
                // (what they said stands apart: programs look for words in an error's message, and sign another where they find some)
                let said = format!("{{\"hash\":{},\"said\":{}}}", data(&s.hash), text(&txs::quiet(&why)));
                return Err(Refusal { code: -32007, why: format!("it may have been taken all the same: shard_tx tells when a block has {}", data(&s.hash)), data: Some(said) });
            };
            why = format!("nonce too low: a block has another transaction of its sender's with number {} ({why})", t.nonce);
            self.out.book().refused(&s.hash, went);
            here = self.known(t, until);
            self.out.book().end(&s.hash);
        }
        match here {
            None => refuse(-32000, why),
            Some((here, json)) => Err(Refusal { code: -32000, why: format!("{why} (here: {here})"), data: Some(json) }),
        }
    }

    /// The other transaction of this one's sender with its number that a block has which was heard: then this one is in none, and
    /// never will be.
    fn passed_by(&self, t: &Tx) -> Option<Word> {
        self.heads.numbered(t.nonce).iter().filter_map(|raw| txs::read(raw, self.chain)).find(|o| o.from == t.from && o.hash != t.hash).map(|o| o.hash)
    }

    /// Another one with its number, for whoever is refused: the one that used it, or else one that went from here, which a block may have or come to have.
    /// If that was for the same payment, one with a later number would pay twice.
    fn beside(&self, t: &Tx) -> Option<(&'static str, Word)> {
        self.passed_by(t).map(|h| ("used_by", h)).or_else(|| self.out.book().beside(&t.hash, &t.from, t.nonce).map(|h| ("out", h)))
    }

    /// Does not pass on one whose number is proved to be used. It is refused for certain only where another one is known to have used
    /// it. Else it may have been itself: whoever signed it may have sent it another way, or from here before this process began, or
    /// so long ago that it is remembered no more. (Whatever is not proved is the sequencer's to judge.)
    fn not_used(&self, t: &Tx) -> Result<(), Refusal> {
        let Some(v) = self.newest().filter(|v| !self.heads.dead(v.number(), &v.hash())) else { return Ok(()) };
        if v.account(&t.from).is_none_or(|x| x.nonce <= t.nonce) {
            return Ok(());
        }
        let (here, json) = self.known_at(&v, t, Instant::now()).unwrap_or_default();
        let (code, why) = if self.passed_by(t).is_some() {
            self.out.book().end(&t.hash);
            (-32000, format!("nonce too low: it has number {}, which another transaction of its sender's has used ({here})", t.nonce))
        } else {
            // (in no words that programs know: by those they would sign another. A node that stands still has no receipt however long it is asked: so by
            // its own newest block)
            (-32007, format!("its number, {}, is used, and whether by this very one is not known here: a node that has receipts tells, by that of {}, or by still having none a minute after it came to block {} ({here})", t.nonce, data(&t.hash), v.number()))
        };
        Err(Refusal { code, why, data: Some(json) })
    }

    /// Whether the number of one that is refused is proved to be used; or no proof of it is to be had in a moment, and none of those who
    /// refused it `looked` at it.
    fn may_be_used(&self, t: &Tx, looked: bool, until: Instant) -> bool {
        let Some(v) = self.newest().filter(|v| !self.heads.dead(v.number(), &v.hash())) else { return !looked };
        let _ = self.state(&v, t.from, None, until.min(Instant::now() + SHOWS));
        // (nor is it known what is in a block after the view's that did not come here)
        v.account(&t.from).map_or(!looked, |x| x.nonce > t.nonce) || !looked && self.heads.missing().0.iter().any(|n| *n > v.number())
    }

    /// What is known here of its sender's account, for whoever has to find out why a transaction was refused: in words, and as JSON.
    fn known(&self, t: &Tx, until: Instant) -> Option<(String, String)> {
        let (v, until) = (self.newest()?, until.min(Instant::now() + SHOWS));
        // (not to be had in that time: then nothing is told of it)
        let _ = self.state(&v, t.from, None, until);
        self.known_at(&v, t, until)
    }

    /// (The words are written so that nobody takes one of them for the reason: programs look for some in what they are told.)
    fn known_at(&self, v: &View, t: &Tx, until: Instant) -> Option<(String, String)> {
        let x = v.account(&t.from)?;
        let (next, has, fee) = (self.counted(v, &t.from, x.nonce, 0), wei(&word(&x.balance)), or_null(self.next_fee(v, until).ok()));
        let beside = self.beside(t);
        let same = beside.map_or_else(String::new, |(_, h)| format!("; {} has the number of this one", data(&h).trim_matches('"')));
        let words = format!("its account's next number is {next}{same}; proved at block {}: number {}, balance {} wei, base fee after it {fee} wei", v.number(), x.nonce, has.trim_matches('"'));
        Some((words, format!("{{\"next_nonce\":{next},\"block\":{},\"nonce\":{},\"balance\":{has},\"base_fee\":{fee}{}}}", v.number(), x.nonce, offer::named(beside))))
    }

    /// Where a transaction stands by the feed: the block the sequencer put it in, and how long after it was sent; and whether it is
    /// one of those by which its sender's next number is counted at `pending`.
    pub(super) fn tx(&self, hash: Word, wait_ms: u64, until: Instant) -> Result<String, Refusal> {
        let may = self.waiting.fetch_add(1, Relaxed) < WAITING;
        let place = self.heads.wait_for(&hash, until.min(Instant::now() + Duration::from_millis(if may { wait_ms.min(30_000) } else { 0 })));
        self.waiting.fetch_sub(1, Relaxed);
        if place.is_none() && wait_ms > 0 && !may {
            // (not "in no block after so long": that would be taken for an answer)
            return refuse(-32010, format!("no block has it yet, and {WAITING} others wait for theirs: ask again"));
        }
        let sent = self.out.book().of(&hash);
        let counted = place.is_none() && sent.as_ref().is_some_and(|s| self.is_counted(&hash, s));
        let sent = sent.map(|s| (s.at, s.took_ms));
        let ms = |a: u64, b: u64| format!("{:.1}", (a as f64 - b as f64) / 1e6);
        Ok(format!(
            "{{\"hash\":{},\"sent\":{},\"taken_after_ms\":{},\"block\":{},\"index\":{},\"heard_after_ms\":{},\"counted\":{}}}",
            data(&hash),
            or_null(sent.map(|s| s.0)),
            or_null(sent.and_then(|s| s.1).map(|t| format!("{t:.1}"))),
            or_null(place.map(|p| p.block)),
            or_null(place.map(|p| p.index)),
            or_null(place.and_then(|p| sent.map(|s| ms(p.heard, s.0)))),
            counted
        ))
    }

    /// Whether one that went from here, and is in no block, is among those that the count at `pending` goes by: not where one before
    /// it is missing, or came too late for it to be waited for, nor where another went after it with the same number. (Where its
    /// sender is not held nobody was counted yet: then whether its time is not over.)
    fn is_counted(&self, hash: &Word, s: &sent::Sent) -> bool {
        let (now, next) = (shard_base::now_ns(), self.ahead_of(Some("pending")));
        let view = next.as_ref().map(|n| n.on.clone()).or_else(|| self.newest());
        let Some((v, a, number)) = view.zip(s.sender()).and_then(|(v, a)| v.account(&a).map(|x| x.nonce).map(|n| (v, a, n))) else { return s.counts(now) };
        let run = next.and_then(|n| n.over.sure_account(&a)).map_or(0, |x| x.0);
        let seen = self.heads.newest().map_or(0, |x| x.0);
        let (next, came) = self.next_nonce(&v, &a, number);
        let mut book = self.out.book();
        book.in_blocks(now, |h| self.heads.wait_for(h, Instant::now()).is_some_and(|p| p.block <= seen));
        book.among(hash, next.max(run), came, sent::times(self.nitro).1, now)
    }

    /// What an OP Stack chain's state says of the price of a transaction's bytes, and whether its operator's fee is by Jovian's
    /// rule. None: it is no such chain.
    fn l1(&self, v: &View, until: Instant) -> Result<Option<(L1, bool)>, Refusal> {
        let Some((.., least)) = Header::read(&v.head.raw).and_then(|h| cost::rule(&h)) else { return Ok(None) };
        let slots = L1_SLOTS.map(|n| word(&[n]));
        let keys = Keys { accounts: [L1_BLOCK].into(), slots: [(L1_BLOCK, slots.into())].into(), ..Keys::default() };
        let read = || slots.map(|k| v.slot(&L1_BLOCK, &k));
        let lacks = v.account(&L1_BLOCK).is_none() || read().contains(&None);
        let got = if lacks { self.fetch(v, &keys, until) } else { Ok(()) };
        self.keep(v, &keys);
        got?;
        if !v.account(&L1_BLOCK).is_some_and(|x| x.has_code()) {
            return Ok(None);
        }
        Ok(Some((L1::read(read().map(Option::unwrap_or_default)), least.is_some())))
    }

    /// What a transaction costs, whole: one that is signed (its bytes), or a call as `eth_estimateGas` takes it, as if it were.
    pub(super) fn cost(&self, r: &Request, until: Instant) -> Result<String, Refusal> {
        let what = r.params.first().map_or("", String::as_str);
        let (signed, mut call, view, next) = if what.starts_with('{') {
            let (call, view, next) = self.asked_call(r)?;
            (None, call, view, next)
        } else {
            let s = self.signed(what)?;
            let Some(t) = &s.tx else { return refuse(-32602, "a transaction whose signature reads is asked for") };
            if t.sets_code || txs::light(&s.raw).is_none_or(|l| l.names) {
                return refuse(-32005, "it gives accounts code, or says beforehand what it will touch: what that costs is not reckoned here");
            }
            let (view, next) = self.at(r.params.get(1).map(String::as_str))?;
            let call = Call { from: t.from, to: t.to, data: t.data.clone(), value: t.value, gas: t.gas.min(CALL_GAS), gas_price: t.max_fee, tip: Some(t.tip), unpaid: true, aside: 0 };
            (Some(s), call, view, next)
        };
        let ahead = next.as_ref().map(|n| n.block);
        let mut after = self.after(&view, next);
        let (base_fee, by) = self.next_fee_by(&view, until)?;
        after.base_fee = u64::try_from(base_fee).ok();
        // (nobody said a price: what the block asks for, and no more)
        let (most, tip) = if call.gas_price > 0 { (call.gas_price, call.tip.unwrap_or(call.gas_price)) } else { (2 * base_fee, 0) };
        let tip = if self.nitro && !self.tips.load(Relaxed) { 0 } else { tip.min(most.saturating_sub(base_fee)) };
        let price = base_fee + tip;
        // it is run whoever pays for it, and at a price at which the block would have it
        let limit = signed.as_ref().and_then(|s| s.tx.as_ref()).map(|t| t.gas).or((call.gas < CALL_GAS).then_some(call.gas));
        call.unpaid = true;
        if call.gas_price > 0 {
            call.gas_price = call.gas_price.max(base_fee);
        }
        let ran = self.call(&view, Some(&after), &call, until)?.0;
        let mut fails = match &ran.out {
            _ if most < base_fee => Some(format!("max fee per gas less than block base fee: {most} and {base_fee}")),
            Out::Returned(_) => None,
            Out::Reverted(b) => Some(format!("execution reverted: 0x{}", hex(&b[..b.len().min(100)]))),
            Out::Halted(why) => Some(why.clone()),
        };
        let raw = match &signed {
            Some(s) => s.raw.clone(),
            None => {
                let nonce = view.account(&call.from).map_or(0, |x| self.counted(&view, &call.from, x.nonce, 0));
                Unsigned { chain: self.chain, nonce, tip, max_fee: most, gas: limit.unwrap_or(ran.gas), to: call.to, value: call.value, data: &call.data }.as_if_signed()
            }
        };
        // the part for its bytes: wei, how it comes to that, gas of its own that it is paid in; and the operator's fee
        let (mut fee, mut gas, mut operator, mut used) = (0, 0, None, ran.gas);
        let bytes = if self.nitro {
            let (unit, units) = (self.number_at(&view, nitro::ARBOS, nitro::arbos_slot(nitro::BYTES_PRICE), until)?, cost::units_most(raw.len()));
            // (a lower price of gas makes more gas of the same bytes: the limit has room for the least there can be in the next block)
            let gas_at = |price: u128| u64::try_from(unit * units / price.max(1)).unwrap_or(u64::MAX);
            let charged = gas_at(price);
            (gas, fee) = (gas_at(base_fee), charged as u128 * price);
            // the chain takes them off the limit before it runs anything: so it may have room for the run, and not for both. And what
            // the data costs at the least it holds against both together: where that is more, the bytes add nothing
            let whole = limit.unwrap_or(u64::MAX).min(call.gas.saturating_add(charged));
            let goes = match self.call(&view, Some(&after), &Call { gas: whole, aside: charged, ..call.clone() }, until) {
                Ok((x, _)) => {
                    used = x.gas.saturating_sub(charged);
                    matches!(x.out, Out::Returned(_))
                }
                Err(Refusal { code: -32000, .. }) => false,
                Err(e) => return Err(e),
            };
            if fails.is_none() && !goes {
                fails = Some(format!("out of gas: the chain takes up to {charged} of its limit of {} for its bytes before it runs it", or_null(limit)));
            }
            format!("{{\"size\":{},\"units\":{units},\"unit_price\":{unit},\"gas\":{charged},\"fee\":\"{fee}\",\"exact\":{}}}", raw.len(), unit == 0)
        } else if let Some((l1, jovian)) = self.l1(&view, until)? {
            let pressed = cost::pressed(&raw);
            (fee, operator) = (l1.fee(pressed), Some(l1.operator_fee(ran.gas, jovian)));
            format!("{{\"size\":{},\"pressed\":{pressed},\"fee\":\"{fee}\",\"exact\":{}}}", raw.len(), signed.is_some())
        } else {
            "null".into()
        };
        // (the least that it needs for the run, and what is taken off first beside that)
        let run = |g: u64| self.call(&view, Some(&after), &Call { gas: g.saturating_add(gas), aside: gas, ..call.clone() }, until).map(|x| x.0);
        let least = if matches!(ran.out, Out::Returned(_)) { Some(Self::least_from(&call, used, &run, &self.codeless(&view))?) } else { None };
        let execution = (used as u128).saturating_mul(price);
        Ok(format!(
            "{{\"block\":{},\"ahead\":{},\"tx\":{},\"fails\":{},\"gas\":{{\"used\":{},\"needs\":{},\"limit\":{}}},\"base_fee\":{base_fee},\"base_fee_by\":\"{by}\",\"tip\":{tip},\"price\":{price},\"execution\":\"{execution}\",\"bytes\":{bytes},\"operator_fee\":{},\"all\":\"{}\",\"run_in\":{{\"block\":{},\"time\":{}}},\"base_fee_block\":{}}}",
            view.number(),
            or_null(ahead),
            or_null(signed.map(|s| data(&s.hash))),
            or_null(fails.map(|f| text(&f))),
            used,
            or_null(least.map(|g| g.saturating_add(gas))),
            or_null(limit),
            or_null(operator.map(|x| format!("\"{x}\""))),
            execution.saturating_add(fee).saturating_add(operator.unwrap_or(0)),
            after.block,
            after.time,
            // (the state and the header say that of the block after theirs, and of none further on, whichever it is run in)
            view.number() + (by != "last block") as u64
        ))
    }

    /// The block that comes after what is asked of, as far as it is known: with nothing in it yet. What is still to be sent is in
    /// that one at the earliest, and it has a number of its own and often another second. Contracts look at both: a pool of Uniswap
    /// v3 writes its price down once a second, and on Base there are some that refuse in one block what they do in the next.
    fn after(&self, view: &Arc<View>, next: Option<Arc<Next>>) -> Next {
        let mut n = next.map_or_else(
            || {
                let env = view.env(self.chain, self.nitro);
                Next::of(view.clone(), env.time, env.number)
            },
            Arc::unwrap_or_clone,
        );
        let after = self.heads.of(n.block + 1);
        let time = after.as_ref().map(|b| b.time).or_else(|| if self.nitro { None } else { self.due(n.block, n.time) });
        n.time = n.time.max(time.unwrap_or_else(|| {
            // (one of Nitro's is made when there is something for it: by the clock, and by how far they are apart)
            let due = self.heads.of(n.block).map_or(n.heard, |b| b.heard) + self.apart().unwrap_or_default().as_nanos() as u64;
            self.heads.first_above(n.block).unwrap_or(due.max(shard_base::now_ns())) / 1_000_000_000
        }));
        n.l1_block = n.l1_block.max(after.map_or(0, |b| b.l1_block));
        n.block += 1;
        n
    }

    /// What others paid lately for their place: of the last blocks (100, or as many as are asked for), and of those of their
    /// transactions that have to do with a contract, or with a pool of the list.
    pub(super) fn tips_paid(&self, r: &Request) -> Result<String, Refusal> {
        let param = |i: usize| r.params.get(i).map(String::as_str).filter(|p| !matches!(*p, "null" | ""));
        let many = match param(0) {
            None => TIPS_OF.0,
            Some(w) => w.parse().ok().or_else(|| u64::from_str_radix(w.strip_prefix("0x")?, 16).ok()).filter(|n| (1..=TIPS_OF.1).contains(n)).ok_or(Refusal::from((-32602, format!("how many blocks: 1 to {}", TIPS_OF.1))))?,
        };
        let what = param(1).map(|key| self.what(key)).transpose()?;
        let (newest, _) = self.heads.newest().ok_or(Refusal::from((-32002, "no block is heard yet".to_string())))?;
        let fees = self.seen.fees();
        if fees.is_empty() {
            return refuse(-32002, "no block's header is proved yet, and with it its base fee");
        }
        let blocks = (newest.saturating_sub(many - 1)..=newest).filter_map(|n| self.heads.of(n));
        let told = tips::tell(blocks, &fees, what.as_ref(), |n, w| self.seen.changed(n, w));
        told.ok_or_else(|| (-32005, "nobody's transactions were heard in these blocks: they are where the sequencer's own blocks are (--chain)".to_string()).into())
    }

    fn what(&self, key: &str) -> Result<What, Refusal> {
        let pools = self.pools();
        if let Some(d) = pools.as_ref().and_then(|x| x.0.find(key)) {
            return Ok(What::pool(d));
        }
        match unhex(key) {
            Some(a) => Ok(What::contract(a)),
            None if pools.is_none() => refuse(-32002, "nothing is held yet, and so no pool is known"),
            None => refuse(-32001, format!("{key}: no pool of the list (its key or its name), and no address")),
        }
    }

    /// The second of the block after `n`, which has the second `time`, on a chain that makes its blocks by a timetable: one in so many
    /// seconds, or so many in each, as the OP Stack's do. None: too little was heard to say.
    fn due(&self, n: u64, time: u64) -> Option<u64> {
        let apart = self.apart()?.as_secs_f64();
        if apart > 0.75 {
            return Some(time + apart.round() as u64);
        }
        let in_a_second = (1.0 / apart).round() as u64;
        let second = |n: u64| self.heads.of(n).map(|b| b.time);
        // counted from the last that was the first of its second
        let first = (n.saturating_sub(2 * in_a_second) + 1..=n).rev().find(|f| second(f - 1).zip(second(*f)).is_some_and(|(before, its)| before < its))?;
        Some(second(first)? + (n + 1 - first) / in_a_second)
    }

    /// How far blocks are apart, by those of the last minutes. None: too few were heard to say.
    fn apart(&self) -> Option<Duration> {
        let (newest, heard) = self.heads.newest()?;
        let older = (1..=newest.min(2 * validity::BLOCKS)).rev().find_map(|d| self.heads.of(newest - d))?;
        let since = Duration::from_nanos(heard.saturating_sub(older.heard));
        (since >= Duration::from_secs(5)).then(|| (since / (newest - older.number) as u32).max(Duration::from_millis(1)))
    }

    /// The newest block that was heard; how many more are made in as long as Base has a transaction wait at the most; how far they
    /// are apart, or as Base makes them.
    fn pace(&self) -> Result<(u64, u64, Duration), Refusal> {
        let newest = self.heads.newest().ok_or(Refusal::from((-32002, "no block is heard yet".to_string())))?.0;
        let minute = Duration::from_secs(validity::SECONDS);
        let apart = self.apart().unwrap_or(minute / validity::BLOCKS as u32);
        Ok((newest, (minute.as_secs_f64() / apart.as_secs_f64()).ceil() as u64, apart))
    }

    fn knows_conditions(&self) -> Result<(), Refusal> {
        if validity::CHAINS.contains(&self.chain) { Ok(()) } else { refuse(-32005, "conditions are Base's alone: no other sequencer that is sent to from here reads them") }
    }

    /// A transaction that Base's sequencer puts into a block only while some conditions hold ([`validity`]).
    pub(super) fn send_if(&self, r: &Request, until: Instant) -> Result<String, Refusal> {
        self.knows_conditions()?;
        let raw_hex = r.params.first().map_or("", String::as_str);
        let s = self.signed(raw_hex)?;
        if matches!(s.raw[0], 3 | 4) {
            return refuse(-32602, "with conditions Base takes no transaction that carries blobs or gives accounts code");
        }
        // (the last block of its conditions may be gone because it ran: that is told first)
        if self.heads.wait_for(&s.hash, Instant::now()).is_some() {
            return Ok(data(&s.hash));
        }
        if let Some(t) = &s.tx {
            self.not_used(t)?;
        }
        let (newest, ahead, apart) = self.pace()?;
        let c = validity::read(r.params.get(1).map_or("", String::as_str), newest, ahead).map_err(|e| Refusal::from((-32602, e)))?;
        // (until the last block it can be in has been heard)
        let lasts = apart * (c.last - newest) as u32 + 2 * SHOWS;
        self.pass_on(&s, "base_sendRawTransactionValidity", &[text(raw_hex), c.json], lasts, until)
    }

    /// The usual condition: that a pool's price is between two, for some blocks.
    pub(super) fn if_price(&self, r: &Request) -> Result<String, Refusal> {
        self.knows_conditions()?;
        let bad = |w: &str| Refusal::from((-32602, w.to_string()));
        let param = |i: usize| r.params.get(i).map_or("", String::as_str);
        let x = self.pools().ok_or(Refusal::from((-32002, "nothing is held yet".to_string())))?;
        let d = x.0.find(param(0)).ok_or_else(|| Refusal::from((-32001, format!("{}: no pool of the list", param(0)))))?;
        let decimals = |t: Option<Address>| t.and_then(|a| x.1.of(&a)).map(|t| t.decimals as i32);
        let root = |i: usize| -> Result<[u8; 20], Refusal> {
            if param(i).starts_with("0x") {
                let root = word_of(param(i)).filter(|w| w[..12] == [0; 12]).ok_or_else(|| bad("a price as the pool has it (sqrtPriceX96) is of 160 bits"))?;
                return Ok(root[12..].try_into().unwrap());
            }
            let price: f64 = param(i).parse().map_err(|_| bad("two prices are asked for: token1 a token0, or 0x.. as the pool has it (sqrtPriceX96)"))?;
            let (Some(d0), Some(d1)) = (decimals(d.token0), decimals(d.token1)) else { return refuse(-32005, "how many decimals its tokens have is not known here: say the prices as the pool has them (sqrtPriceX96, 0x..)") };
            validity::root_of(price, (d0, d1)).ok_or_else(|| bad("no pool has such a price"))
        };
        let (from, to) = (root(1)?, root(2)?);
        if from > to {
            return Err(bad("the first price is the lower one"));
        }
        let (newest, ahead, _) = self.pace()?;
        let blocks = if param(3).is_empty() { PRICED.min(ahead) } else { param(3).parse().ok().filter(|n| (1..=ahead).contains(n)).ok_or_else(|| bad(&format!("for how many blocks: 1 to {ahead}")))? };
        Ok(validity::while_between(&d.holder, &d.words[0], &from, &to, newest + blocks))
    }

    /// How the lines to the sequencers stand, for the status.
    pub(super) fn lines_json(&self) -> String {
        self.out.to.iter().map(|w| w.json()).collect::<Vec<_>>().join(",")
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{follower, n, node, said, view};
    use super::*;
    use crate::far::testing::{serve, Chain, World};
    use crate::keep;
    use secp256k1::SecretKey;
    use shard_state::Account;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// A sequencer that answers one request after the other so -- a status and a body, or nothing at all -- whatever connection
    /// they come over, and after these keeps silent; and the bodies it was asked with. A greeting (GET) is no request.
    fn sequencer(says: &[(u32, &str)]) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let (addr, asked) = (l.local_addr().unwrap().to_string(), Arc::new(Mutex::new(Vec::new())));
        let (all, says) = (asked.clone(), Arc::new(Mutex::new(says.iter().map(|(s, b)| (*s, b.to_string())).collect::<VecDeque<_>>())));
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let (mut s, all, says) = (s, all.clone(), says.clone());
                std::thread::spawn(move || {
                    let mut b = [0u8; 65536];
                    while let Ok(n @ 1..) = s.read(&mut b) {
                        let text = String::from_utf8_lossy(&b[..n]).into_owned();
                        let (status, body) = match text.strip_prefix("POST ") {
                            None => (405, String::new()),
                            Some(t) => {
                                all.lock().unwrap().push(t.split_once("\r\n\r\n").unwrap().1.to_string());
                                says.lock().unwrap().pop_front().unwrap_or((0, String::new()))
                            }
                        };
                        if status == 0 || s.write_all(format!("HTTP/1.1 {status} so\r\ncontent-length: {}\r\n\r\n{body}", body.len()).as_bytes()).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (addr, asked)
    }

    /// One of another chain is told of and passed over where the blocks are signed. If all of them are, or where the blocks are what
    /// they agree on, the program ends.
    #[test]
    fn a_json_rpc_of_another_chain_ends_the_program_only_if_there_is_no_other_or_its_blocks_would_be_believed() {
        for (says, signed, ends) in [(vec![4663, 1], true, 0), (vec![1, 10], true, 1), (vec![4663, 1], false, 1), (vec![4663], false, 0)] {
            let fars: Vec<String> = says.iter().map(|n| sequencer(&[(200, &format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":\"{n:#x}\"}}"))]).0).collect();
            let (tell, told) = channel();
            let asks = crate::node::same_chain(&fars, 4663, signed, move |why: &str| tell.send(why.to_string()).unwrap());
            asks.into_iter().for_each(|t| t.join().unwrap());
            assert_eq!(told.try_iter().count(), ends, "{says:?} {signed}");
        }
    }

    const TAKES: &str = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":\"0x00\"}";

    fn refuses(code: i32, why: &str) -> String {
        format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{{\"code\":{code},\"message\":\"{why}\"}}}}")
    }

    fn key() -> SecretKey {
        SecretKey::from_slice(&[7; 32]).unwrap()
    }

    fn tx(chain: u64, nonce: u64) -> Vec<u8> {
        keep::Tx { chain, nonce, tip: 3, max_fee: 1 << 40, gas: 100_000, to: [9; 20], value: 0, data: vec![] }.signed(&key()).unwrap().0
    }

    /// A chain where the key's account has sent five, and its balance is 77 wei; the next base fee is 20,016,000 wei.
    fn world() -> World {
        let mut w = World::default();
        w.contracts.insert(keep::address_of(&key()), (Account { nonce: 5, balance: vec![77], ..Account::default() }, BTreeMap::new(), vec![]));
        w.contracts.insert(nitro::ARBOS, (Account { nonce: 1, ..Account::default() }, [(nitro::arbos_slot(nitro::NEXT_BASE_FEE), n(20_016_000)), (nitro::arbos_slot(nitro::BYTES_PRICE), n(10_000_000))].into(), vec![]));
        w
    }

    /// A node of it that sends there, and holds the account.
    fn sending(to: String) -> (Arc<Node>, Arc<Heads>, Arc<Mutex<Chain>>) {
        let (chain, heads) = (Arc::new(Mutex::new(Chain::default())), Arc::new(Heads::default()));
        chain.lock().unwrap().add(world());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![to]);
        heads.say(said(&chain, vec![]));
        view(&mut follower(node.clone(), vec![keep::address_of(&key())]));
        (node, heads, chain)
    }

    fn ask(node: &Node, method: &str, params: &str) -> String {
        rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{params}]}}"), node)
    }

    /// What of an answer is under these names, one in the other.
    fn of<'a>(said: &'a str, names: &[&str]) -> &'a str {
        names.iter().fold(said, |s, k| rpc::member(s, k).unwrap_or_else(|| panic!("{k}: {said}")))
    }

    fn sends(node: &Node, raw: &[u8]) -> String {
        ask(node, "eth_sendRawTransaction", &data(raw))
    }

    fn count(node: &Node, tag: &str) -> String {
        of(&ask(node, "eth_getTransactionCount", &format!("{},\"{tag}\"", data(&keep::address_of(&key())))), &["result"]).to_string()
    }

    fn heard(heads: &Heads, chain: &Mutex<Chain>, number: u64, txs: Vec<Vec<u8>>) {
        heads.say(Said { number, hash: n(number), txs, ..said(chain, vec![]) });
    }

    /// Another transaction with that number.
    fn other(nonce: u64) -> Vec<u8> {
        keep::Tx { chain: 4663, nonce, tip: 4, max_fee: 1 << 40, gas: 100_000, to: [9; 20], value: 0, data: vec![] }.signed(&key()).unwrap().0
    }

    /// What it says of whether it was taken: the code. The message of one that is not certain has none of the words by which programs
    /// (ethers, viem) find a reason to sign another in its place, nor anything that somebody else wrote.
    fn code(said: &str) -> &str {
        let (code, why) = (of(said, &["error", "code"]), of(said, &["error", "message"]).to_ascii_lowercase());
        let words = ["nonce", "too low", "already", "insufficient", "underpriced", "base fee less", "less than", "replay", "http"];
        assert!(code != "-32007" || !words.iter().any(|w| why.contains(w)), "{why}");
        code
    }

    #[test]
    fn what_went_from_here_counts_until_a_block_has_it_or_it_is_refused() {
        let poor = refuses(-32000, "insufficient funds for gas * price + value: have 77");
        // (a sequencer of the OP Stack says its refusals with a status that says so too)
        let (to, asked) = sequencer(&[(200, TAKES), (200, TAKES), (400, &poor), (200, &refuses(-32603, "it broke")), (200, &refuses(-32000, "already known")), (200, &refuses(-32000, "nonce too low: next 8"))]);
        let (node, heads, chain) = sending(to);
        let hash = |nonce: u64| data(&keccak256(&tx(4663, nonce)));
        assert_eq!((count(&node, "latest"), count(&node, "pending")), ("\"0x5\"".into(), "\"0x5\"".into()));
        assert_eq!(of(&sends(&node, &tx(4663, 5)), &["result"]), hash(5));
        assert_eq!(of(&sends(&node, &tx(4663, 6)), &["result"]), hash(6));
        assert_eq!((count(&node, "latest"), count(&node, "pending")), ("\"0x5\"".into(), "\"0x7\"".into()));
        assert_eq!(of(&ask(&node, "shard_tx", &hash(5)), &["result", "counted"]), "true");
        // refused: in the sequencer's words, then what is known here; and it is as if it had not gone
        let said = sends(&node, &tx(4663, 7));
        assert_eq!(of(&said, &["error", "code"]), "-32000");
        let why = of(&said, &["error", "message"]);
        assert!(why.contains(": insufficient funds for gas * price + value: have 77 (here: its account's next number is 7; proved at block 100: number 5, balance 77 wei, base fee after it 20016000 wei)"), "{why}");
        assert_eq!(of(&said, &["error", "data"]), "{\"next_nonce\":7,\"block\":100,\"nonce\":5,\"balance\":\"77\",\"base_fee\":20016000}");
        assert_eq!((count(&node, "pending"), of(&ask(&node, "shard_tx", &hash(7)), &["result", "sent"])), ("\"0x7\"".into(), "null"));
        // one whose number is proved to be used does not go; what the next one is, is told. Whether it used it itself is not known here
        // (it never went from here, or that was before a start), and that is what is said, until another one is heard that did
        let said = sends(&node, &tx(4663, 4));
        assert!(of(&said, &["error", "message"]).starts_with(&format!("\"its number, 4, is used, and whether by this very one is not known here: a node that has receipts tells, by that of {}, or by still having none a minute after it came to block 100 (its account's next number is 7; proved at block 100: number 5, ", hash(4).replace('"', "\\\""))), "{said}");
        assert_eq!((code(&said), of(&said, &["error", "data", "next_nonce"])), ("-32007", "7"));
        heard(&heads, &chain, 101, vec![other(4)]);
        let said = sends(&node, &tx(4663, 4));
        assert!(of(&said, &["error", "message"]).starts_with("\"nonce too low: it has number 4, which another transaction of its sender's has used (its account's next number is 7; "), "{said}");
        assert_eq!((code(&said), of(&said, &["error", "data", "next_nonce"]), asked.lock().unwrap().len()), ("-32000", "7", 3));
        assert_eq!(of(&said, &["error", "data", "used_by"]), data(&keccak256(&other(4))));
        // nobody knows whether it was taken: it counts
        let said = sends(&node, &tx(4663, 7));
        assert!(code(&said) == "-32007" && of(&said, &["error", "data", "said"]).contains("it broke") && of(&said, &["error", "data", "hash"]) == hash(7) && count(&node, "pending") == "\"0x8\"", "{said}");
        // it is sent again, and they have it: that is a yes; and once more: what is said against that is not said of the first
        assert!(of(&sends(&node, &tx(4663, 7)), &["result"]) == hash(7) && count(&node, "pending") == "\"0x8\"");
        let (t, said) = (Instant::now(), sends(&node, &tx(4663, 7)));
        assert!(code(&said) == "-32007" && of(&said, &["error", "data", "said"]).contains("its number is used: next 8") && t.elapsed() >= SHOWS && count(&node, "pending") == "\"0x8\"", "{said}");
        // a block has them: the count goes by that, and who sends one of them again is told that it was taken
        heard(&heads, &chain, 102, vec![tx(4663, 5), tx(4663, 6)]);
        assert_eq!(count(&node, "pending"), "\"0x8\"");
        assert_eq!(of(&sends(&node, &tx(4663, 6)), &["result"]), hash(6));
        let told = ask(&node, "shard_tx", &hash(6));
        assert_eq!((of(&told, &["result", "block"]), of(&told, &["result", "index"]), of(&told, &["result", "counted"])), ("102", "1", "false"));
        assert_eq!(asked.lock().unwrap().len(), 6);
        assert!(asked.lock().unwrap()[0].ends_with(&format!("\"method\":\"eth_sendRawTransaction\",\"params\":[{}]}}", data(&tx(4663, 5)))));
        // (the account is asked for with the next views, though it is not of the list; and what tells the next base fee)
        assert!(node.wanted.lock().unwrap().contains_key(&nitro::ARBOS));
    }

    /// (Found by a review: whoever raises the price of a payment, and is refused, was told the number after the one that is out, and paid twice with it.)
    #[test]
    fn a_refusal_names_the_other_one_that_has_its_number() {
        let (to, _) = sequencer(&[(200, TAKES), (400, &refuses(-32000, "replacement transaction underpriced"))]);
        let (node, ..) = sending(to);
        let first = data(&keccak256(&tx(4663, 5)));
        assert_eq!(of(&sends(&node, &tx(4663, 5)), &["result"]), first);
        let said = sends(&node, &other(5));
        assert_eq!((code(&said), of(&said, &["error", "data", "next_nonce"]), of(&said, &["error", "data", "out"])), ("-32000", "6", &first[..]), "{said}");
        assert!(of(&said, &["error", "message"]).contains(&format!("next number is 6; {} has the number of this one; proved at", first.trim_matches('"'))), "{said}");
    }

    /// One that went and was in no block that was heard may be in one that was not, and one that is not known here may have gone all
    /// the same: whoever sends it again is not told that it is refused, whatever is said against it now -- its price is looked at
    /// before its number --, unless a block has another one in its place.
    #[test]
    fn what_may_have_used_its_number_itself_is_not_told_as_refused() {
        let low = refuses(-32000, "nonce too low: next 9");
        let (to, asked) = sequencer(&[(200, &low), (200, &refuses(-32000, "max fee per gas less than block base fee: address 0x..")), (200, &low), (200, &refuses(-32000, "insufficient funds")), (200, &low), (200, &refuses(-32000, "please retry transaction"))]);
        let (node, heads, chain) = sending(to);
        let went = |nonce: u64| node.out.book().goes(keccak256(&tx(4663, nonce)), vec![(keep::address_of(&key()), nonce)], Duration::ZERO, shard_base::now_ns());
        // by the proof 4 is used, and it is not asked again
        for before in [false, true] {
            if before {
                went(4);
            }
            let said = sends(&node, &tx(4663, 4));
            assert!(code(&said) == "-32007" && said.contains("its number, 4, is used") && of(&said, &["error", "data", "next_nonce"]) == "5", "{said}");
        }
        // by the sequencer's word: of one that went, of one that nothing is known of (this process may have begun since); and one that
        // never went and is refused for another reason is refused
        for (nonce, before, says) in [(8, true, "-32007"), (8, true, "-32007"), (7, false, "-32007"), (6, false, "-32000")] {
            if before {
                went(nonce);
            }
            let said = sends(&node, &tx(4663, nonce));
            assert_eq!(code(&said), says, "{nonce}: {said}");
        }
        assert_eq!(asked.lock().unwrap().len(), 4);
        // a block has another one with its number: that is certain, whether it went before or not, and whatever is said of it now
        heard(&heads, &chain, 101, vec![other(8)]);
        for why in ["nonce too low: next 9", "please retry transaction"] {
            let said = sends(&node, &tx(4663, 8));
            assert!(code(&said) == "-32000" && of(&said, &["error", "message"]).starts_with("\"nonce too low: a block has another transaction of its sender's with number 8 (") && said.contains(why), "{said}");
        }
    }

    /// `counted` is what the count at `pending` goes by, and no more than that.
    #[test]
    fn what_is_told_to_be_counted_is_counted() {
        let (to, _) = sequencer(&[(200, TAKES); 5]);
        let (node, heads, chain) = sending(to);
        let counted = |raw: &[u8]| of(&ask(&node, "shard_tx", &data(&keccak256(raw))), &["result", "counted"]).to_string() == "true";
        // 5 is missing: 6 waits for it
        sends(&node, &tx(4663, 6));
        assert!(!counted(&tx(4663, 6)) && count(&node, "pending") == "\"0x5\"");
        sends(&node, &tx(4663, 5));
        assert!(counted(&tx(4663, 6)) && counted(&tx(4663, 5)) && count(&node, "pending") == "\"0x7\"");
        // another in the place of the last: it is that one that counts
        sends(&node, &other(6));
        assert!(!counted(&tx(4663, 6)) && counted(&other(6)) && count(&node, "pending") == "\"0x7\"");
        // the block has it; one that never went is not counted
        heard(&heads, &chain, 101, vec![tx(4663, 5), other(6)]);
        assert!(!counted(&tx(4663, 6)) && !counted(&other(6)) && !counted(&tx(4663, 7)) && count(&node, "pending") == "\"0x7\"");
        // his own transaction lets him take on code, and uses two of his numbers by that
        let raw = txs::testing::bringing(&key(), 4663, 7, &[txs::testing::authorizes(&key(), 4663, 8), txs::testing::authorizes(&key(), 4663, 11)]);
        assert_eq!(of(&sends(&node, &raw), &["result"]), data(&keccak256(&raw)));
        assert!(counted(&raw) && count(&node, "pending") == "\"0x9\"");
    }

    /// A line that ends without a word may have brought it all the same: a refusal of the second coming is not believed at once,
    /// and the feed is asked.
    #[test]
    fn what_went_twice_is_not_told_as_refused() {
        let low = refuses(-32000, "nonce too low");
        for (second, block, says) in [((200, TAKES), false, "\"result\":"), ((200, &refuses(-32000, "already known")[..]), false, "\"result\":"), ((200, &low[..]), true, "\"result\":"), ((200, &low[..]), false, "\"code\":-32007")] {
            let (to, asked) = sequencer(&[(0, ""), second]);
            let (node, heads, chain) = sending(to);
            node.out.to[0].keep(1, &STOP);
            // (whoever asks for the number of his next transaction is about to send it)
            assert!(count(&node, "latest") == "\"0x5\"" && node.lines_json().ends_with("\"wanted_s\":0}"));
            assert!(count(&node, "pending") == "\"0x5\"" && node.lines_json().ends_with("\"wanted_s\":599}"));
            let t = Instant::now();
            while !node.lines_json().contains("\"ready\":1") {
                assert!(t.elapsed() < Duration::from_secs(10), "{}", node.lines_json());
                std::thread::sleep(Duration::from_millis(10));
            }
            if block {
                let (heads, chain) = (heads.clone(), chain.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(300));
                    heard(&heads, &chain, 101, vec![tx(4663, 5)]);
                });
            }
            let said = sends(&node, &tx(4663, 5));
            assert!(said.contains(says), "{second:?} {block}: {said}");
            assert_eq!((asked.lock().unwrap().len(), count(&node, "pending")), (2, "\"0x6\"".to_string()));
        }
    }

    #[test]
    fn a_sequencers_words_are_told_apart() {
        let says = |status: u16, body: &str| verdict("https://a.b/0123456789abcdef", Ok(web::Answer { status, body: body.into() }));
        let of = |code: i32, why: &str| says(200, &refuses(code, why));
        assert_eq!(says(200, TAKES), Verdict::Taken);
        assert_eq!(of(-32000, "insufficient funds at /0123456789abcdef"), Verdict::Refused("https://a.b/..: insufficient funds at ..".into()));
        // (as Nitro v3.13.0 and Base's sequencer say it)
        for (code, why) in [
            (-32000, "nonce too high: address 0x01, tx: 9 state: 7"),
            (-32000, "nonce too low: address 0x01, tx: 6 state: 7"),
            (-32000, "max fee per gas less than block base fee: address 0x01, maxFeePerGas: 1 baseFee: 2"),
            (-32000, "intrinsic gas too low"),
            (-32000, "transaction type not supported"),
            (-32000, "unknown transaction type: transaction type not supported"),
            (-32000, "currently not accepting transactions due to expected surplus being below threshold"),
            (-32000, "transaction sender is not on the whitelist"),
            (-32011, "sequencer transaction queue is full"),
            (3, "execution reverted: STF"),
            (-32000, "replacement transaction underpriced"),
            (-32000, "validity predicates are not allowed on EIP-7702 transactions or delegated senders"),
            (-32000, "exceeds max transaction gas limit"),
            (-32000, "transaction's gas limit 20000000 exceeds maximum per-transaction gas limit 16777216"),
            (-32000, "gapped-nonce tx from delegated accounts"),
            (-32000, "no items in authorization list for EIP7702 transaction"),
            (-32000, "EIP-7702 transaction with empty auth list"),
            (-32000, "EIP-7702 transaction cannot be used to create contract"),
            (-32602, "whatever it is"),
            (-32601, "the method does not exist"),
        ] {
            assert!(matches!(of(code, why), Verdict::Refused(_)), "{why}");
        }
        // it broke, its time was over, it knows not what became of it; and words that nobody knows here
        for (code, why) in [
            (-32603, "nonce too low"),
            (-32000, "context deadline exceeded"),
            (-32000, "context canceled"),
            (-32002, "request timed out"),
            (-32000, "failed to publish transaction to any of the forwarding targets"),
            (-32000, "Post \\\"http://10.0.0.1:8547\\\": EOF"),
            (-32000, "502 Bad Gateway: <html>"),
            (-32000, "sequencer internal error"),
            (-32000, "internal error"),
            (-32000, "please retry transaction"),
            (-32010, "sequencer temporarily not available"),
            (-32000, "unknown transaction"),
            (-32000, "what is this?"),
            // (Reth has shown it to others by then)
            (-32003, "txpool is full: minimum priority fee per gas to admit is 1000000001 wei"),
        ] {
            assert!(matches!(of(code, why), Verdict::Unsure(_)), "{why}");
        }
        assert!(["Already known", "known transaction: 0x01", "transaction already imported"].iter().all(|why| matches!(of(-32000, why), Verdict::Known(_))));
        // a refusal that comes with a status of its own, and one of a question too many; a server that broke, or waited too long, with
        // whatever it says; no answer
        assert!(matches!(says(400, &refuses(-32602, "no")), Verdict::Refused(_)) && matches!(says(429, &refuses(-32005, "too often")), Verdict::Refused(_)));
        // what is the matter some say beside the message
        for (with, no) in [("nonce too low", false), ("already known", false), ("rlp: too few elements", true)] {
            let said = refuses(-32602, "Invalid params").replace("\"Invalid params\"", &format!("\"Invalid params\",\"data\":\"{with}\""));
            assert!(said.contains(with) && matches!(says(200, &said), Verdict::Refused(_)) == no, "{said}");
        }
        let low = refuses(-32000, "nonce too low");
        assert!(matches!(says(403, &low), Verdict::Refused(_)) && matches!(says(403, &refuses(-32000, "no")), Verdict::Unsure(_)));
        for (status, body) in [(400, "<html>"), (429, "<html>"), (502, &low[..]), (408, &low), (499, &low), (200, "{}")] {
            assert!(matches!(says(status, body), Verdict::Unsure(_)), "{status} {body}");
        }
        assert!(matches!(verdict("a:1", Err("a:1: cut off".into())), Verdict::Unsure(_)));
    }

    /// An account that is not held is no reason to wait: its first transaction goes at once, and it is held from then on.
    #[test]
    fn the_first_transaction_of_an_account_goes_without_a_question() {
        let (to, asked) = sequencer(&[(200, TAKES)]);
        let (chain, heads) = (Arc::new(Mutex::new(Chain::default())), Arc::new(Heads::default()));
        chain.lock().unwrap().add(world());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![to]);
        heads.say(said(&chain, vec![]));
        let mut f = follower(node.clone(), vec![[9; 20]]);
        view(&mut f);
        let me = keep::address_of(&key());
        let before = chain.lock().unwrap().asked.len();
        assert!(sends(&node, &tx(4663, 2)).contains("\"result\"") && asked.lock().unwrap().len() == 1);
        assert!(chain.lock().unwrap().asked.len() == before && node.newest().unwrap().account(&me).is_none());
        chain.lock().unwrap().add(world());
        heads.say(said(&chain, vec![]));
        assert_eq!(view(&mut f).account(&me).map(|x| x.nonce), Some(5));
        assert!(sends(&node, &tx(4663, 3)).contains("its number, 3, is used") && asked.lock().unwrap().len() == 1);
    }

    /// Clears its slot 9: more gas is needed than is used, for some is given back at the end.
    const CLEARS: &[u8] = &[0x5f, 0x60, 9, 0x55, 0x00];

    #[test]
    fn what_a_transaction_costs_is_told_whole_and_by_the_chains_own_rule() {
        let me = keep::address_of(&key());
        // Jovian's header: 250, 6, at least 1 wei; and what Ethereum costs, as Base's block 74,576,148 had it, with an operator's fee
        let mut w = World { extra: "01000000fa000000060000000000000001", ..world() };
        w.contracts.insert([9; 20], (Account { nonce: 1, ..Account::default() }, [(n(9), n(1)), (n(10), n(1))].into(), CLEARS.to_vec()));
        w.contracts.insert([8; 20], (Account { nonce: 1, ..Account::default() }, BTreeMap::new(), vec![0x5f, 0x5f, 0xfd]));
        let (weights, operator) = ((2269u128 << 96 | 1_055_762u128 << 64), (7u128 << 64 | 11));
        let l1 = [(1, 50_000_000u128), (3, weights), (7, 9_000_000), (8, operator)].map(|(k, x)| (n(k), word(&x.to_be_bytes())));
        w.contracts.insert(L1_BLOCK, (Account { nonce: 1, ..Account::default() }, l1.into(), vec![0xfe]));
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(w);
        for (on_nitro, pays) in [(false, true), (true, true), (false, false)] {
            let heads = Arc::new(Heads::default());
            let mut node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
            Arc::get_mut(&mut node).unwrap().nitro = on_nitro;
            heads.say(said(&chain, vec![]));
            view(&mut follower(node.clone(), vec![[9; 20]]));
            let base_fee = if on_nitro { 20_016_000u128 } else { 19_920_001 };
            let (tip, max_fee) = (5, if pays { base_fee + 3 } else { base_fee - 1 });
            let raw = keep::Tx { chain: 4663, nonce: 7, tip, max_fee, gas: 100_000, to: [9; 20], value: 0, data: vec![1; 40] }.signed(&key()).unwrap().0;
            let said = ask(&node, "shard_cost", &data(&raw));
            let is = |names: &[&str]| of(&said, &[&["result"][..], names].concat()).trim_matches('"').to_string();
            let number = |names: &[&str]| is(names).parse::<u128>().unwrap_or_else(|e| panic!("{e}: {names:?} {said}"));
            assert_eq!((number(&["base_fee"]), is(&["base_fee_by"]), number(&["tip"]), number(&["price"])), (base_fee, if on_nitro { "state" } else { "header" }.into(), if pays { 3 } else { 0 }, base_fee + if pays { 3 } else { 0 }));
            assert_eq!((is(&["block"]), is(&["ahead"]), is(&["tx"]), number(&["gas", "limit"])), ("100".into(), "null".into(), data(&keccak256(&raw)).trim_matches('"').into(), 100_000));
            assert_eq!(is(&["fails"]), if pays { "null".into() } else { format!("max fee per gas less than block base fee: {max_fee} and {base_fee}") });
            let (used, needs) = (number(&["gas", "used"]), number(&["gas", "needs"]));
            assert_eq!(number(&["execution"]), used * number(&["price"]));
            // the gas is what `eth_estimateGas` says of the same call: each to 1.5%, and that one takes its bytes for some more
            let call = format!("{{\"from\":{},\"to\":\"0x{}\",\"data\":\"0x{}\"}}", data(&me), "09".repeat(20), "01".repeat(40));
            let gas = u128::from_str_radix(of(&ask(&node, "eth_estimateGas", &call), &["result"]).trim_matches('"').trim_start_matches("0x"), 16).unwrap();
            assert!(used < needs && needs.abs_diff(gas) * 25 < gas, "{used} {needs} {gas}");
            let (fee, operator) = (number(&["bytes", "fee"]), if on_nitro { 0 } else { number(&["operator_fee"]) });
            if on_nitro {
                let units = 16 * (raw.len() as u128 + 5);
                assert_eq!((number(&["bytes", "units"]), number(&["bytes", "unit_price"]), number(&["bytes", "gas"]), is(&["bytes", "exact"]), is(&["operator_fee"])), (units, 10_000_000, 10_000_000 * units / number(&["price"]), "false".into(), "null".into()));
                assert_eq!(fee, number(&["bytes", "gas"]) * number(&["price"]));
            } else {
                assert_eq!((number(&["bytes", "pressed"]), number(&["bytes", "size"]), is(&["bytes", "exact"])), (cost::pressed(&raw) as u128, raw.len() as u128, "true".into()));
                // (a short one costs what a hundred bytes do)
                assert_eq!((fee, operator), (100_000_000 * (16 * 2269 * 50_000_000 + 1_055_762 * 9_000_000) / 1_000_000_000_000, used * 7 * 100 + 11));
            }
            assert_eq!(number(&["all"]), number(&["execution"]) + fee + operator);
            assert_eq!((is(&["run_in", "block"]), is(&["base_fee_block"])), ("101".into(), "101".into()));
            // a limit that is enough for the run: where the chain takes the gas for the bytes off it first it is not, and that is told
            let room = if on_nitro { 10_000_000 * number(&["bytes", "units"]) / base_fee } else { 0 };
            let tight = keep::Tx { chain: 4663, nonce: 7, tip, max_fee, gas: (needs - room) as u64 + 1, to: [9; 20], value: 0, data: vec![1; 40] }.signed(&key()).unwrap().0;
            let cost = ask(&node, "shard_cost", &data(&tight));
            let (fails, needs) = (of(&cost, &["result", "fails"]), of(&cost, &["result", "gas", "needs"]).parse::<u128>().unwrap());
            assert!(!pays || fails.starts_with(if on_nitro { "\"out of gas: the chain takes up to 1" } else { "null" }) && (needs > number(&["gas", "needs"]) - room + 1) == on_nitro, "{cost}");
            // what its data costs at the least (EIP-7623) is held against the run and the bytes together: a limit of just that is enough
            let least = 21_000 + 4_000 * 40;
            let long = keep::Tx { chain: 4663, nonce: 7, tip, max_fee, gas: least as u64, to: [9; 20], value: 0, data: vec![1; 4_000] }.signed(&key()).unwrap().0;
            let cost = ask(&node, "shard_cost", &data(&long));
            let is = |k: &[&str]| of(&cost, &[&["result"][..], k].concat()).trim_matches('"').parse::<u128>().unwrap();
            let bytes = if on_nitro { is(&["bytes", "gas"]) } else { 0 };
            assert!((!pays || of(&cost, &["result", "fails"]) == "null") && is(&["gas", "used"]) + bytes == least && (least..least * 102 / 100).contains(&is(&["gas", "needs"])), "{cost}");
            assert!(!on_nitro || bytes > 30_000 && is(&["all"]) == least * number(&["price"]), "{cost}");
            // the same as a call that nobody signed: no price said is the base fee, and its bytes are as many to a few
            let said = ask(&node, "shard_cost", &call);
            let is = |names: &[&str]| of(&said, &[&["result"][..], names].concat()).trim_matches('"').to_string();
            assert_eq!((is(&["tx"]), is(&["fails"]), is(&["tip"]), is(&["price"]), is(&["gas", "limit"]), is(&["gas", "used"])), ("null".into(), "null".into(), "0".into(), base_fee.to_string(), "null".into(), used.to_string()));
            assert!(is(&["bytes", "size"]).parse::<usize>().unwrap().abs_diff(raw.len()) <= 8 && is(&["bytes", "exact"]) == "false", "{said}");
            // one that fails costs what it used; whoever sends it is told why
            let said = ask(&node, "shard_cost", &call.replace(&"09".repeat(20), &"08".repeat(20)));
            assert!(of(&said, &["result", "fails"]).contains("execution reverted: 0x") && of(&said, &["result", "gas", "needs"]) == "null" && of(&said, &["result", "execution"]) != "\"0\"", "{said}");
        }
    }

    /// What is still to be sent is in the next block at the earliest. That has another number and often another second, and there are
    /// contracts that do otherwise then.
    #[test]
    fn what_it_costs_is_reckoned_as_in_the_block_after_the_one_that_is_asked_of() {
        // these end without an answer where NUMBER is that of block 100, or TIMESTAMP, or BASEFEE; or what ArbSys says is
        let ends_at = |what: u8, is: u32| [&[what, 0x63][..], &is.to_be_bytes(), &[0x14, 0x60, 11, 0x57, 0x00, 0x5b, 0xfe]].concat();
        let by_arbsys = vec![0x63, 0xa3, 0xb1, 0xb3, 0x1d, 0x5f, 0x52, 0x60, 32, 0x5f, 0x60, 4, 0x60, 28, 0x60, 0x64, 0x5a, 0xfa, 0x50, 0x5f, 0x51, 0x60, 100, 0x14, 0x60, 28, 0x57, 0x00, 0x5b, 0xfe];
        let mut w = World { extra: "01000000fa000000060000000000000001", ..world() };
        for (at, code) in [(4, ends_at(0x48, 20_000_000)), (5, by_arbsys), (6, ends_at(0x42, 1_797_000_100)), (7, ends_at(0x43, 100))] {
            w.contracts.insert([at; 20], (Account { nonce: 1, ..Account::default() }, BTreeMap::new(), code));
        }
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(w);
        for (on_nitro, numbered) in [(false, 7), (true, 5)] {
            // the next block was not heard yet; it is of the same second; it is of the next one
            for (next, fails) in [(None, false), (Some(1_797_000_100), true), (Some(1_797_000_101), false)] {
                let heads = Arc::new(Heads::default());
                let mut node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
                Arc::get_mut(&mut node).unwrap().nitro = on_nitro;
                heads.say(said(&chain, vec![]));
                view(&mut follower(node.clone(), vec![]));
                if let Some(time) = next {
                    heads.say(Said { number: 101, hash: n(101), time, ..said(&chain, vec![]) });
                }
                for (at, fails) in [(numbered, false), (6, fails)] {
                    let call = format!("{{\"to\":\"0x{}\"}}", hex(&[at; 20]));
                    let as_there = ask(&node, "eth_estimateGas", &call);
                    assert!(as_there.contains("\"error\"") && as_there.contains("-32000"), "{at}: {as_there}");
                    let cost = ask(&node, "shard_cost", &call);
                    let is = |k: &[&str]| of(&cost, &[&["result"][..], k].concat()).to_string();
                    assert_eq!((is(&["fails"]) != "null", is(&["block"]), is(&["run_in", "block"])), (fails, "100".into(), "101".into()), "{on_nitro} {next:?} {at}: {cost}");
                    let time: u64 = is(&["run_in", "time"]).parse().unwrap();
                    assert!(next.map_or(time > 1_797_000_101, |t| time == t), "{next:?}: {cost}");
                }
                // (who names no price is told that a unit costs nothing, as everywhere)
                let cost = ask(&node, "shard_cost", &format!("{{\"to\":\"0x{}\",\"maxFeePerGas\":\"0x10000000000\"}}", "04".repeat(20)));
                assert_eq!(of(&cost, &["result", "fails"]), "null", "{on_nitro}: {cost}");
            }
        }
    }

    #[test]
    fn the_second_of_a_block_not_heard_yet_is_counted_by_the_chains_timetable() {
        let (began, second) = (1_797_000_000, 1_000_000_000);
        // so many milliseconds apart; heard 700 ms after their time, and one late
        let heard = |apart: u64, missing: &[u64]| {
            let heads = Arc::new(Heads::default());
            for number in (1_001..=1_050).filter(|n| !missing.contains(n)) {
                let ms = (number - 1_000) * apart;
                let late = 700 + if number == 1_030 { 400 } else { 0 };
                heads.say(Said { number, hash: n(number), parent: None, state_root: None, header: None, time: began + ms / 1000, l1_block: 0, heard: began * second + (ms + late) * 1_000_000, txs: vec![] });
            }
            node(vec![], heads, vec![])
        };
        let due = |node: &Node, apart: u64, number: u64| node.due(number, began + (number - 1_000) * apart / 1000);
        for apart in [200, 250, 1000, 2000] {
            let node = heard(apart, &[]);
            for number in 1_040..=1_050 {
                assert_eq!(due(&node, apart, number), Some(began + (number + 1 - 1_000) * apart / 1000), "{apart} ms, after {number}");
            }
        }
        // blocks are missing: counted from the second before, and not guessed where that does not show either
        assert_eq!(due(&heard(200, &[1_050, 1_049]), 200, 1_048), Some(began + 9));
        assert_eq!(due(&heard(200, &[1_045]), 200, 1_049), Some(began + 10));
        assert_eq!(due(&heard(200, &[1_039, 1_044]), 200, 1_048), None);
    }

    /// A chain of neither kind: what it takes for bytes, if anything, is not known, and is told so.
    #[test]
    fn where_no_rule_for_the_bytes_is_known_none_is_told() {
        let (mut node, _, _) = sending("127.0.0.1:1".into());
        // (`sending` leaves no other holder of it)
        Arc::get_mut(&mut node).unwrap().nitro = false;
        let said = ask(&node, "shard_cost", &data(&tx(4663, 5)));
        assert_eq!((of(&said, &["result", "bytes"]), of(&said, &["result", "operator_fee"])), ("null", "null"));
        assert_eq!((of(&said, &["result", "base_fee_by"]), of(&said, &["result", "base_fee_block"])), ("\"last block\"", "100"));
        assert_eq!((of(&said, &["result", "gas", "used"]), of(&said, &["result", "gas", "needs"]), of(&said, &["result", "all"])), ("21000", "21000", &*format!("\"{}\"", 21_000u128 * 20_000_003)));
        for (what, why) in [("\"0x\"", "-32602"), ("{}, \"0x1\"", "-32003"), ("\"0x01c0\"", "not a signed transaction")] {
            assert!(ask(&node, "shard_cost", what).contains(why), "{what}: {}", ask(&node, "shard_cost", what));
        }
    }

    #[test]
    fn what_others_paid_is_told_at_the_door() {
        let (node, heads, chain) = sending("127.0.0.1:1".into());
        assert!(ask(&node, "shard_tips", "").contains("-32005"), "nothing but a block without transactions was heard");
        heard(&heads, &chain, 101, vec![tx(4663, 5), tx(4663, 6)]);
        heard(&heads, &chain, 102, vec![tx(4663, 7)]);
        let nine = format!("\"0x{}\"", "09".repeat(20));
        for (params, all) in [("".to_string(), "3"), ("\"0x64\"".into(), "3"), ("2".into(), "3"), ("1".into(), "1"), (format!("2,{nine}"), "3")] {
            let said = ask(&node, "shard_tips", &params);
            assert_eq!((of(&said, &["result", "txs", "all"]), of(&said, &["result", "txs", "p50"]), of(&said, &["result", "first", "least"])), (all, "3", "3"), "{params}: {said}");
            assert_eq!(rpc::member(of(&said, &["result"]), "of").map(|o| of(o, &["txs", "all"])), params.contains(&nine).then_some("3"));
        }
        for (params, why) in [("0", "-32602"), ("1025", "-32602"), ("\"many\"", "-32602"), ("10,\"v3-A-B-500\"", "-32001")] {
            assert!(ask(&node, "shard_tips", params).contains(why), "{params}");
        }
        *node.pools.write().unwrap() = None;
        assert!(ask(&node, "shard_tips", "10,\"v3-A-B-500\"").contains("-32002"), "no view, no pools");
        // where a base fee is not known, there is nothing to tell
        assert!(ask(&super::super::tests::node(vec!["127.0.0.1:1".into()], heads, vec![]), "shard_tips", "").contains("-32002"));
    }

    #[test]
    fn conditions_go_to_bases_sequencer_as_they_were_read_and_nowhere_else() {
        let known = refuses(-32000, "already known");
        let (to, asked) = sequencer(&[(200, TAKES), (400, &refuses(-32602, "at most 64")), (200, &known), (200, &known)]);
        let (mut node, heads, chain) = sending(to);
        let raw = data(&tx(84532, 5));
        let until = |last: u64| format!("{{\"validity\":[{{\"type\":\"block_number\",\"params\":{{\"value\":\"0x{last:x}\",\"op\":\"<=\"}}}}]}}");
        assert!(ask(&node, "shard_sendIf", &format!("{raw},{}", until(110))).contains("Base's alone") && ask(&node, "shard_ifPrice", "").contains("Base's alone"));
        {
            let n = Arc::get_mut(&mut node).unwrap();
            (n.chain, n.nitro) = (84532, false);
        }
        for (what, why) in [(format!("{raw},{}", until(100)), "is gone"), (format!("{raw},{}", until(401)), "400 is the last"), (raw.clone(), "are asked for"), (format!("{raw},{{\"validity\":[]}}"), "0 conditions"), (format!("{},{}", data(&tx(8453, 5)), until(110)), "of chain 8453")] {
            let said = ask(&node, "shard_sendIf", &what);
            assert!(said.contains("-32602") && said.contains(why), "{said}");
        }
        let said = ask(&node, "shard_sendIf", &format!("{raw},{}", until(110)));
        assert_eq!(of(&said, &["result"]), data(&keccak256(&tx(84532, 5))));
        assert!(asked.lock().unwrap()[0].ends_with(&format!("\"method\":\"base_sendRawTransactionValidity\",\"params\":[{raw},{{\"validity\":[{{\"type\":\"block_number\",\"params\":{{\"op\":\"<=\",\"value\":\"0x6e\"}}}}]}}]}}")), "{asked:?}");
        // it counts until its last block has been: ten blocks of 200 ms, and two seconds
        assert_eq!(count(&node, "pending"), "\"0x6\"");
        std::thread::sleep(Duration::from_millis(4200));
        assert_eq!(count(&node, "pending"), "\"0x5\"");
        // refused: told as any other
        let said = ask(&node, "shard_sendIf", &format!("{},{}", data(&tx(84532, 6)), until(110)));
        assert!(of(&said, &["error", "code"]) == "-32000" && said.contains("at most 64 (here: its account's next number is 5;"), "{said}");
        // one that they have from before may have come without conditions: they say nothing of these
        let said = ask(&node, "shard_sendIf", &format!("{},{}", data(&tx(84532, 6)), until(110)));
        assert!(code(&said) == "-32007" && of(&said, &["error", "data", "said"]).contains("already known"), "{said}");
        assert_eq!(of(&sends(&node, &tx(84532, 6)), &["result"]), data(&keccak256(&tx(84532, 6))));
        // the usual one is written here: of a pool of the list, by a price in whole tokens or as the pool has it
        let tokens = Tokens::read_text("A 0x0101010101010101010101010101010101010101 6 USD\nB 0x0202020202020202020202020202020202020202 18 ETH").unwrap();
        let code = [word(&[1; 20]), word(&[2; 20])].concat();
        let id = crate::pools::v4_id(&[1; 20], &[2; 20], 3000, 60, &[0; 20]);
        let list = format!("0x{}=v3-A-B-500\n0x{}=v3-A-C-500\nv4:0x{}=v4-A-B-3000-60", "77".repeat(20), "78".repeat(20), hex(&id));
        *node.pools.write().unwrap() = Some(Arc::new((Pools::of_list(&list, [4; 20], &tokens, &|_| Some(code.clone())), tokens)));
        let said = ask(&node, "shard_ifPrice", "\"v3-A-B-500\",0.0001,\"0.0002\"");
        let c = of(&said, &["result"]);
        assert_eq!(validity::read(c, 100, 300).map(|r| (r.json, r.last)), Ok((c.to_string(), 110)));
        assert!(c.contains(&format!("\"address\":\"0x{}\",\"slot\":\"0x0\"", "77".repeat(20))), "{c}");
        for (what, why) in [("\"v3-A-B-500\",0.0002,0.0001", "the lower one"), ("\"v3-A-B-500\",0.0001", "two prices"), ("\"v3-A-C-500\",1,2", "decimals"), ("\"v3-A-B-500\",0.0001,0.0002,301", "1 to 300"), ("\"v3-A-D-500\",1,2", "-32001"), ("\"v3-A-B-500\",0,1", "no pool has"), ("\"v3-A-B-500\",\"0x1\",\"0x1ffffffffffffffffffffffffffffffffffffffff\"", "160 bits")] {
            assert!(ask(&node, "shard_ifPrice", what).contains(why), "{what}: {}", ask(&node, "shard_ifPrice", what));
        }
        assert!(of(&ask(&node, "shard_ifPrice", "\"v3-A-C-500\",\"0x10\",\"0x20\",7"), &["result"]).contains("\"value\":\"0x6b\""), "their decimals do not matter then");
        // (a v4 pool's price lies in the contract that holds them all)
        let (said, slot) = (ask(&node, "shard_ifPrice", "\"v4-A-B-3000-60\",1e-6,2e-6"), hex(&crate::pools::v4_state(&id, 6)));
        assert!(of(&said, &["result"]).starts_with(&format!("{{\"validity\":[{{\"type\":\"storage\",\"params\":{{\"address\":\"0x{}\",\"slot\":\"0x{}\",\"mask\":\"0x{}\",\"op\":\">=\"", "04".repeat(20), slot.trim_start_matches('0'), "f".repeat(40))), "{said}");
        // a block has it, and the last one that its conditions name is gone: it is told as taken
        heard(&heads, &chain, 101, vec![tx(84532, 5)]);
        assert_eq!(of(&ask(&node, "shard_sendIf", &format!("{raw},{}", until(101))), &["result"]), data(&keccak256(&tx(84532, 5))));
    }

    /// It ran before this process began, or went another way: nobody here knows of it, and the sequencer looks at its price before it
    /// looks at its number.
    #[test]
    fn what_may_have_run_before_the_start_is_not_told_as_refused() {
        let low = refuses(-32000, "max fee per gas less than block base fee: address 0x..");
        // (and one that is behind the others looks at its number, and does not know yet that it is used)
        for (status, body, nonce, says) in [(200, low.clone(), 2, "-32007"), (429, refuses(-32005, "too often"), 2, "-32007"), (200, refuses(-32000, "insufficient funds"), 2, "-32007"), (200, low, 5, "-32000")] {
            let (to, asked) = sequencer(&[(status, &body)]);
            let (chain, heads) = (Arc::new(Mutex::new(Chain::default())), Arc::new(Heads::default()));
            chain.lock().unwrap().add(world());
            let node = node(vec![serve(chain.clone())], heads.clone(), vec![to]);
            heads.say(said(&chain, vec![]));
            // (its account is not held: nobody asked for it since the start)
            view(&mut follower(node.clone(), vec![[9; 20]]));
            let said = sends(&node, &tx(4663, nonce));
            assert!(code(&said) == says && asked.lock().unwrap().len() == 1, "{status} {nonce}: {said}");
        }
    }

    /// While something is fetched for the answer to the first -- its account's number, to judge by it; or the next base fee, to be told
    /// with it -- the same comes once more, by another call: what is said of the first is not said of that one.
    #[test]
    fn what_goes_again_while_something_is_fetched_is_not_told_as_refused() {
        static BY: Mutex<Option<Arc<Node>>> = Mutex::new(None);
        for held in [false, true] {
            let (to, _) = sequencer(&[(200, &refuses(-32000, "max fee per gas less than block base fee: address 0x.."))]);
            let (chain, heads) = (Arc::new(Mutex::new(Chain::default())), Arc::new(Heads::default()));
            chain.lock().unwrap().add(world());
            let node = node(vec![serve(chain.clone())], heads.clone(), vec![to]);
            heads.say(said(&chain, vec![]));
            // (where its account is held, it is the base fee that is asked for)
            view(&mut follower(node.clone(), vec![if held { keep::address_of(&key()) } else { [9; 20] }]));
            *BY.lock().unwrap() = Some(node.clone());
            chain.lock().unwrap().twist = Some(|t| {
                if let Some(node) = BY.lock().unwrap().take() {
                    node.out.book().goes(keccak256(&tx(4663, 5)), vec![(keep::address_of(&key()), 5)], Duration::from_secs(14), shard_base::now_ns());
                }
                t
            });
            let said = sends(&node, &tx(4663, 5));
            assert!(code(&said) == "-32007" && count(&node, "pending") == "\"0x6\"", "{held}: {said}");
        }
    }

    /// (Found by a review: whoever is told that it is refused may have sent it before, in a list, and given up waiting for that. When its turn
    /// had come the sequencer was given it.)
    #[test]
    fn what_was_refused_while_the_same_waited_in_a_list_does_not_go_after_that() {
        let (to, asked) = sequencer(&[(200, &refuses(-32000, "insufficient funds for gas * price + value: have 77")), (200, TAKES)]);
        let (node, ..) = sending(to);
        let one = |method: &str, params: &str| format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{params}]}}");
        let list = format!("[{},{}]", one("shard_tx", &format!("{},3000", data(&[3; 32]))), one("eth_sendRawTransaction", &data(&tx(4663, 5))));
        std::thread::scope(|s| {
            let list = s.spawn(|| rpc::reply(&list, &*node));
            let t = Instant::now();
            while node.waiting.load(Relaxed) == 0 {
                assert!(t.elapsed() < Duration::from_secs(20));
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(code(&sends(&node, &tx(4663, 5))) == "-32000" && !list.is_finished());
            let told = list.join().unwrap();
            assert_eq!(code(rpc::elements(&told)[1]), "-32010", "{told}");
        });
        assert_eq!((asked.lock().unwrap().len(), count(&node, "pending")), (1, "\"0x5\"".into()));
        // (sent anew it goes)
        assert_eq!(of(&sends(&node, &tx(4663, 5)), &["result"]), data(&keccak256(&tx(4663, 5))));
    }

    /// Nobody proves its account's number at this moment, so it is told as not known. But everybody refused it: it counts for nothing.
    #[test]
    fn what_is_refused_while_its_number_cannot_be_proved_is_not_counted() {
        let (to, _) = sequencer(&[(200, &refuses(-32000, "max fee per gas less than block base fee: address 0x.."))]);
        // (nothing is held yet, and nobody answers)
        let node = node(vec!["127.0.0.1:1".into()], Arc::new(Heads::default()), vec![to]);
        let said = sends(&node, &tx(4663, 5));
        assert!(code(&said) == "-32007" && node.out.book().of(&keccak256(&tx(4663, 5))).is_none(), "{said}");
    }

    /// A block after the newest proof did not come here: that one may have it.
    #[test]
    fn what_may_be_in_a_block_that_did_not_come_is_not_told_as_refused() {
        let low = refuses(-32000, "max fee per gas less than block base fee: address 0x..");
        let (to, _) = sequencer(&[(200, &low), (200, &low)]);
        let (node, heads, _) = sending(to);
        let block = |number: u64| heads.say(Said { number, hash: n(number), parent: None, state_root: Some(n(number)), header: None, time: 0, l1_block: 0, heard: shard_base::now_ns(), txs: vec![] });
        block(101);
        assert_eq!(code(&sends(&node, &tx(4663, 5))), "-32000");
        block(103);
        assert_eq!(code(&sends(&node, &tx(4663, 6))), "-32007");
    }

    #[test]
    fn a_refused_repetition_is_not_counted_anew() {
        let (to, _) = sequencer(&[(200, &refuses(-32000, "insufficient funds"))]);
        let (node, ..) = sending(to);
        // (it went long ago: its time is over)
        node.out.book().goes(keccak256(&tx(4663, 5)), vec![(keep::address_of(&key()), 5)], Duration::ZERO, shard_base::now_ns());
        assert_eq!(count(&node, "pending"), "\"0x5\"");
        let said = sends(&node, &tx(4663, 5));
        assert!(code(&said) == "-32007" && count(&node, "pending") == "\"0x5\"", "{said}");
    }

    #[test]
    fn what_goes_twice_at_once_is_not_refused_by_the_first_answer() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let (node, ..) = sending(l.local_addr().unwrap().to_string());
        let n = node.clone();
        std::thread::spawn(move || {
            // (a greeting may come before it, over a line of its own)
            for s in l.incoming().flatten() {
                let n = n.clone();
                std::thread::spawn(move || {
                    let (mut s, mut b) = (s, [0; 4096]);
                    while let Ok(1..) = s.read(&mut b) {
                        if !b.starts_with(b"POST ") {
                            let _ = s.write_all(b"HTTP/1.1 405 so\r\ncontent-length: 0\r\n\r\n");
                            continue;
                        }
                        // the same comes once more meanwhile, by another call
                        n.out.book().goes(keccak256(&tx(4663, 5)), vec![(keep::address_of(&key()), 5)], Duration::from_secs(14), shard_base::now_ns());
                        let a = refuses(-32000, "insufficient funds");
                        let _ = s.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{a}", a.len()).as_bytes());
                    }
                });
            }
        });
        let said = sends(&node, &tx(4663, 5));
        assert!(code(&said) == "-32007" && count(&node, "pending") == "\"0x6\"", "{said}");
    }
}
