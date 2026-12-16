//! `evm-shard relay`: the pending transactions cochain's listener hears, passed on to a node -- and what the node
//! makes of them.
//!
//! A node that only listens is of no use to the node it listens to, and nodes shed such peers. Go-ethereum sheds one
//! peer at random every 3 to 7 minutes while its slots are full -- but never one among the tenth of its peers that
//! were first to bring it the most transactions that then got into blocks (`eth/dropper.go`, `eth/txtracker`). So
//! the way to be kept is to bring transactions first. This measures how far this machine can: every pending
//! transaction on the listener's ring (`--pending RING`) is announced to the node at once -- its type, size and
//! hash, as the protocol asks -- and the node asks for those it has not got from anybody yet. What it asks for is
//! what this side brought first.
//!
//! Blob transactions are not passed on (they travel with their blobs). `eth` is offered up to 71 (`--eth`): the
//! announcement of 72 carries a field more.

use crate::args::Args;
use crate::pool::Pool;
use shard_base::rec;
use shard_base::ring::{Poll, Reader};
use std::path::Path;
use std::time::{Duration, Instant};

pub fn run(a: &Args) {
    let mut pool = Pool::new(a);
    pool.offer(a, &[68, 69, 70, 71], &[1, 2]);
    let path = a.get("--pending").unwrap_or_else(|| crate::die("--pending RING: the listener's ring of pending transactions"));
    let (chain, seconds, sessions) = (a.num("--network", 1), a.num("--seconds", 600), a.num("--sessions", 1));
    let mut ring = Reader::open(Path::new(path)).unwrap_or_else(|e| crate::die(&format!("{path}: {e}")));
    let (mut heard, mut lost, mut blobs) = (0u64, 0u64, 0u64);
    for n in 0..sessions {
        let Some(mut peer) = pool.session(&|p| p.eth <= 71) else { crate::die(&format!("no node let this side in ({})", pool.said())) };
        println!("session {}: {} ({}) eth/{}", n + 1, peer.addr, peer.client.chars().take(48).collect::<String>(), peer.eth);
        ring.seek_tail();
        let (t0, mut said, mut batch): (Instant, Instant, Vec<Vec<u8>>) = (Instant::now(), Instant::now(), Vec::new());
        let end = loop {
            // what the listener heard since the last look: told to the node in one message
            loop {
                match ring.poll() {
                    Poll::Empty => break,
                    Poll::Lost(k) => lost += k,
                    Poll::Rec(r) => {
                        if r.kind != rec::EVM_TX || r.data.len() <= rec::EVM_TX_HEAD {
                            continue;
                        }
                        let (head, raw) = r.data.split_at(rec::EVM_TX_HEAD);
                        if u64::from_le_bytes(head[..8].try_into().unwrap()) != chain || head[8] != rec::STAGE_PENDING {
                            continue;
                        }
                        heard += 1;
                        if raw[0] == 3 {
                            blobs += 1;
                        } else {
                            batch.push(raw.to_vec());
                        }
                        if batch.len() >= 256 {
                            break;
                        }
                    }
                }
            }
            if !batch.is_empty() {
                let refs: Vec<&[u8]> = batch.iter().map(Vec::as_slice).collect();
                if let Err(f) = peer.announce(&refs) {
                    break format!("{f}");
                }
                batch.clear();
            }
            // the node's turn: its requests are answered, its own announcements counted
            if let Err(f) = peer.idle(Duration::from_millis(15)) {
                break format!("{f}");
            }
            if said.elapsed() >= Duration::from_secs(30) {
                said = Instant::now();
                let r = &peer.relay;
                println!("  {:>4} s: told {} transactions, asked for {} ({:.1}%), handed over {}; it told us of {} ({} of them we had told it)", t0.elapsed().as_secs(), r.announced, r.asked, 100.0 * r.asked as f64 / r.announced.max(1) as f64, r.served, r.theirs, r.theirs_known);
            }
            if t0.elapsed() >= Duration::from_secs(seconds) {
                break "the time given".to_string();
            }
        };
        let r = &peer.relay;
        println!(
            "session {} ended after {} s ({end}): told {} transactions; the node asked for {} of them ({:.1}%: those nobody had brought it yet) and was handed {}; it told us of {} ({} we had told it first)",
            n + 1,
            t0.elapsed().as_secs(),
            r.announced,
            r.asked,
            100.0 * r.asked as f64 / r.announced.max(1) as f64,
            r.served,
            r.theirs,
            r.theirs_known
        );
    }
    println!("the listener's ring gave {heard} pending transactions ({blobs} with blobs, not passed on; {lost} records run over); {}", pool.said());
}
