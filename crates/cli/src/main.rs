//! `evm-shard`: a node that keeps a chosen part of an EVM chain's state, and the probes that measure what it costs.
//!
//! ```text
//! evm-shard run --tree .. --network 1 --snap 1 --contracts FILE --heads RING --snapshot FILE --ring PATH
//!               --status FILE --rpc 127.0.0.1:8547 [--attest [--trust-file FILE]] [--calls] [--send [--send-to URL ..]]
//!     the node: the contracts held and kept true for as long as it runs; every change on a ring, a door that
//!     answers as a node does for what is held, its state in a file and read back at the next start (--attest: a gossiped
//!     block that the validator whose turn it was did not sign is not followed, and the door says which ones the others
//!     signed; --calls: eth_call, eth_estimateGas and any other account at the door too, what is not held fetched from the
//!     peers with its proof; --send: signed transactions passed on to the peers, and to the builders named, and followed
//!     into their block)
//! evm-shard run --network 137 --contracts FILE [--trust HEIGHT:0xHASH] [--trust-file FILE] [--heimdall URL ..] [--named 2] ..
//!     the same for Polygon PoS, by its own nodes and no ring: its blocks as they tell each other of them, each held to the
//!     seal of the producer whose turn it is, and to what Heimdall's validators signed as final
//! evm-shard run --network 56 --contracts FILE [--trust 0xHASH] [--trust-file FILE] [--trust-by URL ..] [--named 1] ..
//!     the same for BNB Smart Chain: each block held to the seal of a validator who may make it, and to what two thirds of
//!     them voted for, which stands in the headers after it
//! evm-shard part --chain arbitrum|robinhood|base|optimism|unichain|ink|world --list FILE --rpc 127.0.0.1:8557 [--far URL ..] [--ring PATH] [--listen 0.0.0.0:PORT] [--whole 0xADDRESS ..]
//!     a node for chosen slots where no peer hands out state: the sequencer's signed blocks (feed or gossip), any JSON-RPC's proofs held
//!     to them, eth_call run here, transactions passed to the sequencer; what is asked for is held from then on (--whole: every slot of
//!     these contracts too)
//! evm-shard attest --heads RING [--network 1] [--trust 0xROOT | --trust-file FILE] [--status FILE]
//!     which of Ethereum's newest blocks its validators signed, from the gossip a listener keeps on a ring: the proposer's
//!     signature at once, two thirds of the sync committee eight seconds into the slot, the final block
//! evm-shard ask --rpc ADDR --method eth_getStorageAt --param 0xADDRESS --param 0x0     one question at the door
//! evm-shard tail --ring PATH [--from oldest] [--blocks N] [--slots]                    what the ring says
//!
//! and the checks of what it holds:
//! evm-shard check-swaps --rpc ADDR --ring PATH --receipts RING --contracts FILE [--minutes 360]
//!     every Swap of a watched pool (cochain's receipts) set against the node's slots after its block
//! evm-shard check-fees --rpc ADDR --ring PATH --receipts RING [--minutes 360]
//!     the fees the pools' counters say (the node's POOL records) set against those their Swap events imply
//! evm-shard lp --ring PATH --rpc ADDR --out DIR [--status FILE] [--size-usd 1000]
//!     where providing liquidity paid: each pool's fees per unit of liquidity from its fee counters, less what
//!     arbitrage took, for positions of several widths -- an hour a row, and a board of the last 24 hours
//! evm-shard replay --snapshot FILE --ring PATH
//!     a snapshot brought forward by the ring alone: every changed contract's root must be the one proved
//! evm-shard gloas --dir DIR
//!     beacon blocks and payload envelopes of Glamsterdam (SSZ, as a beacon node's API serves them): each read, its
//!     header rebuilt and hashed, set against its block's bid
//! evm-shard keep --pool 0xPOOL --token0 0x.. --token1 0x.. --fee 3000 --key FILE --rpc ADDR [--state ADDR] [--send]
//!     one Uniswap v3 position kept: opened around the price, re-centred, its fees collected, closed at a day stop
//! evm-shard feed --dir DIR --ring PATH --network N
//!     a stand-in for a consensus listener: the blocks and envelopes tools/beacon-poll.py leaves in DIR, on a ring
//! evm-shard v4-ids --rpc ADDR --ids FILE --tokens FILE [--majors FILE --only-majors] [--known FILE] [--out FILE]
//!     v4 pools by id (hooks, fees off the grid): those the PoolManager holds
//!
//! and the probes it grew from:
//! evm-shard peers --tree all.mainnet.ethdisco.net --network 1 [--want 12] [--probe 0xADDRESS]
//!     who lets a stranger in, what each speaks (eth, snap), and whether it hands over a proved account and a
//!     block's access list
//! evm-shard watch --tree .. --network 1 --contract 0xADDRESS [--contract ..] [--blocks 20] [--v3]
//!     the contracts taken whole from the network (every slot, proved), then kept true block after block -- by
//!     the block's access list where the chain has them (EIP-7928), by trie nodes where it has not -- each block's
//!     result set against the state root
//! evm-shard bals --tree .. --network N [--blocks 32]
//!     the access lists of the last blocks: their sizes, and which contracts they write most
//! evm-shard size --tree .. --network N --contract 0xADDRESS[=name] ..
//!     how large a contract's storage is: every slot asked for and proved, counted, not kept
//! evm-shard pools --tree .. --network 1 --tokens FILE [--out FILE]
//!     the Uniswap v3 and v4 pools that trade two tokens of a list, found in the exchanges' own storage
//!     (`watch --contracts FILE` then keeps them)
//! evm-shard whole --chain arbitrum|robinhood|base|.. --contract 0xADDRESS[=v3-A-B-FEE] [--contract ..] [--far URL ..] [--no-pages] [--again S]
//!     a contract's storage taken whole where no peer hands out state: by pages of slots where a JSON-RPC gives them, by proofs where none
//!     does, held to the storage root in a signed block: what that takes (--again: and what a newer block does, every S seconds)
//! evm-shard relay --tree .. --network 1 --eth 68,69,70,71 --pending RING [--seconds 600]
//!     the pending transactions cochain's listener hears, passed on to a node: how many it had not got yet
//! ```
//! `watch --heads RING`: the blocks followed are those the consensus layer gossips (cochain's beacon ring), not
//! those the serving node names. Candidates: `--tree NAME` (a DNS node list), `--peers FILE` (enode URLs),
//! `--bootnodes FILE` (a discv4 walk from them). `--dials N` (400): no more
//! nodes are knocked at. `--snap 1,2`: the versions of snap offered. `--remember FILE`: the nodes that let this side
//! in are written there (give it as `--peers` another time). `--verbose`: every session, to stderr, and
//! (`run`) a line for each block even where they come faster than one in five seconds: else one a minute tells of all. Where a chain's nodes
//! are known by their fork id, the list is its own if none is named, and the discovery is walked too, `--walk` seconds (60) at a
//! time; `--fork-id 0x..`: the id to go by, after a fork that this program does not know.

