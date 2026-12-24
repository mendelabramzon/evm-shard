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
    /// For how long the discovery is walked at a time (`--walk`).
    pub walk: Duration,
    /// A node that was knocked at is let be for so long.
    pub rest: Duration,
    /// Nodes that are asked at once, if `--sessions` says nothing.
    pub sessions: u64,
    /// So many of them name a block before it is followed, if `--named` says nothing: more than one where its maker's word is all that
    /// a block brings with it.
    pub named: u64,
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

static CHAINS: [Chain; 3] = [
    Chain {
        number: 1,
        name: "Ethereum",
        tree: None,
        seeds: &[],
        forks: &[],
        walk: Duration::from_secs(60),
        rest: Duration::from_secs(30),
        sessions: 3,
        named: 2,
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
        walk: Duration::from_secs(60),
        // a node that sees the same address again within half a minute closes without a word
        rest: Duration::from_secs(45),
        sessions: 5,
        named: 2,
        block: Duration::from_millis(1500),
        states: 128,
        behind: 2,
        always_changes: false, // one without transactions writes nothing
        guess: true,
        pool_manager: "67366782805870060151383f4bbff9dab53e5cd6",
        heads: Heads::Peers(crate::polygon::rule),
    },
    Chain {
        number: 56,
        name: "BNB Smart Chain",
        tree: None,
        // the bootnodes in its client's source (v1.8.3): four of the six answer (2026-12-22)
        seeds: &[
            "enode://433c8bfdf53a3e2268ccb1b829e47f629793291cbddf0c76ae626da802f90532251fc558e2e0d10d6725e759088439bf1cd4714716b03a259a35d4b2e4acfa7f@52.69.102.73:30311",
            "enode://571bee8fb902a625942f10a770ccf727ae2ba1bab2a2b64e121594a99c9437317f6166a395670a00b7d93647eacafe598b6bbcef15b40b6d1a10243865a3e80f@35.73.84.120:30311",
            "enode://fac42fb0ba082b7d1eebded216db42161163d42e4f52c9e47716946d64468a62da4ba0b1cac0df5e8bf1e5284861d757339751c33d51dfef318be5168803d0b5@18.203.152.54:30311",
            "enode://3063d1c9e1b824cfbb7c7b6abafa34faec6bb4e7e06941d218d760acdd7963b274278c5c3e63914bd6d1b58504c59ec5522c56f883baceb8538674b92da48a96@34.250.32.100:30311",
            "enode://ad78c64a4ade83692488aa42e4c94084516e555d3f340d9802c2bf106a3df8868bc46eae083d2de4018f40e8d9a9952c32a0943cd68855a9bc9fd07aac982a6d@34.204.214.24:30311",
            "enode://5db798deb67df75d073f8e2953dad283148133acb520625ea804c9c4ad09a35f13592a762d8f89056248f3889f6dcc33490c145774ea4ff2966982294909b37a@107.20.191.97:30311",
        ],
        forks: &[[0x23, 0xd3, 0x5e, 0x07]],
        // (one in seventy of those who are named is a node of it that serves state, and there is no list to begin with)
        walk: Duration::from_secs(180),
        // (as Polygon's: a node that sees the same address again sooner closes without a word)
        rest: Duration::from_secs(45),
        sessions: 6,
        // (a block has the votes of two thirds of the validators for the one before it)
        named: 1,
        block: Duration::from_millis(450),
        states: 128,
        // (a block is there before the one before it is held: the newest is gone to, and those between are passed over)
        behind: 0,
        always_changes: false,
        guess: true,
        pool_manager: "28e2ea090877bf75740558f6bfb36a5ffee9e9df",
        heads: Heads::Peers(crate::bsc::rule),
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
        // BNB Smart Chain's: eleven by a block's number, then by its time, the last of them Jenner (2026-12-08)
        let bsc = "0d21840abff46b96c84b2ac9e10e4f5cdaeb5693cb665db62a2f3b02d2d57b5b";
        let blocks = [5_184_000, 13_082_000, 18_907_621, 21_962_149, 22_107_423, 23_846_001, 27_281_024, 29_020_050, 30_720_096, 31_302_048, 34_140_700];
        let times =
            [1_705_996_800, 1_713_419_340, 1_718_863_500, 1_727_316_120, 1_727_317_200, 1_742_436_600, 1_745_903_100, 1_751_250_600, 1_768_357_800, 1_777_343_400, 1_787_625_000, 1_796_697_000];
        assert_eq!(of(56).forks, [fork_id(bsc, &[&blocks[..], &times].concat())]);
    }

    #[test]
    fn a_chain_without_an_entry_is_taken_as_ethereum_is() {
        assert_eq!((of(1).number, of(560_048).number, of(137).number), (1, 1, 137));
        assert!(matches!(of(1).heads, Heads::Ring) && of(1).forks.is_empty() && of(1).tree.is_none() && !of(1).guess);
        assert_eq!((of(137).window(), of(56).window()), (Duration::from_secs(192), Duration::from_millis(57_600)));
        assert_eq!((of(137).named, of(56).named), (2, 1));
        assert!(of(56).seeds.iter().all(|s| shard_p2p::nodes::from_enode(s).is_some()));
        for c in &CHAINS {
            assert!(crate::hex::unhex::<20>(c.pool_manager).is_some(), "{}", c.name);
        }
    }
}
