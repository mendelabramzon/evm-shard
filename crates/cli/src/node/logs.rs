//! `eth_getLogs` of the last blocks, from what their maker signed: a block's bloom says that nothing of what is asked for was logged in
//! it, or its receipts say what was ([`crate::receipts`]). So none is missing and none is made up.
//!
//! Receipts are here of the blocks whose bloom has a pool of the list. So what a pool logged is known of each of the last blocks; of
//! other contracts only where the blooms rule them out. Where one block of those that are asked for lacks its receipts nothing is
//! told at all: the question goes on to where it went without this.

use super::*;
use shard_net::receipts::{self, Log, Mark};

/// What is asked for: whose logs, and for each of their topics which ones it may be. (None named: any.)
struct Filter {
    who: Vec<Address>,
    topics: Vec<Vec<Word>>,
    from: u64,
    to: u64,
    /// The hash of the one block that is asked for, where it was named by that: the chain may have another at its height by now.
    hash: Option<Word>,
}

/// One value, several, or none at all.
fn several<const N: usize>(v: Option<Val>) -> Option<Vec<[u8; N]>> {
    let one = |v: &Val| -> Option<[u8; N]> { unhex(std::str::from_utf8(v.str()?).ok()?) };
    match v.filter(|v| !v.is_null()) {
        None => Some(Vec::new()),
        Some(v) if v.is_array() => v.items().map(|x| one(&x)).collect(),
        Some(v) => Some(vec![one(&v)?]),
    }
}

impl Filter {
    /// `number`: that of the block with this tag. None: not one that is understood here.
    fn read(text: &str, number: &dyn Fn(&str) -> Option<u64>) -> Option<Filter> {
        let (v, _) = Val::parse(text.as_bytes())?;
        let block = |name: &str| match v.get(name).filter(|v| !v.is_null()) {
            None => number("latest"),
            // (a number may be that of a block that no view is of)
            Some(v) => v.hex_u64().or_else(|| number(std::str::from_utf8(v.str()?).ok().filter(|t| *t == "latest")?)),
        };
        let (from, to, hash) = match v.get("blockHash").filter(|v| !v.is_null()) {
            Some(h) => {
                let h = std::str::from_utf8(h.str()?).ok().filter(|t| t.len() == 66)?;
                let n = number(h)?;
                (n, n, Some(word_of(h)?))
            }
            None => (block("fromBlock")?, block("toBlock")?, None),
        };
        let topics = v.get("topics").filter(|v| !v.is_null()).map_or(Some(Vec::new()), |t| t.items().map(|x| several(Some(x))).collect())?;
        Some(Filter { who: several(v.get("address"))?, topics, from, to, hash }).filter(|f| f.from <= f.to)
    }

    fn is(&self, l: &Log) -> bool {
        let one = |(i, may): (usize, &Vec<Word>)| l.topics.get(i).is_some_and(|t| may.is_empty() || may.contains(t));
        (self.who.is_empty() || self.who.contains(l.address)) && self.topics.iter().enumerate().all(one)
    }
}

impl Node {
    /// What was logged, as far as all of it is known here.
    pub(super) fn logs(&self, r: &Request) -> Option<String> {
        let touched = self.touched.as_ref()?;
        let f = Filter::read(r.params.first()?, &|tag| Some(self.view(Some(tag)).ok()?.number()))?;
        let marks: Vec<Vec<Mark>> = [f.who.iter().map(|a| Mark::of(a)).collect()].into_iter().chain(f.topics.iter().map(|t| t.iter().map(|w| Mark::of(w)).collect())).collect();
        let may = |bloom: &[u8; 256]| marks.iter().all(|m| m.is_empty() || m.iter().any(|m| m.is_in(bloom)));
        let mut out = Vec::new();
        for n in f.from..=f.to {
            let hash = self.heads.hash_of(n)?;
            if f.hash.is_some_and(|h| h != hash) {
                return None;
            }
            let Some(list) = touched.list(&hash, &may)? else { continue };
            let all = receipts::read(&list)?;
            let logs = all.iter().enumerate().flat_map(|(i, r)| r.logs.iter().map(move |l| (i, l))).enumerate();
            let logs: Vec<(usize, (usize, &Log))> = logs.filter(|(_, (_, l))| f.is(l)).collect();
            if logs.is_empty() {
                continue;
            }
            let txs = self.heads.of(n).filter(|b| b.hash == hash && b.txs.len() == all.len())?.txs;
            for (place, (i, l)) in logs {
                let topics: Vec<String> = l.topics.iter().map(|t| data(&t[..])).collect();
                out.push(format!(
                    "{{\"address\":{},\"topics\":[{}],\"data\":{},\"blockHash\":{},\"blockNumber\":{},\"transactionHash\":{},\"transactionIndex\":{},\"logIndex\":{},\"removed\":false}}",
                    data(&l.address[..]),
                    topics.join(","),
                    data(l.data),
                    data(&hash),
                    quantity(n),
                    data(&keccak256(&txs[i])),
                    quantity(i as u64),
                    quantity(place as u64)
                ));
            }
        }
        Some(format!("[{}]", out.join(",")))
    }
}
