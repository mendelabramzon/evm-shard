# Using evm-shard

(This is `evm-shard run`, for Ethereum. On Polygon, `--network 137`, and BNB Smart Chain, `--network 56`, all of it holds
but for how the newest block is known; `shard_attested` says other things, and `--calls` and `--send` are refused at the start,
for those chains have rules of their own: `docs/peers-only.md`. For chosen slots of a
rollup there is `evm-shard part`: `docs/part.md`; its ring has these records but CODE, and one more, for slots it holds no
longer; its door answers more, but `shard_pool` only for what it is told to hold whole, and no `shard_attested`.)

evm-shard is a process that holds a part of an EVM chain's state -- the contracts it is told to watch, whole -- keeps
that part true block after block, and gives it to whoever asks. This is what it gives, and how to take it. cochain
is its first user; nothing here is cochain's alone.

```sh
evm-shard run --network 1 --tree all.mainnet.ethdisco.net --snap 1 --peers peers.txt --remember peers.txt \
    --contracts pools.txt --heads /dev/shm/cochain/beacon.ring \
    --ring eth.ring --ring-mb 64 --status eth.status --snapshot eth.snap --rpc 127.0.0.1:8547
```

Three switches more, each off unless it is given. `--attest` (with `--trust-file FILE`): a gossiped block that the validator whose
turn it was did not sign is not followed, and `shard_attested` says which blocks the validators signed (`docs/attest.md`).
`--calls`: the door runs calls, and answers for any account. `--send` (with `--send-to URL`): it takes signed transactions and
follows them into their block. Without them the door, the ring and the snapshot are what they were. A flag that `run` does not
know does nothing: the log names it at the start.

On the box it is the system service `evm-shard-eth` (`deploy/`), with all three: its flags are `/etc/evm-shard/eth.args`, its ring
and status in `/dev/shm/evm-shard/`, its snapshot and remembered nodes in `/var/lib/evm-shard/`, the door on
`127.0.0.1:8547`; it runs in `cochain.slice` with 1,500 MB at the most and is started again if it ends.
`tools/box.sh release`, `install REV`, `svc start|stop|restart`, `status`. Beside it `evm-shard-lp-eth` reads its
ring into what providing liquidity in each pool paid: the board `/dev/shm/evm-shard/eth-lp.json` (`docs/lp.md`).

It stops when told to (SIGTERM, SIGINT), after the block under way, and writes the state -- unless a ring holds every
block since this run last wrote it (a periodic snapshot, and less than half the ring written since): then the next
start brings the snapshot onto the ring's blocks, and the sessions are let go at once (`--save-at-stop`: written
all the same).

**A start** reads the snapshot (4 s for 2.5 million slots), brings it forward by the ring's blocks after it -- to
exactly the state it last told -- and meanwhile knocks at the nodes that let it in before (`--peers`), then the nodes the DNS list named last time (`--known`),
twelve at once, the list walked again alongside. With a session, the door opens: it answers for the ring's last block until the next is
applied. Restarted on the box (2026-12-16, ten tries): a session 3.4-7.2 s after the start in seven, 31-46 s in
three (the nodes near were full: hundreds of nodes knocked at, nine in ten full); the door opens a moment after the
session; the first new block is applied when the chain makes it (4.7-12.9 s after the start in the quick ones).
Being dialled (a port of its own, sprint E7) is what takes the wait away.

## What is watched

