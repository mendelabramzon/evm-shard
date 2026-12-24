//! `evm-shard tail --ring PATH`: what the node's ring says, a line a record -- as cochain, or anything else, reads it.
//!
//! `--from oldest`: from the oldest record the ring still holds (default: what is written from now on). `--slots`:
//! every account, slot, code, HELD and GONE record too; `--pools`: every POOL record.
//! `--blocks N`: until N blocks were read. A reader the ring ran over is told how many records it missed. A ring set
//! aside (another at its path) is left for the new one, read from its start.

use crate::args::Args;
use crate::hex::{hex, short};
use shard_base::rec::shard as rec;
use shard_base::ring::{Poll, Reader};
use std::path::Path;
use std::time::Duration;

pub fn run(a: &Args) {
    let path = a.get("--ring").unwrap_or_else(|| crate::die("--ring PATH"));
    let mut ino = crate::history::inode(path);
    let mut ring = Reader::open(Path::new(path)).unwrap_or_else(|e| crate::die(&format!("{path}: {e}")));
    let mut looked = std::time::Instant::now();
    if a.get("--from") == Some("oldest") {
        ring.seek_oldest();
    }
    let (want, mut blocks, mut slots, mut accounts, mut pools) = (a.num("--blocks", u64::MAX), 0u64, 0u64, 0u64, 0u64);
    while blocks < want {
        match ring.poll() {
            Poll::Empty => {
                if looked.elapsed() >= Duration::from_secs(5) {
                    looked = std::time::Instant::now();
                    let now = crate::history::inode(path);
                    if now != ino {
                        if let Ok(r) = Reader::open(Path::new(path)) {
                            println!("-- the ring was set aside: another is at its path, read from its start");
                            (ring, ino) = (r, now);
                            ring.seek_oldest();
                            continue;
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(20))
            }
            Poll::Lost(n) => println!("-- {n} records were run over before they were read"),
            Poll::Rec(r) => match r.kind {
                rec::BLOCK => {
                    let Some(b) = rec::Block::read(r.data) else { continue };
                    blocks += 1;
                    println!(
                        "BLOCK   {} {} state {} time {}, from the state of block {} ({}): {} held contracts changed{}{}{}{} (written {:.2} s after its time)",
                        b.number,
                        short(&b.hash),
                        short(&b.state_root),
                        b.time,
                        b.base_number,
                        short(&b.base_hash),
                        b.changed,
                        if b.flags & rec::FROM_GOSSIP != 0 { ", from the gossip" } else { "" },
                        if b.flags & rec::NOT_THE_CHILD != 0 { ", NOT the child of the block before" } else { "" },
                        if b.flags & rec::BY_LIST != 0 { ", by its access list" } else { "" },
                        if b.flags & rec::FROM_PAYLOAD != 0 { ", its payload from the gossip" } else { "" },
                        r.ts_ns as f64 / 1e9 - b.time as f64
                    );
                }
                rec::SLOT => {
                    let Some(s) = rec::Slot::read(r.data) else { continue };
                    slots += 1;
                    if a.has("--slots") {
                        println!("SLOT    {} 0x{} {} = 0x{}", s.number, hex(&s.address), short(&s.key), hex(&s.value));
                    }
                }
                rec::ACCOUNT => {
                    let Some(x) = rec::Account::read(r.data) else { continue };
                    accounts += 1;
                    if a.has("--slots") {
                        println!("ACCOUNT {} 0x{} nonce {} storage {}", x.number, hex(&x.address), x.nonce, short(&x.storage_root));
                    }
                }
                rec::START => {
                    let Some(s) = rec::Start::read(r.data) else { continue };
                    println!("START   a writer began, the state block {}'s ({}), chain {}, {} contracts held: what came after the last block and before this is of no block", s.number, short(&s.hash), s.chain, s.held.as_ref().map_or("unsaid".to_string(), |h| h.len().to_string()));
                }
                rec::CODE => {
                    let Some(c) = rec::Code::read(r.data) else { continue };
                    if a.has("--slots") {
                        println!("CODE    {} 0x{} {} bytes", c.number, hex(&c.address), c.code.len());
                    }
                }
                rec::HELD => {
                    let Some(h) = rec::Held::read(r.data) else { continue };
                    if a.has("--slots") {
                        println!("HELD    {} 0x{} {} slots, storage {}", h.number, hex(&h.address), h.slots, short(&h.storage_root));
                    }
                }
                rec::GONE => {
                    let Some(g) = rec::Gone::read(r.data) else { continue };
                    if a.has("--slots") {
                        println!("GONE    {} 0x{} {}", g.number, hex(&g.address), short(&g.key));
                    }
                }
                rec::POOL => {
                    let Some(p) = rec::Pool::read(r.data) else { continue };
                    pools += 1;
                    if a.has("--pools") {
                        let key = if p.id == [0; 32] { format!("0x{}", hex(&p.holder)) } else { format!("v4:{}", short(&p.id)) };
                        let root = crate::uni::root_price(&p.sqrt_price);
                        println!(
                            "POOL    {} {key} tick {} price {:.6e} liquidity {} fee {} protocol {:#x} fee growth {} {} flags {:#x}",
                            p.number,
                            p.tick,
                            root * root,
                            p.liquidity,
                            p.lp_fee,
                            p.protocol_fee,
                            short(&p.fee_growth0[16..]),
                            short(&p.fee_growth1[16..]),
                            p.flags
                        );
                    }
                }
                _ => {}
            },
        }
    }
    println!("{blocks} blocks, {slots} slot changes, {accounts} account changes, {pools} pool records read");
}
