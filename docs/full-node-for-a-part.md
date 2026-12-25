# A full node for a part of the chain

What a full node does, function by function; what each takes when only a part of the state is kept; where
evm-shard stands (the table: 2026-12-24; the rest: 2026-12-16); and the ideas not yet tried. The measurements are the README's.

## The functions, one by one

| A full node ... | ... needs for it | A node of a part needs | evm-shard today |
|---|---|---|---|
| knows the head, and that it is the chain's | a consensus client beside it; it runs every block | the consensus layer's gossip, and the signatures on it: the proposer's at once, the sync committee's (512 validators) some 8 to 9 s into the slot, finality after | the roots come from the gossip (`--heads`); with `--attest` a gossiped block is followed only if its proposer signed it, and the other signatures are checked beside it and not waited for (`docs/attest.md`) |
| holds the state | ~1 TB of disk, 16-32 GB of memory | the watched contracts, whole or by slot | whole contracts: 235 bytes a slot in memory; on disk the snapshot a restart begins from |
| follows the state | runs every transaction | the block's access list (after Glamsterdam), or a walk down the trie nodes that changed (before) | both, each block set against the state root |
| answers reads (`eth_getStorageAt`, `getCode`, `getBalance`) | a database lookup | a lookup in memory | JSON-RPC at the door (`docs/interface.md`): a held contract from memory; with `--calls` any other account too, fetched from the peers with its proof |
| proves state to others (`eth_getProof`) | the trie | the same: a held contract's trie is whole, the account's proof is kept | the tries are there; not served yet |
| runs code (`eth_call`, gas estimates, simulation) | an EVM and whatever the code touches | an EVM, and the *closure* of the watched code: a pool's swap reads its two tokens' balances of the pool; a v4 pool may call a hooks contract | built (`--calls`): what is not held is fetched with its proof when the code comes to it, remembered, and proved again at each block |
| gives logs (`eth_getLogs`) | receipts of every block | the blocks' receipts, checked against the receipts root, filtered to the watched contracts (cochain's listener already fetches and checks them) | not built here for Ethereum; for a list's pools on Base it is (`evm-shard part`, the last blocks alone) |
| sends transactions | a pool and peers | to sign, and to tell peers: its own account is in the part (nonce, balance), the base fee is in the header | built (`--send`): a signed transaction is looked at by the rules and its sender's proved account, given to the peers and to the builders named, and followed into its block. Signing is its owner's |
| sees pending transactions | its pool | the listener's ring; with an EVM, each one that touches a watched pool run against the pool as it stands | the ring is read (`relay`); nothing is simulated |
| validates blocks | runs them | for the part: the transactions the access list says wrote the watched contracts, run again and set against the list. For the whole block: the validators' word -- or, when clients ship them, a zero-knowledge proof of the block | not built |
| serves the network | everything it has | what it can give first or cheaply: transactions (below), the newest headers and bodies (it hears them from the consensus gossip before execution nodes run them), recent access lists, proofs of its own contracts | transactions only |
| keeps history | terabytes more | the per-block changes of the watched contracts are a few slots: kept, they are an archive OF THE PART -- a pool's state at any block since it was first held | not kept |
| survives a restart | its database | a file of keys and values (95 MB for all of Uniswap v4) and the changes since | built: the snapshot (`--snapshot`), brought forward by the ring, or by a walk of what changed |

Seven of the thirteen are built. Of the others, `eth_getProof` needs only a door; logs need the blocks' receipts; simulating what
is pending and validating the blocks' transactions need the EVM that calls have now; serving and history are begun by the ring
and by what `relay` passes on.

## What it weighs

| | a full node | 4 contracts (3 v3 pools) | 234 contracts: every v3 stablecoin pool and all of v4 |
|---|---|---|---|
| slots held | all (~1.5 billion) | 251,749 | 1,881,568 |
| memory | 16-32 GB | 63 MB | 443 MB |
| disk | 0.3-1 TB | none | none (95 MB if written) |
| CPU | cores | ~0 | ~0 between blocks; hashing at each |
| taken whole in | days to hours | 1.3 s (near node) | 12 s from a near node; 3-4 min from far ones |
| network a block, today (trie nodes) | the block | 28 KB | 195 KB (117 KB of it the walk of the account trie; with a proof of each account instead: 1.07 MB) |
| network a block, after the fork (access list) | the block | the list (~92 KiB on mainnet, however much is watched) + 3.7 KB a watched contract the block changed | the same |

The megabyte is the price of asking "did this contract change?" 234 times a block in the plainest way (a proof
each). The walk of the account trie asks only for the nodes that moved; after the fork the access list says it
for every contract at once, and nothing is asked about a contract a block did not touch.

## How a node gets peers, and keeps them

*"If they refuse strangers, how does a full node listen to them?"* It is a stranger too. Nothing in the handshake
tells a full node from a listener; what counts is slots. From go-ethereum's source as it stands today
(`p2p/server.go`, `eth/handler.go`, `eth/dropper.go`, `eth/txtracker/tracker.go`, `node/defaults.go`):

* A node has 50 slots (`MaxPeers`). A third, 16, it fills itself by dialling others; the other 34 are for whoever
  dials it. A stranger who knocks competes for those 34 -- and is told "too many peers" when they are taken, before
  or just after the handshake. One connection from an address is let in every 30 seconds
  (`inboundThrottleTime`).
