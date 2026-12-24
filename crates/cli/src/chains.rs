//! What differs from one chain to another, for a node that keeps a part of one from its peers (`run --network N`): how its
//! nodes are found, how its newest block is known and what it is held to, its pace, and for how long its nodes have a state.
//!
//! Ethereum's entry is what `run` did before there was another, and any chain that has none here is taken as Ethereum is (its
//! test networks). Another chain is its entry, and a rule of who may make a block ([`crate::board::Rule`]) if its nodes tell
//! each other of blocks: nothing else of `run` asks which chain it is.

use crate::args::Args;
use crate::board::Rule;
use std::time::Duration;

pub struct Chain {
    /// The number that its nodes say in their Status, and its transactions.
    pub number: u64,
    pub name: &'static str,
    /// Where its nodes are found if the command line says nothing (`--tree`, `--bootnodes`): a DNS list of them (EIP-1459), and
    /// nodes from which a walk of the discovery begins (`enode://` URLs).
    pub tree: Option<&'static str>,
    pub seeds: &'static [&'static str],
    /// The fork ids (EIP-2124) that its nodes have now. The discovery is shared by many chains: whoever is named there is asked
    /// for its record, and only nodes with one of these are dialled ([`shard_net::roam`]). None: the list names no others, and
    /// nobody is asked. (After a fork that is not known here: `--fork-id`.)
    pub forks: &'static [[u8; 4]],
    /// A node that was knocked at is let be for so long.
    pub rest: Duration,
    /// Nodes that are asked at once, if `--sessions` says nothing.
    pub sessions: u64,
    /// From one block to the next; and how many of the newest blocks' states its nodes have.
    pub block: Duration,
    pub states: u32,
    /// Where its nodes tell each other of blocks: so many behind the newest, one after the other is followed all the same; further
    /// behind the newest is gone to. (Nought: always the newest.)
    pub behind: u64,
    /// Whether every block changes the state: one that names the state root of the block before it is then no block.
    pub always_changes: bool,
    /// Whether a block's walk asks for more than it knows to be needed, to be done in fewer round trips ([`crate::guess`]).
    pub guess: bool,
    /// Uniswap's v4 PoolManager.
    pub pool_manager: &'static str,
    pub heads: Heads,
}

/// How the newest block is known, and what it is held to.
pub enum Heads {
    /// By the consensus layer's gossip on a ring (`--heads`), or by the serving nodes' word.
    Ring,
    /// By the peers themselves, who tell each other of blocks: of several of them ([`crate::board`]), each block held to the rule.
    Peers(fn(&Args) -> Result<Box<dyn Rule>, String>),
}

static CHAINS: [Chain; 2] = [
    Chain {
        number: 1,
        name: "Ethereum",
        tree: None,
        seeds: &[],
        forks: &[],
        rest: Duration::from_secs(30),
        sessions: 3,
        block: Duration::from_secs(12),
        states: 128,
        behind: 0,
        always_changes: true, // each writes the beacon roots' contract
        guess: false,
        pool_manager: crate::pools::V4_POOL_MANAGER,
        heads: Heads::Ring,
    },
    Chain {
        number: 137,
        name: "Polygon PoS",
        // its records are old (their fork id is the one before the last), the nodes behind them are not. The bootnodes in the
        // client's source answer nothing (2026-12-22)
        tree: Some("enrtree://AKUEZKN7PSKVNR65FZDHECMKOJQSGPARGTPPBI7WS2VUL4EGR6XPC@pos.polygon-peers.io"),
        seeds: &[],
        forks: &[[0xf9, 0x7d, 0xd2, 0x3d]],
        // a node that sees the same address again within half a minute closes without a word
        rest: Duration::from_secs(45),
        sessions: 5,
        block: Duration::from_millis(1500),
        states: 128,
        behind: 2,
        always_changes: false, // one without transactions writes nothing
        guess: true,
        pool_manager: "67366782805870060151383f4bbff9dab53e5cd6",
        heads: Heads::Peers(crate::polygon::rule),
    },
];

/// The entry of a network; Ethereum's, if it has none.
pub fn of(network: u64) -> &'static Chain {
    CHAINS.iter().find(|c| c.number == network).unwrap_or(&CHAINS[0])
}

impl Chain {
    /// How long a state can be asked for after its block.
    pub fn window(&self) -> Duration {
        self.block * self.states
    }

    /// The fork ids taken: the chain's, or what `--fork-id` says (four bytes, `0x..`; once or more).
    pub fn fork_ids(&self, a: &Args) -> Vec<[u8; 4]> {
        let given: Vec<[u8; 4]> = a.all("--fork-id").iter().map(|s| crate::hex::unhex(s).unwrap_or_else(|| crate::die(&format!("--fork-id {s}: four bytes, 0x..")))).collect();
        if given.is_empty() { self.forks.to_vec() } else { given }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// EIP-2124: the CRC-32 of the genesis hash, then of each fork's block (or time) that has passed.
    fn fork_id(genesis: &str, forks: &[u64]) -> [u8; 4] {
        let mut crc = u32::MAX;
        let mut eat = |b: &[u8]| {
            for x in b {
                crc ^= *x as u32;
                for _ in 0..8 {
                    crc = crc >> 1 ^ if crc & 1 == 1 { 0xedb8_8320 } else { 0 };
                }
            }
        };
        eat(&crate::hex::unhex::<32>(genesis).unwrap());
        forks.iter().for_each(|f| eat(&f.to_be_bytes()));
        (!crc).to_be_bytes()
    }

    #[test]
    fn the_fork_ids_are_what_the_chains_forks_give() {
        // Ethereum's, as EIP-2124 has them for a test: Homestead, the DAO fork, .. Petersburg
        let eth = "d4e56740f876aef8c010b86a40d5f56745a118d0906a34e69aec8c0db1cb8fa3";
        assert_eq!(fork_id(eth, &[]), [0xfc, 0x64, 0xec, 0x04]);
        assert_eq!(fork_id(eth, &[1_150_000, 1_920_000, 2_463_000, 2_675_000, 4_370_000, 7_280_000]), [0x66, 0x8d, 0xb0, 0xaf]);
        // Polygon's: Istanbul, Berlin, London, Shanghai, Cancun, Prague, and of Bor's own the last, Salvador (block 99,034,200)
        let bor = "a9c28ce2141b56c474f1dc504bee9b01eb1bd7d1a507580d5519d4437a97de1b";
        let forks = [3_395_000, 14_750_000, 23_850_000, 50_523_000, 54_876_000, 73_440_256, 99_034_200];
        assert_eq!(fork_id(bor, &forks[..6]), [0x22, 0xd5, 0x23, 0xb2], "what the records of the DNS list still have");
        assert_eq!(of(137).forks, [fork_id(bor, &forks)]);
    }

    #[test]
    fn a_chain_without_an_entry_is_taken_as_ethereum_is() {
        assert_eq!((of(1).number, of(560_048).number, of(137).number), (1, 1, 137));
        assert!(matches!(of(1).heads, Heads::Ring) && of(1).forks.is_empty() && of(1).tree.is_none() && !of(1).guess);
        assert_eq!(of(137).window(), Duration::from_secs(192));
        for c in &CHAINS {
            assert!(crate::hex::unhex::<20>(c.pool_manager).is_some(), "{}", c.name);
        }
    }
}