`--contracts FILE`: a line a contract, `0xADDRESS=name` (the name is for people; one like `v3-A-B-FEE` also says that it is
a Uniswap v3 pool, and one like `pancake3-A-B-FEE` a v3 pool of PancakeSwap's: `shard_pools` then lists it). `--contract` adds
one. A line `v4:ID=name`, named like
`v4-A-B-FEE-SPACING`, names a pool INSIDE a contract (Uniswap v4's PoolManager): it tells a reader which pools to decode
and changes nothing of what the node holds. A contract is held whole or not at all.

## The door (`--rpc ADDR`)

JSON-RPC over HTTP, one request a body or a batch of up to 100 (a longer one is refused whole, with one error, `-32700`), answered as a
node answers (32 connections, a request of 1 MB; a batch whose answers pass 16 MB has the rest of it refused, `-32010`: ask for it in
another). It is for programs: what a web page in a browser asks is answered 415.

| method | answer |
|---|---|
| `eth_chainId`, `eth_blockNumber` | the chain; the head held |
| `eth_getBlockByNumber` (`latest`) | the head: `number`, `hash`, `parentHash`, `stateRoot`, `timestamp` |
| `eth_getStorageAt` (address, slot) | the slot's 32 bytes |
| `eth_getCode`, `eth_getBalance`, `eth_getTransactionCount` (address) | of a held contract's account |
| `eth_call`, `eth_estimateGas` | with `--calls` only, and with it the two lines above for any address: see below |
| `eth_sendRawTransaction`, `shard_tx`, and `eth_getTransactionCount` at `pending` | with `--send` only: see below |
| `shard_status` | the status line below; `null` until this run has applied its first block (until then the file, if there is one, is the last run's) |
| `shard_attested` | with `--attest`: the newest block signed by its proposer, the newest signed by two thirds of the sync committee, each with its slot, root, execution block and how long into the slot that was known; and the final one, its slot and root (`docs/attest.md`); without the switch `null`. What is held is served before it is attested: who needs that waits until the block named here is the one he read, or a later one |
| `shard_held` | every held contract: address, name, slots, storage root |
| `shard_pools` | every Uniswap pool of the watch list at the head: what it is and its words (below) |
| `shard_pool` (pool, ticks) | one pool, the ticks in use that many ticks either side of its price (2,000), and what moving its price 1, 5, 25, 100 bp takes |

`shard_attested` on Ethereum (on the other two chains: `docs/peers-only.md`), each of the first three `null` until it is known:

```json
{"proposed":{"slot":15886362,"root":"0x..","block":26645900,"hash":"0x..","votes":0,"after_ms":1650},
 "attested":{"slot":15886361,"root":"0x..","block":26645899,"hash":"0x..","votes":431,"after_ms":8400},
 "final":{"slot":15886272,"root":"0x.."},"attested_after_ms":{"p50":8300,"p90":9000}}
```

`slot` and `root` are the beacon block's, `block` and `hash` the execution block's. `votes`: how many of the committee's 512 are
known to have signed it (of `proposed` always 0). `after_ms`: how long after its slot began the block was heard, or (`attested`)
two thirds were known to have signed it. `attested_after_ms`: the latter for the last 300 attested ones, half of them no later
(`p50`) and nine in ten (`p90`); 0 until there is one. From Glamsterdam on there is no `block`: `hash` is the execution block
before it, which is what a vote for this beacon block vouches for, and `bids` the one that it bids for.

What makes it a node of a PART:

* **An address that is not held is refused** (`-32001`), never answered with zeros: the node does not know what the
  rest of the state holds, and says so. (With `--calls` it asks the network, with a proof.) A slot of a HELD contract
  that holds nothing is zero, and that is known: the contract is held whole.
* **The state is the head's.** A block tag may be left out, be `latest`, or be the head's own number; any other is
  refused (`-32003`). Nothing older is kept (the ring, kept by an archive, is the history).
* **Each answer is all of one block** (the answers of one batch may be of two). While a block is being applied (some 10 ms;
  longer where a contract is taken whole again) a question waits for it, a fifth of a second at the most, and is refused after
  that (`-32002`) rather than answered half-way. Before the first block is applied: the block the ring brought the snapshot to
  (or the snapshot's own block, as the ring told it), if every contract is the snapshot's; otherwise refused until the first
  block.

Not yet behind the door: `eth_getProof` (the storage half is ready, the account half needs the trie nodes on the
watched accounts' ways kept), logs, receipts, transactions. Nor is what a library asks before it signs (`-32601`, no such
method): `eth_gasPrice`, `eth_maxPriorityFeePerGas`, `eth_feeHistory`, `net_version`, `eth_getBlockByHash`; and the head as told
here has no `baseFeePerGas`. So whoever signs sets the fees himself: the head's base fee stands on the ring (BLOCK), the next
block's in the `data` of what `--send` refuses with `-32000` (`base_fee`).

### Calls, and any account (`--calls`)

With `--calls` (it needs `--rpc`) the door runs `eth_call` and `eth_estimateGas`, and answers `eth_getStorageAt`,
`eth_getBalance`, `eth_getTransactionCount` and `eth_getCode` of addresses that are not held too. Without it, the door is what
is said above.

* **A call is run here** (revm: Osaka's rules, Amsterdam's from the first header that names an access list), in the head block
  as its header says it (but the base fee is 0 to a call that names no price, as with other nodes). What is held answers at
  once. What the call touches beside it -- the token a pool pays out, its code, its balance of the pool -- is asked of the
  sessions by `snap`: each account and slot with its proof against the head's state root, each code by its hash. A run that
  lacked something is no answer: all it lacked is fetched, up to 128 things together, and it is run again, up to 256 times. So
  the first call of a kind costs a round trip for each step of its way (an account, its code, the slots that code reads, the
  account that a slot names), not one for each slot.
* **The next call of the kind asks nobody.** What the answers read is remembered for ten minutes after the last of them (200
  accounts, 20,000 slots, 16 MB of code at the most) and proved again at every new block, before anybody asks: the
  accounts, and of those whose storage moved the slots (the 512 used last; the others when a call reads them). A block that
  comes with its access list says itself what it changed: then nothing is asked again.
* **Each answer is of one block, the head**: `latest`, its number, or its hash (`{"blockHash": "0x.."}` too). While a block is
  being applied a question waits for it, four seconds at the most (one that is answered by what is held alone a fifth of a second,
  as above; but `eth_blockNumber` four too). If the head moves while something is fetched, the question begins again on the new
  head with all it read by then -- eight times at the most.
* **The blocks come first.** What the door needs goes to one session at a time, behind what a block needs of it; of the two
  nearest sessions, which a block's questions go to, one is always left free. With a single session (`--sessions 1`) a
  block's question can wait behind one portion of a call's. Half the processors run calls at a time (one to four), and 16
  such questions are at work at once (whoever sends has four places more): of the door's 32 connections some are left for what
  is held.
* **A call has 100 million gas** if it names no limit, and at the most: before Amsterdam more than a block has. From Amsterdam on new
  state costs many times what it did, and a block has more gas for it: there a call has as much as the block, 100 million of it
  for anything but new state. One that runs out of gas by this bound, and not by a limit of its own, is refused with `-32005`: that
  says nothing of the call. Code is as long as Ethereum's rules allow and no longer (24,576 bytes, from Amsterdam on 65,536). A
  call that names another chain (`chainId`) is refused.
* `eth_estimateGas` is the least limit the call does not fail at (to 1.5%), found by running it: among those that a transaction may
  have, which is no more than a block has and no more than 16,777,216 (EIP-7825; from Amsterdam on that bounds all but what new state
  costs); with a price and a sender, within what the sender can pay. What needs more is refused in geth's words: `gas required
  exceeds allowance (16777216)`.
* BLOCKHASH: of the blocks followed since the start, and of older ones as the chain's own contract keeps them (EIP-2935),
  that slot with its proof. BLOBBASEFEE: 1 wei where the header says no excess of blobs, refused elsewhere: by what rule an
  excess is priced changes with the forks, and no header says it.

| refused with | because |
|---|---|
| `3` | the call reverted: its data is there |
| `-32000` | the call ended without an answer (out of the gas it named, a bad instruction) or could not begin; no transaction can have the gas it needs; it names another chain; or its sender could not pay for it |
| `-32002`, `-32003` | no block is held whole (a call, `eth_blockNumber`, or a question about what is not held waits up to four seconds for one); not the head |
| `-32005` | **not answered here, whatever is asked again**: it reads more than 3,000 accounts and slots that are not held, needs more gas than a call has here, hands back more than 1 MB, or asks what a blob costs or for the hash of a block that is known nowhere |
| `-32010` | not to be had with a proof at this moment, or too many questions at once, or the time was over, or something was lacking still after 256 runs, or the head moved each time: **ask again** |
| `-32602` | not such parameters (state and block overrides, access lists and authorizations are refused, not passed over) |

A call that needs what is not to be had is refused even where the contract that asked would have gone on without it: its
answer would be another than the chain's.

**Measured** (2026-12-24; a machine of two small processors, holding two pools, its nearest session some 25 ms away):

* A quote by Uniswap's QuoterV2 on a held pool: 232 ms the first time, when nothing was known yet; about 1 ms at each of the
  next blocks (5.5 ms for one that crosses many ticks).
* Calls taken from the transactions of the newest blocks, contracts of all kinds: eighty on mainnet, 52 ms in the median the
  first time (90%: 241) and 0.8 ms the second; sixty on Hoodi, 38 ms and 5 (its busiest contract computes for that long). Beside
  them 23 questions of state, gas and quotes, at three blocks each. Every answer was held against a public JSON-RPC's at the
  same block, and all were equal, the twelve estimates of gas to the unit. Three calls were refused, by a bound of 24 runs that
  has been raised since; one of them, put again, took 2.8 s the first time and 1 ms the second.
* On Hoodi, where blocks come with their lists: thirteen questions put again at each of eight blocks, among them the counts and
  balances of accounts that had just sent something: 104 answers equal, and nothing asked of the network after the first block.
* What the rules bound, put to a public node of mainnet too: making a contract of 24,576 bytes and of one more, a contract that makes
  such a one, 49,153 bytes to make one of, 15.6 million gas and 26 million, the latter with 100 million named and as a call, and
  the id of another chain. Each time both gave the same answer, or both refused it. What never ends is refused here after 0.2
  seconds (`-32005`), there after five, or after the 50 million gas that some of its machines allow.
* What it costs the blocks: 862 calls in two and a half minutes, each needing a slot nobody had asked for. The twelve blocks
  meanwhile were applied in 305 ms in the median, the twelve before, without a question, in 303.
* An account or a slot comes with some 3 KB of proof. Where calls read many slots of contracts that change with every block, the
  512 that are proved again at each block come to some 1.7 MB a block -- until the blocks bring their lists.

### Sending (`--send`)

With `--send` (it needs `--rpc`) the door takes signed transactions, gives them to the nodes it has sessions with, and tells
what becomes of them. Without it these methods are refused as any that the door has not.

| method | answer |
|---|---|
| `eth_sendRawTransaction` (bytes) | its hash, once somebody has it |
| `shard_tx` (hash, wait in ms) | what became of a transaction sent from here: below. With a wait it answers as soon as it is on its way no longer: a block has it, something else used its number, another with that number is out in its place, or it is over. (The last two are no end: the nodes may have it still, and a block may take it yet.) If that is so already, or it is not known here, it answers at once: so pause before you ask again. It waits 30 seconds at the most. Ask for less than your library waits for an answer: web3.py 30 seconds and viem 10, if nobody tells them otherwise. Eight callers wait at once, one more is told to ask again |
| `eth_getTransactionCount` (address, `pending`) | the number of the sender's next one, those counted that went from here and are in no block yet (one that brings authorizations of his own, by EIP-7702, with a number more for each of them whose number is the next as it runs; those that somebody else's transaction brings are not counted). For any address, with `--calls` or without. What he sent another way is not known here, nor what went before this node began (`started` in `shard_status`): whoever has some out from before sends the same bytes again first, the lowest number first |
| `eth_blockNumber` | as without `--send`, but while a block is being applied it waits up to four seconds for that, as `eth_sendRawTransaction` and the count at `pending` do (without `--send` and `--calls`: a fifth of a second). (ethers asks for it in one body with the transaction that it sends, and throws the error of either) |

* **It is looked at here first.** A node ends its session with whoever gives it a transaction that cannot be valid, and one that
  is given many which it has no use for stops listening. So before anybody is given it, the door looks at its kind (0, 1, 2 and 4;
  one with blobs goes another way, and is refused), its chain, its signature and its size (128 KB); at the gas it has to offer at the
  least and may offer at the most, by the rules of the head (Amsterdam's from the first block on that names its access list); at
  its sender's account, proved against the head's state root like any other: his next number, whether he can pay for it and for all the
  others of his that are out, those with later numbers too, whether he is one who may send; and at its price, held to the base fee of
  the next block, which the head's header tells. What is refused by any of this with `-32000` **has not left this machine**, or nobody took it: another with its number
  may be signed in its place. From here it goes to nobody any more, unless it is sent anew: not when the chain leaves a block, and not
  for an earlier question with the same bytes that waits here still (that one is answered with `-32010`).
* **"Refused" is said only where it is certain**, for whoever signs another in the place of one that comes into a block after
  all pays twice. All that is not certain is `-32007`: whoever gets that signs none with a later number in its place before he
  knows. Programs look for words in an error's message (ethers and viem take "nonce too low" for a reason to sign another), so
  there are none of these in the message of a `-32007`; what was said stands beside it, in `data`. (That phrase is told in other
  words there too: ethers, web3.py and alloy write `data` into the text of what they throw.) Go by the code, and by `data`:
  ethers has both in `e.error` or in `e.info.error` (its own `e.code` is a word), viem in
  `e.walk((x) => x.name === "RpcRequestError")`, web3.py in `e.rpc_response["error"]`. And by this door's code alone: where a
  library asks several servers (viem's `fallback`), what it throws is the last one's.
* **One transaction is refused, and not the payment.** What to do next for the same payment stands at the end of this chapter:
  "Never to pay twice".
* **Then it goes out**, whole and at once: to all sessions but one of three or four, or two of five or more. These are kept
  silent, the farthest. A node does not tell whoever gave it a transaction, so when one that was kept silent tells of this one, it
  has come round by the network: the sign that it spreads. Of one or two sessions none is kept silent, and nothing is known of that.
* **With each new block** it is given to the sessions that have not had it: those that are new, and one kept silent that has told
  nothing for four seconds. No node is given one twice over one session, some hold that against whoever does it (but it is if it is sent
  anew after the 25 blocks told of here). Over a new session
  with the same node it is, if that has told nothing of it: what was written to a session that had just ended nobody has read. After
  25 blocks without it (five minutes on Ethereum) it is given to nobody any more, its number counts as free, and it can be sent
  again; should a block have it within the hour, that is told all the same. The nodes may have it still: so for that hour another of
  the same number has to offer 10% more than it, as if it counted; and another for the same payment has its number, whatever
  `pending` says by then. One that is out when the rules change, and that the new ones do not take, is given to nobody from then on,
  nor is what its sender sends after it before another has taken its place.
* **What became of it is told by the blocks.** When its sender's number has gone past its own, the blocks since are asked for their
  transactions, which are held to the root in the header: there it is, with its place, or the one that was there instead (also
  one with blobs). A block that the chain leaves has nothing of it any more, and it is out as one that has just gone: for 32 blocks
  this is watched. (But one that was given to nobody any more when another used its number stays so if the chain leaves the block of that
  other: whoever sent the other had been told that this one is over.)
* **Several of one sender** go out one after the other, each when those before it are out: 16 of one sender at a time, 64 in all. Of an
  account that has taken on code by EIP-7702, or is about to by an authorization of its own that one of these brings, one at a time,
  for the nodes keep no more; and one that brings such an authorization goes out only while nodes may have no more than one of his that
  is in no block yet, the one whose place it takes among them: so it cannot be raised while another of his is out beside it. (Only what
  went from here is looked at. The nodes count authorizations of his in somebody else's transaction as well: what is one too many they
  drop in silence, and here it is told as `taken`.) One with the
  number of another that is out takes its place if it offers 10% more of both, the fee and the tip (in whole wei, rounded down, as the
  nodes reckon it). If nobody takes it the one before it counts again.
* **`--send-to URL`** (as often as wanted; none if not given): somebody who is given each transaction too, by `eth_sendRawTransaction`
  over HTTPS: a builder of blocks, or a relay. He is asked again with the next block only if he did not say yes or no. (And once more at once, over a
  new connection, where the one kept from the transaction before had ended. A no to that is none: he may have read the first.) A no is an
  error that says that the question does not read (`-32700`, `-32600` to `-32602`), or one in words by which Geth, Reth or Nitro refuse
  one, with a status of 200 or of 400 to 499 (but not 408, 409, 425, 429 or 499). It is none
  * where anything in his answer says that he has it already, that a time was over, or that its number is used: that may have been by this
    very one;
  * with the code `-32603` or `-32005`, a failure of his own, or too much asked of him. (BuilderNet's no's have the first: none of them
    counts, and it is asked again);
  * where he says that its sender cannot pay for it, or that its price is below the block's: this door has just proved that both are not
    so, hence he goes by another block, and that one may have it;
  * where his pool is full: Reth has shown it to others before it finds that out.

  The request is signed (`X-Flashbots-Signature`) with a key that is made when the node begins and is nobody's: BuilderNet takes nothing
  without. Each is given eight at a time, each of these over a connection that carries the next as well, if that waits by then. (Where
  fewer than eight are under way each has a new one. At more than ten a second BuilderNet, which lets one machine open ten a second and
  hold ten, does not let all of them in, and is asked for those again with the next block.) The others wait their turn, last of all what
  he is asked for again; and what has come into a block meanwhile, or is given to nobody any more, does not go to him. What comes after
  the host in a URL may be a key, and is shown nowhere.

`shard_tx` tells, in this order, by the newest block that was looked at (that is some milliseconds after the door has it; a block that
the chain leaves in that moment is named still):

| | |
|---|---|
| `hash`, `sent` | when it went out (nanoseconds since 1970); null: it did not go from here; or not yet (`why` says then that it is being sent: that may last for 30 seconds, also when its caller has gone); or nobody remembers (10,000 are, and those of the last hour; none over a restart). And so is all the rest |
| `taken_after_ms` | how long after that the first had it |
| `block`, `index`, `heard_after_ms` | the block that has it, its place there, and when that was found out. (It is looked for until an hour after it went. After that null says nothing: its receipt tells) |
| `counted` | whether it is on its way still. False with neither a `block` nor a `replaced_by` is no end: it is given to nobody any more, and a block may have it yet |
| `from`, `nonce`, `block_hash` | |
| `spread_after_ms` | when a node told of it that did not have it from here |
| `replaced_by` | the transaction that used its number, if one was found. If that one was for the same payment, that was it |
| `why` | why it is given to nobody any more, or not at this block, or not yet: another with its number is out in its place, too many blocks came without it, it had come to its end before another used its number (and the chain has left the block of that other), one with a number before its own is missing, it was refused when it was sent again, the rules are others by now, its sender can no longer pay for it, its price is below the next base fee, or it is being sent at this moment. After more than 192 blocks without a look (this machine was cut off) it is not known who used its number, and it may have been itself: its receipt tells |
| `places` | everybody it was meant for: `to`; `client`, as a node names itself; `is`: `taken` (written to the node, or the builder's yes: `after_ms`), `silent`, `going`, `lost` (the session ended before; or its turn there came when it had come to its end), `refused` (the builder's no) or `unsure` (no answer that says it, this time or an earlier one: `said`. So it is told of every builder where somebody may have it of an earlier time that it went out; and of a node that had it over a session which has ended, where it could not be given it anew); `told_after_ms`: when the node told of it |

| refused with | because |
|---|---|
| `-32602` | it is no transaction that could be sent from here: not signed for this chain, of a kind that is not passed on, too large, or it does not read |
| `-32000` | **refused for certain**: the rules or its sender's account speak against it, in geth's words where geth has some, and it did not go from here before; or its number was used by another that is known here (in the chain as it stands: should it leave that block within the next 32, this one may come in after all); or there is no session, and every builder refused it for certain (what counts as his no: `--send-to`, above); or another with its number was sent at the same moment and took its place before anybody had this one (`out`). `data` tells what is known: `next_nonce`, `block`, `nonce`, `balance`, `base_fee` (the next block's); and where another of its sender's with the same number is known here, `used_by`: that one used the number; or `out`: it went from here, and a block may have it yet. **`next_nonce` comes after all that count here (`counted`): it is right for another payment**, and for the same one only as told below. (Not where it is the number of the one that `out` names: that one is over, since 25 blocks came without it, and may come into a block yet. Another payment with this number takes its place, for 10% more of both, and what that one was for is not paid then. To have both, send the bytes of that one again first: it counts again, and the next number is the one after it.) (Of what went before this process began, or another way, or so long ago that it is remembered no more, only its number tells here: of such a one `-32000` for its price or its sender's money says that it does not go now, and not that nobody has it) |
| `-32002` | no block is held whole yet; or the newest one here is more than two minutes old, by which nothing can be said of the next: this node has just begun, or was cut off. **Ask again** |
| `-32006` | there is no session with a node at this moment: it has not gone. `data` is as with `-32000` |
| `-32007` | **not known: a block may have it, or come to have it.** Nobody said that he has it, and somebody may (it is followed, `shard_tx` tells, and its number counts as used until then); or it is refused now, but went from here before, and somebody may have it of that time: `data` is `{"hash", "said"}`. Or its number is used, and it may have been this very one that did, sent another way or before this process began: `data` is as with `-32000`, but that its `block` is the one that used the number, or a later one, also where he was judged by one before it. What to do then is told below |
| `-32010` | **ask again**: as many are out as may be (above), as many wait for the network as may, his account is not to be had with a proof at this moment, or the same was refused for another who sent it while this question waited here |

**Never to pay twice**, go by the payment, and not by one transaction for it:

1. **Sign, write the bytes down, and only then send them.** Whatever comes back that is no hash, and nothing at all, leaves you these
   bytes. Send them again as often as you like: they are one transaction, and the answer is told anew. (The door goes on with a
   transaction for up to 30 seconds though its caller has gone; viem ends a question after 10 seconds, web3.py after 30, if nobody
   tells them otherwise. `sendTransaction` of an ethers wallet, or of viem, signs and sends in one, and hands the bytes to nobody:
   called again it signs another, with the number after the one that went. HTTP status 503 says that nothing was read: 32 connections
   were open already.)
2. **Another for the same payment has the same number**, whatever `next_nonce` or `pending` say, for as long as one that was signed for
   it before may come into a block yet: only one of them can ever run. One may come yet if it was given to anybody, here or elsewhere,
   and its number is not used: also where `counted` is false.
3. **It has a later number, the `next_nonce` of `data`, only where none of those before it can come into a block any more**: each was
   refused with `-32000` or `-32006` each time that it was sent, and was sent nowhere but here (viem's `fallback` sends it elsewhere by
   itself, when a server has not answered in time, or has answered with an error); or its number was used by one that is none of them
   (`used_by`, `replaced_by`). If one of them used it, that was the payment, and its receipt tells whether it went well. A question that
   you had no answer to is no refusal. Send the same bytes once more, within the hour: if they are refused then, that holds for the
   earlier question too, if that had come to the door by then and the same process runs still (`started` in `shard_status`). After more
   than an hour it does not (10,000 are remembered, and past that those of the last hour): then the second rule holds, and another for
   the same payment keeps the number. A tunnel or a proxy between may hold one back and hand it over later: that is a new one to this
   node, and goes out.
4. **Where the number is used, and not known by which** (`-32007` with a `next_nonce`), ask a JSON-RPC that has receipts (this door has
   none, and answers the same however often it is asked) for those of all that you signed for this payment. There is one: that one ran.
   **That there is none says nothing at first**: behind one address there may be several machines, and one that has not come to `block`
   yet has none; and one that stands still never has one. So ask that JSON-RPC for its newest block as well (`eth_blockNumber`), and for
   the receipts until a minute after that was `block` or a later one; and a second one, somebody else's, if there is one. Still none:
   no block has any of them, and none can have one any more, unless the chain leaves the ones that are there. (What such a one says is
   its word: nothing of it is proved here.) If you gave none of them to anybody before, it was something else that used the number.

Where another of the same number went from here and a block has just come, the door waits up to a second to learn which of them it has.

**What it does not do.** What goes to nodes is public: whoever listens sees it before a block has it, and can act on it. `--send-to` does
not change that: it goes to both. `taken` says that a node was given it, not that it kept it: a node does not say so, and its pool may
have rules of its own. A gap in the numbers is refused, for no node passes on what comes behind one: who sends some transactions
another way has to send the next that way too, until they are in a block. There are no receipts: whether it went well is read from
what it changed. Chains that reckon the base fee another way than Ethereum are refused at the start (BSC, Polygon).

Builders that take single transactions (2026-12-22; these three built 62 of 70 blocks looked at). Each keeps what he is given to
himself by his word alone:

```text
--send-to https://rpc.titanbuilder.xyz    (nearer ones: us. eu. ap.rpc.titanbuilder.xyz)
--send-to https://rpc.buildernet.org      (direct-us. direct-eu. direct-ap.buildernet.org)
--send-to https://rpc.quasar.win
```

**Measured** (2026-12-24). NO transaction that could enter a block of a public network has been sent, to a node or to a builder. So
it is not known how soon one from here is in a block of mainnet, nor what the builders say to one.

* On a private network of three geths (1.17.11), one of them making the blocks: 276 transactions at the bounds of the rules, by those
  of today and by Amsterdam's -- of every kind, with one unit of gas less than needed and with just enough, one byte too long, one wei
  too poor -- were put to this door and to geth's: 115 were taken by both and 155 refused by both. Six more this door refuses and
  geth keeps for later: a number too high, a fee below the next block's.
* There, twice, 1,600 transactions of 40 senders were sent, in 32 and in 46 seconds, 64 out at a time. The geth that was kept silent
  told of every one of them, after 23 and 51 ms in the median, the last after 0.8 s. Every one was found in the block and at the place
  where geth says it is. No session ended, and the blocks meanwhile (26 and 31) were followed no slower than those before.
* There too: one that pays more in the place of another, a number used by a transaction sent elsewhere or by an authorization, a
  block that the chain left and the one that had the transaction then, 25 blocks without it, and the fork with transactions out:
  one whose gas is enough by the rules of today and not by the next is told so with the first block after it.
* There again, with the program as it was after a review (2026-12-25): the 276 with the same verdicts, and 1,600 in 48 seconds, each found
  at its place. And: a number that a transaction with a blob used, which is named for it; one that 25 blocks had come without and
  geth still had, whose number was refused here and there for the same price, and given by both for 10% more; one that the fork
  made impossible, and its sender's next, which waited until another had taken the place of the first; and a node whose newest block
  was an hour old, which took nothing until a block of the last two minutes came.
* On mainnet and Hoodi 351 transactions that had long been in final blocks were put to the door: none was taken, each for the reason
  that is true. 331 because their number is used (which was said with "nonce too low" and `-32000` then); ten for their blobs, ten
  because they offer no tip. The numbers and balances it proved of 80 of their senders were those of a public JSON-RPC at the same block.
* The look at a transaction took 18 ms in the median on mainnet for a sender nobody had asked for before (90%: 152), and 1 ms for
  one that was: ask for the sender's `pending` number first, as whoever signs has to. After that it is written to the nodes within
  a millisecond or a few.
* A builder has it later: he is reached over a new connection (one for each of the first eight that go at once, and what waits
  behind them goes over these). Until one stands takes 57 to 74 ms from the machine of the trials to the first address of each of the three
  above (what is behind it may be farther), and a quarter of a second to half a second to those of theirs on other continents.

## The ring (`--ring PATH`)

Every change, as it is applied: a shared-memory ring in cochain's own format (one writer, any number of readers,
each at its own pace; `shard_base::ring::Reader`, or cochain's `cochain_core::ring::Reader` -- the same code). The
records (`shard_base::rec::shard`), little endian:

```text
BLOCK   (32) 176  chain u64 | number u64 | time u64 | hash [32] | parent [32] | state_root [32] | flags u32
                  | changed u32 | base_number u64 | base_hash [32] | base_fee u64
ACCOUNT (33) 132  number u64 | address [20] | nonce u64 | balance [32] | storage_root [32] | code_hash [32]
SLOT    (34)  92  number u64 | address [20] | key [32] | value [32]
HELD    (35)  68  number u64 | address [20] | slots u64 | storage_root [32]
CODE    (36) 28+  number u64 | address [20] | code (the rest)
START   (37) 48+  number u64 | hash [32] | chain u64 | address [20] x n
POOL    (38) 176  number u64 | holder [20] | id [32] | flags u32 | sqrt_price [20] | tick i32 | liquidity u128
                  | fee_growth0 [32] | fee_growth1 [32] | lp_fee u32 | protocol_fee u32
```

A record longer than a reader knows is read (fields are added at the end); a shorter one is not -- a BLOCK of 168
bytes is an older writer's, with no base fee.

* **A block's records come BEFORE its BLOCK record**, each with the block's number: who reads a BLOCK record has
  read everything that block changed in what is held. `changed` is how many ACCOUNT records it has; a SLOT or CODE
  record has its contract's ACCOUNT record in the same block. (But for one thing, on Base alone, where most blocks are
  known by their logs: that a contract was sent ETH is in none, so its balance, and the storage root of v4's manager,
  are told a minute or two later: `docs/part.md`, "The ring and the status".)
* **`base_number`, `base_hash`: the state the block's records start from** -- the block before it on the ring, or
  (after a start) the state the node started from. A reader whose state is that block applies the records; one
  whose state is another asks the door again. This is the rule that keeps a reader true across gaps, restarts and
  blocks the chain took back.
* **SLOT `key` is the slot as the chain keys it: Keccak-256 of its number** (32 bytes, big endian). A reader hashes
  the slots it cares for once and matches on (address, key). `value` zero: the slot holds nothing.
* **Values are what holds AFTER the block, never differences.**
* BLOCK `flags` bit 0: the block was learned from the consensus layer's gossip. Bit 1: it is NOT the child of its
  base -- blocks between were not followed one by one (filled in by their access lists, or walked over), or the
  chain turned (blocks it left taken back). What is held is this block's all the same: the SLOT records before it
  say every slot that differs from the base. (Where a chain is held by its peers alone, its number may then be lower
  than its base's: the held block turned out to be none of the chain's.) Bit 2: followed by its access list (from
  Glamsterdam on; bit 1 set too if blocks between were filled in by theirs). Bit 3: the block came whole from the
  consensus layer's gossip --
  a builder's envelope (`execution_payload`), its list with it: nothing was asked of a node but the proofs.
* ACCOUNT: a held contract's account after the block (its storage root is the root the block's slots bring it to);
  CODE: its code changed (the ACCOUNT record names the new code's hash).
* HELD: **the ring does not carry the contract at this block** -- nothing else of it is in the block. A reader
  forgets what it holds of it and asks the door. Said for a contract the node took whole from the network (with
  its first block), and for the largest contracts of a block whose records would pass an eighth of the ring.
* START: a writer began, at the state of block `number`, holding the contracts it names. Records after the last
  BLOCK and before it are of a block never finished: dropped. A contract a reader holds and the writer does not
  name is not carried from there on: forgotten (the door, if it is watched again later).
* **One node writes a ring** (`PATH.lock` is held while it runs). At a start the node sets a ring aside
  (`PATH.set-aside`) that is another chain's, of another size, or whose history does not hold, and begins a new
  one at the path: **a reader that has read nothing for a few seconds checks whether the path is still the file it
  opened (its inode), and opens the new one** (`evm-shard tail` does).
* Reading: open the ring, ask the door for the block it answers for (`eth_getBlockByNumber`: number and hash) and
  the slots wanted, then apply each BLOCK whose base is the state held -- from the first whose base is the door's
  block -- with the records read since the BLOCK or START before it. A block whose base is another, a ring run
  over, a HELD contract wanted, a ring set aside: the door again. `evm-shard check-swaps` reads it this way.
* **POOL: a Uniswap pool's own words after the block**, for every watched pool the block changed them of (and for
  every watched pool with the first block after a START): `holder` the v3 pool or the v4 PoolManager, `id` zero or
  the v4 pool's id; `sqrt_price` (Q64.96) and the fee counters (`fee_growth`, Q128.128: what a unit of liquidity in
  range earned since the pool began) big endian as the chain keeps them; `tick`; `liquidity` in range; `lp_fee` the
  fee its liquidity is paid and `protocol_fee` the protocol's (hundredths of a basis point; v4: `protocol_fee` is two such rates
  in one number, each a part of the amount paid in: the low 12 bits for what is paid in token 0, the 12 above them for token 1;
  v3: the pool's fee and its `feeProtocol` byte; PancakeSwap: the pool's fee and its `feeProtocol`, which is what the protocol
  keeps of that fee in ten-thousandths, the low 16 bits for what is paid in token 0 and the high 16 for token 1). The door's
  `lpFee` and `protocolFee` are the same numbers.
  `flags`: which words changed (bit 0 the price word, 1 liquidity, 2 and 3 the counters),
  bit 8 a listing of every pool. Read from the held state after the block, so said even of a contract the block
  calls HELD: a reader of pools needs nothing else of the ring.
* BLOCK `base_fee`: wei a unit of gas, from the block's header.
* `evm-shard tail --ring PATH --slots` prints it (`--pools`: the POOL records); `evm-shard replay --snapshot FILE
  --ring PATH` brings a snapshot forward by it and checks every root.

### Reading a pool from it

| | slot | holds |
|---|---|---|
| Uniswap v3 pool (its own contract) | 0 | sqrtPriceX96 (low 160 bits), then the tick (24 bits, signed) |
| | 1, 2 | the fees ever earned by a unit of in-range liquidity, token 0 and 1 (X128) |
| | 4 | the liquidity in range |
| PancakeSwap v3 pool (its own contract) | 0 | as Uniswap's |
| | 2, 3 | the fees ever earned by a unit of in-range liquidity (slot 1 has the protocol's part of the fee) |
| | 5 | the liquidity in range; the ticks are in 6, their bitmap in 7 (Uniswap's: 5 and 6) |
| Uniswap v4 pool (inside the PoolManager) | `s = keccak(id, 6)` | sqrtPriceX96, tick, then the fees' settings |
| | `s+1`, `s+2` | the fees ever earned by a unit of liquidity |
| | `s+3` | the liquidity in range |

The key on the ring is `keccak(slot)`: for a v3 pool `keccak(0)`, `keccak(4)`; for a v4 pool `keccak(s)`,
`keccak(s+3)`. `evm-shard pools` finds the pools and their ids; `data/pools-ethereum.txt` is the list as found. The door says
`"pancake":true` of a pool of PancakeSwap's, after `"v4":false`; of others it says nothing of the kind.
The POOL records say all of this decoded; the door's `shard_pools` says each pool as the head leaves it:

```json
{"block":26645900,"hash":"0x..","time":1797460367,"pools":[{"key":"0x88e6..","name":"v3-USDC-WETH-500","v4":false,
 "holder":"0x88e6..","fee":500,"spacing":10,"token0":{"symbol":"USDC","address":"0xa0b8..","decimals":6,"peg":"USD"},
 "token1":{..},"tokens_proved":true,"sqrtPriceX96":"0x..","tick":195000,"liquidity":"…","feeGrowthGlobal0X128":"0x..",
 "feeGrowthGlobal1X128":"0x..","lpFee":500,"protocolFee":0,"price":0.000333}]}
```

`price` is token1 a token0 in whole tokens (null where a token's decimals are not known: `--tokens FILE`,
`data/tokens-ethereum.txt`). A pool's tokens are looked for among those of that file; without it no pool has any. They are what
its own code says (a v3 pool's addresses are immutables in its code, looked for there) or what its id proves (a v4 pool's key
hashed again): then `tokens_proved` is `true`. Of a v4 pool with hooks they are what its name says, where each symbol in it is
one token's alone, and nothing proves them: `tokens_proved` is `false`. Every other pool has none (`null`; and it is `false`).

`shard_pool` is asked for a pool by its `key`, or by its `name` where no other pool has the same. It has the pool as above under
`pool`, and beside it `ticks` (`[tick, liquidityNet]` each, from the pool's bitmap and tick table) and `depth`: for 1, 5, 25 and
100 bp, the token1 paid in to move the price up that far and the token0 to move it down, walked across the ticks as a swap would
(the pool's fee comes on top):

```json
{"block":26645900,"hash":"0x..","time":1797460367,"pool":{"key":"0x88e6..",..},"width":2000,"ticks":[[194990,"-1234"],..],
 "depth":[{"bp":1,"up":{"token1_raw":..,"token1":..},"down":{"token0_raw":..,"token0":..}},..]}
```

`width`: how many ticks either side of the price are listed. `token1` and `token0` are in whole tokens (`null` where the decimals
are not known), `_raw` in the smallest units.

## The status (`--status FILE`, `shard_status`)

One line of JSON, rewritten every block: `chain`, `head`, `hash`, `state_root`, `head_time`; `contracts`, `slots`;
`blocks_followed`; `blocks_between` (blocks passed over between two followed ones: a gap is walked over, or filled in by the
blocks' lists, not lost); `blocks_filled` (of those, filled in by their access lists); `blocks_taken_back` (blocks the chain
left, undone by what they replaced: the last 64 followed by lists are kept for it); `from_payloads` (blocks that came whole from
the gossip's envelopes); `gossiped_never_held` (blocks the gossip named and a node had the header of, whose state or list no
node came to hold; one whose header no node asked had is told in the log alone); `walked_again` (a contract that came out with
another root than the chain's and was taken again -- by a walk, or whole: should stay 0 but at a start from an old file);
`last_block_ms`, `last_block_bytes`; `by` (trie nodes, or access lists: the block's own); `heads` (gossip; peers; node; or "node
(the gossip silent)": no block gossiped for 36 s, the serving nodes' headers followed until it speaks again); `sessions` (each:
`node`, `client`, `eth`, `snap`, `lists`, `rtt_ms`, `wins` -- questions it answered first --, `secs`); `sessions_taken`,
`sessions_let_go` (slow ones culled, and ones whose answer did not check); `snapshot_block`; `build`; `started`, `at`. With
`--calls`, at its end,
`calls`: the door's questions of that kind `answered` (a revert is an answer) and `refused`, those `begun_again` because the
head had moved; the accounts, slots and codes `asked` of the network, those proved again at each block among them, and the
`asked_bytes` that came; the `accounts` and `slots` remembered when the last block came. With `--send`, after that, `sending`:
the transactions that are `out` now, and since the start those `taken` by somebody, `refused` (at the door, or by everybody; not what
is answered with `-32007`), found `in_blocks`, and `passed_by` something else that used their number. With `--attest`, at its very end, `proposers`: the gossiped blocks
that were `signed` by the validator whose turn it was; those `refused` because they were not, or were of another time than the one they
came at, and so not followed; those of which it was `not_known`; and of the last 300 signed ones how long the check took (`check_ms`: `p50`, half of them no longer; `p90`, nine in ten) and
how long they waited for it (`waited_ms`: next to nothing, for it is done while the nodes are asked for the block).

## Sessions

The node keeps `--sessions` (3) sessions with serving nodes. Each question goes to the two nearest that are not busy, and the
first answer that checks against the block's roots is taken; every sixteenth question goes to all, so that a node grown nearer
is found. (The portions of a contract that is being taken go to the nearest alone, and to all if that one has them not; what the
door needs goes to one at a time.) What these two do not have of a block yet is asked of all: the accounts at every eighth try,
the storage at once. A node whose answer does not check is let go, and the slowest is let go now and then for another, until two
are within 150 ms; one that takes a second for a small answer is let go even then. The nodes that let it in are remembered
(`--remember`, the newest 32) and knocked at first; the nodes the DNS list named (`--known`, the newest 3,000) next, so that a
start does not wait for a walk of the list.

## At the fork (Glamsterdam: mainnet targeted 2027-01-26; Hoodi since 2026-12-15)

Nothing is changed by hand. The node follows each block by what its header commits to:

* **A header with an access list** (EIP-7928; field 21) is followed by that list: the slots, balances, nonces and
  code the block left are applied, and only the watched contracts the list names are proved against the block's
  state root (a few KB, where proving every contract took 1.4 MB). The first such block switches the sessions it
  wants: from snap/1 nodes that give trie nodes to nodes that give lists (`eth/71`, or `snap/2`); snap/2 is offered
  from then on (`--snap` given: as given).
* **Blocks not followed one by one** -- missed, or since a restart -- are filled in by their lists (headers asked
  back from the block to what is held, then their lists, each against its header's hash). **A chain that turned**:
  the blocks it left are taken back by what they replaced (the last 64 are kept), then the new blocks applied.
  Either way the ring is told one BLOCK whose base is the block it last told (bit 1 set). Past 1,024 blocks, or
  where no list is given, every contract is proved at the block and those that changed are taken whole.
* **Heads** (`--heads RING`, cochain's beacon listener): before the fork a beacon block carries its execution block;
  after it, a beacon block carries a builder's bid (the block's hash and parent: the header is asked of a node by its
  hash), and the block itself comes in the builder's envelope on the `execution_payload` topic, which the ring
  carries as GOSSIP code 10 once the listener takes it. An envelope is taken only if the header rebuilt from it
  hashes to its block hash -- then its list is the header's, and the block is followed with no round trip but the
  proofs. Both layouts are read; which one a block has is told by its bid naming its own slot and parent. With no
  block gossiped for 36 s (a listener that does not know the fork yet) the serving nodes' headers are followed.
* **`--attest`**: whose turns the first slots after the fork are is said by the state before it, so the first block is checked as the
  last one was. Both names under which validators sign are tried for every block: a fork that comes sooner or later than the
  time written in the program has nothing refused. While the listener does not know the fork there is nothing to check,
  and `proposed` and `attested` in `shard_attested` stand still.
* **`--calls` and `--send`** go by Amsterdam's rules from the first header on that has an access list.
* **What was tried of these three.** The proposer check: with made-up states from before the fork of both networks, and blocks signed
  after it; and with a real state, key and block of Hoodi's from after it. Calls: on Hoodi, against a public JSON-RPC. Sending: on
  a private network of three nodes that went over with transactions out. All three at once: on Hoodi (2026-12-24, eight minutes, one
  contract), 42 blocks followed by the lists in their envelopes, 30 ms each in the median; three false copies before every block
  of the second half, all refused; 82 questions that needed the network and whose answers were known (the hash of the block before, by
  the chain's own contract; an account that nobody has), all right, 30 ms each. Nothing was sent there. **Not tried**: all three at
  the moment of a fork itself; the public networks that have gone over did so before this was written.
* `evm-shard gloas --dir DIR` checks the readers on blocks and envelopes as a beacon node's API serves them;
  `gloas --ring RING` rebuilds the headers of a listener's pre-fork blocks; `feed` and `tools/beacon-poll.py` stand
  in for a listener where none runs (the Hoodi rehearsal).

## The snapshot (`--snapshot FILE`)

The whole held state as of one block, written every `--snapshot-every` seconds (600) -- and at a stop, unless a ring holds every
block since this run last wrote it ("It stops when told to", above), or this run applied none: `crates/cli/src/store.rs` says the
format. It ends in its own hash; a file cut short is not read. A node
started from it brings it forward by its ring, then -- on a chain without access lists -- walks from the chain's head
down to what changed since, however old it is. On a chain with them (Glamsterdam on) the blocks between are filled in
by their lists, up to 1,024 blocks (~3.4 hours of mainnet; nodes keep lists about two months); further, or across
the fork, every contract is proved at the head and those that changed are taken whole again.

## What it proves, and what it takes on trust

Every account, slot and code it holds is proved against the state root of the block it says it holds; so is what a call
fetched. The state root itself is taken from the consensus layer's gossip (`--heads`). With `--attest` a gossiped block is followed only if
the validator whose turn it was signed it, as soon as whose turn it is is known here (8 to 60 s after a start; until then, and
without the switch, it is the gossip's word). The two thirds of the committee that sign it some 8 to 9 s into its slot are not waited
for: `shard_attested` says which blocks have them (`docs/attest.md`). A reader that needs more than the newest should wait for
that, or a block or two, as it would with any node's head. While the gossip is silent the head is the serving nodes' word
(`heads` in the status says so), and no signature stands behind it.
In which block a transaction sent from here is, is proved by that block's own transactions; who has it before that is the word of
whoever says so.

## What it costs (mainnet, 372 contracts: 371 Uniswap v3 pools and the v4 PoolManager)

2.59 million slots. As a service with `--attest --calls --send`, five days (2026-12-25 to 30): 653 MB resident (830 at
the most), 16 threads, 3.1% of one processor; 41,274 blocks followed and 8 passed over, each held (until the morning
of the 30th) 2.30 s after its time in the median, 3.76 at the 90th percentile and 7.12 at the 99th, for 215 KB. Before
that, without the three: 2.49 million slots, 619 MB (656 at the most), six threads; taken whole in 15 s from a near
node; a block applied a median 172 ms after it is gossiped with a near node (1.2 s at the 90th percentile; 3-4 s with
one a quarter of a second away: a block is some fourteen round trips); 180-360 KB a block from the network; a snapshot
of 140 MB, written in 1.4-1.7 s and read in 3.6-4.4 s.

What the three switches add (`--attest --calls --send`; two pools on a machine of two small processors, 2026-12-24): 5 MB of
memory of its own after 755 calls (53 against 48; the listener's ring, which is mapped, is counted beside that: 16 MB there
at the most), five threads (18 against 13), 2.6% of one processor against 1.7. The blocks took what they took without them:
127 ms in the median while the door was asked five times a second, 135 while it was not. What calls remember is bounded
(above). The service has room to 1,500 MB.