* Most nodes that can be reached are full because many nodes cannot be reached (behind NAT): those can only dial
  out, so every reachable node's 34 inbound slots are asked for by more nodes than it has room for. We measured
  it: about 9 in 10 refused, on mainnet and on Hoodi alike.
* So a new full node gets its peers two ways. It dials on until 16 nodes had room (a few minutes of knocking, as
  ours took). And, if it can be reached and is in the discovery tables, OTHER nodes fill their own 16 dialled slots
  with it -- those sessions cost it nothing and are the stable ones.
* Once in, a peer is shed at random: every 3 to 7 minutes, when a node's inbound or dialled slots are all taken,
  one peer of the full kind is dropped ("useless peer") to make room. Never one younger than 10 minutes, never a
  trusted or static one -- and never one of the **protected**.

*"Can we broadcast transactions and be a broadcaster, not only a listener?"* Yes -- and that is exactly what the
node rewards. The protected peers are the top tenth, in each kind, by two scores: transactions the peer was the
**first to deliver** that the node's pool accepted and that then **got into a block** (a fast average over recent
blocks, `emaAlpha = 0.05`), and the same for blocks since finalized (a slow one, half a day and more). A peer
that brings included transactions first is not dropped. No state is needed to pass a transaction on; a transaction
the node's pool refuses (a spent nonce, no funds, too cheap) costs the bringer nothing, and earns nothing. What
does get a peer dropped: an announcement whose type or size (by more than 8 bytes) is not the transaction's, a
blob transaction whose proofs fail, more than 4,096 transactions in a message.

What a node of a part can bring, then:

1. **Its own transactions** -- always first. (For the bot: orders sent straight into the network, no provider.)
2. **What cochain's listener hears**, passed on at once (`evm-shard relay`). Measured below.
3. Being reachable (a port, a record in discovery): sessions that others dialled are in their *dialled* kind, 16
   slots of which the node itself chose us for one.
4. Where an operator can be asked: a static or trusted peering is never shed. Three nodes of one network close to
   the box let the probe in at once every time and kept it.

**The relay, measured** (`evm-shard relay`, mainnet, 2026-12-16). Every pending transaction the listener heard
was announced at once to a node: 6,616 in seven minutes to a go-ethereum node close by, which asked for 125 of them
(1.9%; 3.6% in the first two minutes); 3,129 to an older one far away, which asked for 22 (0.7%) and left after
200 seconds. A node asks for an announced transaction only if nobody gave it first -- and it waits half a second
for somebody to (`txArriveTimeout`), so an announcer loses every race it does not win by that much. One in fifty
is what an average peer of fifty brings: enough to count, not enough to be sure of a place in the protected
tenth. What should raise it: sending the transactions whole instead of announcing them (the first to DELIVER is
credited, and a whole transaction is a delivery); hearing more (the listener holds 16 sessions; each one more is
an earlier first sight); and a node's own transactions, which nobody can bring before it. Not measured yet: whether
a session that brings transactions in fact outlives one that does not -- that takes hours on nodes that are full.

## Ideas, in the order they would be tried

1. **Walk the account trie, do not prove each account.** DONE the same day (`accounts.rs`): from the state root
   down the watched accounts' ways, asking only for nodes whose hash is new. For 234 contracts: 117 KB a block
   instead of 895. The same structure -- a trie held only along watched ways -- serves the next idea.
2. **Slots, not only contracts.** A pool's value is in the two tokens' `balanceOf[pool]`: two slots of contracts
   with millions. Held as their two paths in the token's storage trie and walked like the rest, a token costs
   what its watched slots cost, not its 18.8 million.
3. **The part that grows by need.** A call that reads what is not held asks for it with a proof, answers, and
   keeps watching it. The closure of a contract is then found by use, not written down; after the fork whatever
   was once fetched stays true for free (the access list covers everything). DONE for what calls read (`--calls`): it is
   kept true for ten minutes after the last answer that read it.
4. **The access list with the block.** After Glamsterdam the list travels inside the execution payload on the
   consensus gossip. Read there, a block updates the part with no round trip at all; proofs become an audit, asked
   now and then. DONE, but that the accounts a block changed are proved at every one.
5. **Undo.** Each block's old values are known when it is applied: kept for the last few hundred blocks, a block
   the chain takes back is undone from memory, and the same log is the archive of the part. DONE for the last 64
   blocks that were followed by lists; no archive.
6. **An EVM** (revm) on top: calls (DONE, `--calls`), a pending swap run against the pool, the part's transactions run
   again and set against the access list -- "validation for the part".
7. **Doors**: JSON-RPC for reads, proofs and calls (so anything that speaks to a node speaks to this); a ring for
   the bot (what changed, block by block). DONE but for the proofs.
8. **Serve what others will need**: after the fork a syncing node heals from access lists (`snap/2`); a node
   that keeps the recent ones can hand them out -- cheap to hold, useful to have, a reason to be kept.
9. **v4 pools with hooks**: their keys cannot be guessed; one pass over the exchange's `Initialize` events, from
   any source, gives candidates, and each is checked against the proved storage (a wrong key names no pool). 468
   were found without that; how many more there are is not known.
10. **Other chains**: Base from the sequencer's blocks (World Chain already streams access lists with its
    flashblocks); BSC and Polygon have few nodes that prove state, so there the diff has to be trusted to the
    block producer's signature, or proofs bought from an RPC; Arbitrum-family chains have no peers at all.
11. **Proved blocks**: when clients ship optional execution proofs, one small check a block replaces trust in the
    validators for execution: the part-node then trusts nobody.