mod accounts;
mod agreed;
mod ahead;
mod args;
mod attest;
mod bals;
mod beacon;
mod beat;
mod board;
mod bsc;
mod callers;
mod calls;
mod chain;
mod chains;
mod check;
mod cost;
mod crew;
mod far;
mod few;
mod fees;
mod gloas;
mod gossip;
mod ground;
mod guess;
mod heads;
mod heal;
mod history;
mod hex;
mod keep;
mod ladder;
mod lp;
#[cfg(test)]
mod madeup;
mod nitro;
mod node;
mod offer;
mod part;
mod payload;
mod peers;
mod polygon;
mod pool;
mod pools;
mod receipts;
mod relay;
mod replay;
mod rpc;
mod run;
mod rungs;
mod send;
mod sent;
mod sizes;
mod store;
mod swaps;
mod sync;
mod tail;
mod take;
mod tips;
mod touched;
mod turns;
mod txs;
mod trust;
mod uni;
mod v3math;
mod validity;
mod warm;
mod watch;
mod web;
mod whole;
mod wholes;
mod ws;

/// What build this is: the commit it was built from (`EVM_SHARD_REV` at build time), or "dev".
pub const BUILD: &str = match option_env!("EVM_SHARD_REV") {
    Some(r) => r,
    None => "dev",
};

pub fn die(why: &str) -> ! {
    eprintln!("evm-shard: {why}");
    std::process::exit(2)
}

fn main() {
    let a = args::Args::read();
    match a.cmd.as_str() {
        "peers" => peers::run(&a),
        "watch" => watch::run(&a),
        "bals" => bals::run(&a),
        "size" => sizes::run(&a),
        "pools" => pools::run(&a),
        "relay" => relay::run(&a),
        "whole" => take::run(&a),
        "run" => run::run(&a),
        "part" => node::run(&a),
        "attest" => attest::run(&a),
        "ask" => rpc::ask(&a),
        "check-swaps" => check::run(&a),
        "check-fees" => fees::run(&a),
        "pool-state" => uni::snapshot(&a),
        "lp" => lp::run(&a),
        "replay" => replay::run(&a),
        "v4-ids" => pools::v4_ids(&a),
        "tail" => tail::run(&a),
        "gloas" if a.get("--ring").is_some() => gloas::cmd_ring(&a),
        "gloas" => gloas::cmd(&a),
        "feed" => gloas::feed(&a),
        "keep" => keep::run(&a),
        "--version" | "version" => println!("evm-shard {} ({BUILD})", env!("CARGO_PKG_VERSION")),
        _ => {
            let text = include_str!("main.rs");
            for l in text.lines().skip(2).take_while(|l| l.starts_with("//!")) {
                println!("{}", l.trim_start_matches("//!").strip_prefix(' ').unwrap_or(""));
            }
            std::process::exit(2)
        }
    }
}
