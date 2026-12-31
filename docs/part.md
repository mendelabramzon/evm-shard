# `evm-shard part`: chosen slots of a chain whose peers hand out no state

`evm-shard run` takes whole contracts from Ethereum's peers. On Arbitrum, Robinhood Chain and the OP Stack no peer
gives state to a stranger (`docs/other-chains.md` says how that was found out). What those chains do give in public is
**blocks signed by whoever makes them**, the moment they are made. So this node takes the two halves from two places:

* **which block is the newest, and its state root**: from the sequencer's signature, heard live;
* **what the slots hold**: from any JSON-RPC there is, each slot with its proof, checked against that state root.

A JSON-RPC here is a stranger too. It can refuse and it can be late; it cannot make a wrong value pass. So free ones do,
several at once, and any of them can be replaced by another.

```sh
evm-shard part --chain robinhood --list data/pools-robinhood.txt --tokens data/tokens-robinhood.txt \
    --manager 0x8366a39cc670b4001a1121b8f6a443a643e40951 \
    --far https://robinhood-rpc.publicnode.com --far https://robinhood.rpc.blxrbdn.com \
    --rpc 127.0.0.1:8557 --ring rh.ring --status rh.status
```

It is one process, needs no disk and no key, and has been run on a machine of two small cores.

## What it does, block by block

1. **Hears** a block. Arbitrum and Robinhood: the sequencer's feed (a WebSocket; a signature on every message). Base, OP
   Mainnet, Unichain, Ink, World Chain: the network's own gossip, as one of its peers (discv5, libp2p): it calls others, and
   others may call it (`--listen`, below). A block that the sequencer's key did not sign is not taken; nor one whose own
   time is a minute behind this machine's clock or 15 seconds ahead of it, because an old block is as well signed as the
   newest and anybody can pass it on again. (So the clock has to be right. A message that came by way of Ethereum does not
   say when its block was made: it counts as made when the one before it was.) What a feed hands on after a break of more
   than a minute is no newest block either, but
   its transactions are in the chain, and `shard_tx` tells where. Arbitrum and Robinhood are heard from two feeds at once
   (`--feed URL`, several times, for others): the second is some half a second behind the first, and takes its place where that
   breaks off. A connection to the first can come to be as late as the second is, and stay so. The service's to Robinhood's were, for
   days: the one looked at on 2026-12-30 was eight hours old and half a second late. New ones were on time: in 22 trials of some
   minutes on the same machine, the week before, and one from another address that day. (Why is not known, nor for how long a
   new one stays on time.) So where the second feed was less than 150 ms behind in the median of its last two hundred messages, and
   that for a minute, the connection to the first is given up for a new one; the next not before ten minutes, and where none was
   ahead since, after twice as long each time, up to an hour. (Not with feeds of one's own: which of those is meant to be behind is
   not known. Nor is it found out where the first is late by less than some 300 ms on Robinhood and 600 on Arbitrum One.)
   What neither said within two seconds is fetched from the feed's archive (`--archive URL`, or `none`). That has
   whole pieces of fifty messages, so it is asked once the piece is full: up to 13 seconds later on Arbitrum One, up to 5 on
   Robinhood. (On 2026-12-24 it had the last 800 messages of either and not the last 1,600: at least three and a half
   minutes, and one and a half.) Each message is signed, whoever passes it on. If the sequencer signs a number again, the
   chain is what it signed last, by the messages' own times: a relay or an archive that still has the first turns nothing back.
2. **Runs** the block's transactions that may reach what is held, here, on the last proved state (revm). That gives the
   state after the block about a millisecond after it was heard. It is a forecast and is told as one: `pending`.
3. **Proves** the block's state as soon as some JSON-RPC has it: the header (its hash must be the signed one), each held
   contract's account, and the slots that changed. Once a contract's forecasts have mostly come true, its storage root
   alone is asked for: if it is the foretold one it proves every slot at once. That state is `latest`, and it is kept
   for `--keep` (64; on Base 256, with `--no-receipts` 64) views, and for fewer where these would have more than a million slots
   together: 64 of them from 15,000 slots held on, 256 from 3,900 on. (`base` as it is deployed holds some 5,100: 195 views, which
   is 39 seconds.) On Base it is known of most blocks without a question that they touched nothing of what is held: "Asked only
   where something moved".
4. **Answers** at the door from memory. What is asked for and not held is fetched with its proof, answered, and held
   from one of the next views on, until nobody has asked for it for `--forget` seconds (600; on Base 60, with `--no-receipts`
   600): a slot alone, or the contract. If nobody proves it at that moment it is taken into one of the next views all the same,
   and a question at `latest` waits up to two seconds for that. At most 150 contracts beside the list's and 50,000 slots are
   held. Where the JSON-RPCs do not bear a call for each contract with every view, fewer are: half of them are let go, and the
   room comes back by one doubling in five minutes. What is asked for beyond is answered all the same, fetched each time, if
   that takes no more than 8 seconds.

A view is all of one block and never changes. Blocks may be passed over: a view goes from any block to any later one.

**`latest` is the newest block that was proved, however long ago.** Where no JSON-RPC answers any more, nothing is heard, or
the signing key is refused, the door goes on answering from it, and no error tells. Whoever acts on it looks at the block's
`timestamp`, or at `old_s` in the status: how many seconds old that block is by this machine's clock.

## The door (`--rpc ADDR`; without it there is none)

JSON-RPC over HTTP, single or in batches of up to 100.

| method | answer |
|---|---|
| `eth_chainId`, `net_version`, `eth_blockNumber` | the chain; the newest proved block |
| `eth_getBlockByNumber`, `eth_getBlockByHash` | the header of a block that is kept; `transactions` are the hashes of those that were heard, and `transactionsWhole` says whether that is all (on Arbitrum and Robinhood never: the chain's own first one is not among them). Whole transactions are not told |
| `eth_getStorageAt`, `eth_getBalance`, `eth_getTransactionCount`, `eth_getCode` | of any address: held, or fetched with its proof. The count at `pending` is the number the account's next transaction needs, by every transaction heard of it and by those that went from here and are in no block yet ("Sending"); its balance at `pending` knows those that were run here, without what gas they cost it |
| `eth_call` | run here on proved state; whatever it touches is fetched with proofs, and held as said above |
| `eth_estimateGas` | the least gas limit the call does not fail at (to 1.5%), found by running it; on Arbitrum and Robinhood with what its bytes cost at the most. With a price and a sender: within what the sender can pay |
| `eth_gasPrice`, `eth_maxPriorityFeePerGas` | the NEXT block's base fee: on Arbitrum and Robinhood a slot of ArbOS's state, on the OP Stack by the rule that the last proved header says; elsewhere the last block's. The tip is 0: choosing one is the sender's (`shard_tips` says what others pay) |
| `eth_sendRawTransaction` | the signed bytes to the sequencer (`--send-to` for another place, or for several at once): only a transaction signed for this chain, and none whose number is proved to be used. What the answers mean: "Sending" |
| `shard_tx` (hash, wait in ms) | where a transaction is by the signed feed: its block, its place among the signed transactions, how long after it was sent; and whether it is one of those by which its sender's number at `pending` is `counted`. It waits 30 seconds at the most. Twelve callers wait at once, for this or for a JSON-RPC; one more is told to ask again. **`"block": null` says only that it is none of those heard since the start**, of which the last 65,536 are remembered (on Robinhood some 19 minutes), and not that it did not run. Another in its place has its number, never a later one; and if `eth_getTransactionCount` is past that number by now, this very one may have used it: "Never to pay twice", in "Sending" |
| `shard_cost` (signed transaction, or call; block) | what it costs, whole: its gas, the next block's base fee, its tip, the part for its bytes, the operator's fee: "What a transaction costs" |
| `shard_tips` (blocks, contract or pool) | what others paid for their place in the last 100 blocks (1,024 at the most): "Tips" |
| `shard_sendIf` (signed transaction, conditions), `shard_ifPrice` (pool, lowest price, highest, blocks) | on Base alone: a transaction that is run only while the conditions hold; and the usual condition, written out: "Only while a price holds" |
| `shard_status`, `shard_held`, `shard_slots` (address, block) | how it stands; what is held |
| `shard_ladder` | with `--ladder`: what Ethereum says of the chain's blocks: the newest that is asserted there, the last that is confirmed, and whether they are in the chain that is signed: "The ladder" |
| `shard_pools` (block) | every pool of the list, Uniswap's v3 and v4 and PancakeSwap's v3 (these with `"pancake":true`): price, tick, liquidity, fees; `not_held` names those whose words are not all held (in the first seconds, and while nobody gives their contract) |
| `shard_pool` (pool, ticks), `shard_whole` | with `--whole` alone: one pool that is held whole, the ticks in use that many ticks either side of its price (2,000), and what moving its price 1, 5, 25 and 100 bp takes; how what is held whole stands: "Contracts held whole" |
| `eth_getLogs` | on Base, of the list's pools in the last blocks: by receipts held to what the sequencer signed ("Asked only where something moved"). Of all else like anything else: |
| anything else | refused; or, with `--pass URL`, asked of that JSON-RPC and handed on UNPROVED (receipts, logs) |

Block tags: `latest`, `pending`, a kept block's number or hash. At `pending` a slot that is not held is told as the last
proved block has it: it is held from one of the next views on, and forecast from then. Where nothing is run ahead (`--no-ahead`, as
`base` is deployed) `pending` says of every slot, and of whatever a call reads, what `latest` says. Two know more there:
`eth_getTransactionCount` counts what was heard and what went from here ("Sending"), and on Base `shard_pools` knows by the
receipts what the pools logged ("Asked only where something moved").

Calls run by Osaka's rules, and by Amsterdam's where the header names the block's access list (Ethereum's networks after
Glamsterdam). Arbitrum's chains have two switches of their own, read from their state every five minutes: whether a
transaction's data has its least price (EIP-7623; on 2026-12-22 off on Arbitrum One and on on Robinhood), and whether
tips are taken (on on both). Where they are not, a call sees the base fee as its gas price, whatever it offers;
elsewhere the base fee and its tip, `maxFeePerGas` at the most. `BLOBBASEFEE` answers 1 wei where the header says no
excess of blobs; it is no instruction on Arbitrum's chains; anywhere else the call is refused.

| refused with | because |
|---|---|
| `3` | the call reverted: its data is there |
| `-32000` | the call ended without an answer (out of gas, a bad instruction), or its sender could not pay for it; or the sequencer refused the transaction for certain, in its words, or a block has another one of its sender's with its number: what is known here of its sender is told with it, in words and in `data` |
| `-32001`, `-32004` | `shard_slots` of a contract that is not held, a pool that is not of the list, `shard_pool` of one that is not held whole, or of which nothing says how far apart its ticks are; a code that is not held at this moment |
| `-32002`, `-32003` | nothing is held yet; not a block that is kept here |
| `-32005` | **not run here, whatever is asked again**: it needs a Stylus program, one of ArbOS's own contracts (of `ArbSys` the block number and the chain id are answered), one of Base's own (its B20 tokens, their factory and registries), `NodeInterface`, or an older block's hash (on Arbitrum and Robinhood any; elsewhere its parent's is always known, and older ones as far back as every block was heard), or what a blob costs where the header says an excess; it needs more gas than a call has here, or hands back more than 1 MB; or a block is asked for with its whole transactions; `shard_cost` of a transaction that names beforehand what it touches or gives accounts code; `shard_tips` where no transactions are heard; conditions elsewhere than on Base |
| `-32006`, `-32007` | nowhere to send it; **not known whether it was taken**: it may have been, now or before. Whoever signs another with a later number may pay twice ("Sending" says what tells) |
| `-32010` | not to be had with a proof at this moment, or too many wait: **ask again**, some seconds later. (It is tried for up to 8 seconds, in smaller parts where a JSON-RPC says "less often", and for two or three where each says that it has not the block, its state or the contract; where all of them are left alone for longer than that -- a single one for 15 seconds, one of several for two minutes at the most -- it is refused at once.) The same where a call took 30 seconds, or had no turn in them, or lacked something still after 24 runs, and for the rest of a batch that took 30 seconds or 16 MB: ask for that in another |
| `-32601`, `-32602`, `-32700` | no such method; not such parameters (state and block overrides, access lists and authorizations are refused, not passed over; so are conditions that are not well formed); not a request, or more than 100 in one batch |

In two cases asking again does not help at once. What is not held of a **kept block that no JSON-RPC proves any more** is not
to be had: ask at `latest`. And a call that reads **more contracts that are not held than the JSON-RPCs bear in 8 seconds**
(two calls for each) begins with another block each time it is asked at `latest`. What it lacked comes with the next views, as
far as the JSON-RPCs bear that, so it is answered after some tries: a call of sixty contracts, put every ten seconds beside one
that bears 25 calls a second, was answered at the third and at six of nine, each after some eight seconds. Better read less in
one call; or ask at one block's number, with which what was fetched stays for as long as that block is proved.

A call that needs what is not here is refused even where the contract that asked would have gone on without it: its
answer would be another than the chain's.

The door is for programs on the same machine: 32 connections (one more is answered 503), a request of 1 MB at the most;
there is no password. What a web page in a browser asks is answered 415: it is known by its `Origin`, and one that sends
JSON (which a browser asks leave for first) is answered only at an address or `localhost`, not at a name that leads
here.

**Two calls are run at a time**, whatever the number of processors: `eth_call`, `eth_estimateGas` and `shard_cost`. Each has 100
million gas at the most, and one that writes transient storage until they are gone takes 141 MB and 1.6 seconds (measured on
2026-12-24). Ten of these at once would be more than the whole service is given. The others wait for their turn, for as long as a request may take. What
is no call does not wait for them, and neither does the forecast. A call that ends by that bound, and not by a limit it named, is
refused with `-32005`: that says nothing of the call. One that names another chain (`chainId`) is refused, as nodes do.
`eth_estimateGas` looks among the limits that a transaction may have: on the OP Stack 16,777,216 at the most, as on Ethereum. Code
is as long as Ethereum's rules allow and no longer on the OP Stack and Arbitrum One; Robinhood Chain allows more, and how much is
not looked at. (Asked of the public nodes of seven chains on 2026-12-24.)

## The list (`--list FILE`, `--contract 0x..`)

One a line, and **the name says what it is**: `0xADDRESS=v3-A-B-FEE` is a Uniswap v3 pool (`-SPACING` after it where the fee
is none of 100, 500, 3000 and 10000), `0xADDRESS=pancake3-A-B-FEE` one of PancakeSwap's v3 (there the four are 100, 500, 2500
and 10000), and `v4:0xPOOLID=v4-A-B-FEE-SPACING` one inside Uniswap v4's PoolManager (`--manager`): A is token0 and B token1 as
`--tokens` names them, FEE in hundredths of a basis point. Of such a pool its own words are held, and every initialised tick
within `--window` (300) ticks of the price; as the price moves the window moves, and what it has left for two minutes is let go.
Of a v4 pool with hooks (`v4-A-B-FEE-kXXXXXXXX`) the spacing is not known, and its words alone are held; whoever knows it may
write it in that place (`v4-A-B-FEE-SPACING`), and is taken at his word. (But then `shard_pools` tells neither its tokens nor
its `price`, for its id does not prove them, and `shard_ifPrice` takes a price only as the pool has it. With `-kXXXXXXXX` they
are those that the name says, if `--tokens` has each of the two once.) A line with any other name, or none, is a contract like
any other: its account is held, and of its slots those that are asked for. (The log says at the start how many lines name no
pool, and which: the first five of them.)

`--tokens FILE` names tokens (symbol, decimals), as for `run`. Given: `data/pools-{arbitrum,robinhood,base}.txt`,
`data/tokens-{arbitrum,robinhood,base}.txt`.

The first view asks for 60 contracts of it at the most. What is too much for the JSON-RPC at once is taken in bit by bit,
half as many at a time and then more again, before anything the door asks for. Where one more is too much beside what is
held for the door, that yields; one that is too much beside the list alone is asked for again every 30 seconds. The ticks
around the pools' prices come in with the next views: 300 slots at first, then as many as come in a second and a half by how
long the last ones took, 1,500 at the most.

**Which JSON-RPC is asked.** One at a time: the one that would be the first to have a view, by how long after a block is
heard it proves that one, and how long it takes. None is asked twice within `--every` (but once more at once, after a
question that came to nothing for its block, if the one before it had not): so where blocks come sooner than that, those
that are about as quick take turns and share the load (two of them with `--every 500` give some three views a second in
all). One that would come later than the first one's next turn stands by: one question in 24 goes to it if it has the blocks
within a second (nobody else gives a view meanwhile: so the longer it takes the fewer of them), and one that is further
behind is looked at every 15 seconds. There is no switch that keeps one for bad days only. How it is with one is looked at,
not guessed: at the start, after a failure, and where it has not the blocks when it should, it is asked which of the last
ones it proves (up to nine calls of the smallest kind, the proof of an account that nobody has, beside the views, which do
not wait for that). One that proves none of those heard in the last ten seconds is asked for nothing else until it does,
even if there is no other: the log says so. One that proves only its newest block (reth does, where its proof window is left
at 0) is asked between the moment it has a block and the moment it has the next, and what the door asks for that is not held
comes with the next view. When a block has waited five seconds for a view, all are asked in turn, the quickest first.

**The newest block as such.** On Base a block is the newest for 200 ms, so a question that names one often comes too late to
a JSON-RPC that proves no other. On the OP Stack such a one is asked for its newest block, whichever that is: every proof, and
the header last, in one batch at `latest`. A proof begins with the root it leads to, so it says itself which block it is of,
and it is taken if the sequencer signed a block with that root. If a new block came in the middle of the answer, what was
proved of the older one is asked for once more, by the newer one's hash. So is what the first proofs show to be needed beside,
in most views on Base. That has to come while the block is the newest there still, so the first question is put when the
JSON-RPC has just got a block: when that is, its answers tell (which block it had, and when that one was heard here). If it is
too late all the same there is no view this time, and the next asks at once for all that this one was found to need. After two
in a row that came to nothing it has its turn no sooner than after any other question, and the other JSON-RPCs, if there are any,
have theirs before it. And then the question may have been more than can be proved in a block's time: the next is without anything
new, and of that half as much is asked for at once from then on. From the fourth in a row on, where there was nothing new in it,
half of what is held for the door is let go; the room for it comes back by one doubling in ten seconds. (Two in a row are chance: on
Base that is so once in eight seconds.)

The JSON-RPC may have a block before the gossip brings it here. Then the rest is asked for all the same, by the header that came
with the first proofs, and the sequencer's word of that block is waited for at the end: until a later one is heard, or for a
second. A block that nobody told of is no view, for nothing says that the state proved is the chain's; after three of these in a
row that JSON-RPC is left alone for three seconds, each time twice as long, to a minute (one second to four if there is no other).
And while no block is heard at all it is asked for nothing.

This is no switch. It is learned of each JSON-RPC: one is asked so once it has said twice in a row that it has a block's state
no more (or once, of a block as young as those it had not yet), or was looked at and proved none of the last ones for that
reason; and by a block's hash again, after some seconds, when that gave nothing six times in a row, or as soon as it is seen to
prove older blocks too. `newest` in the status says of which it is so. (On Arbitrum's chains and with `--chain-id` nothing of
this is done: there no signature names the state's root.)

Behind one address may be several machines, and one of them late or ill. What one of them has not is asked for again where
the others had the rest; after a failure the next question goes over a new connection, to another of the name's addresses if
there is one; and one that has the blocks only every other time is asked for them later.

**What a JSON-RPC does not give.** An answer is taken contract by contract. One that is refused, or of which something is
said that is not so, is asked for twice more, if there is time; then the view is made without it. (So it is with one of
which alone it says three times in a row, or six where it is asked for its newest block, that it has no such block or its
state no more, "missing trie node": a damaged database.) The same JSON-RPC is asked for it again after five seconds, each
time twice as long, to two minutes, and the log names it; another, if there is one, is asked for it at once.

What is new does not cost the list two views in a row of one JSON-RPC. After a view that failed for anything but its block
the next one of that JSON-RPC is asked for with nothing new in it: no contract that the door wants, no slot that a price's
move brought into a window. (So it is after any that failed, if it asked for nothing but what is new.) A slot that a
JSON-RPC does not give is a matter of that contract and that JSON-RPC alone: it is asked for no new slot of that contract
for five seconds, each time twice as long, to two minutes, and the log says so. The other contracts' new slots come all
the same; and another JSON-RPC is asked for these, if one gives all of the list that is held, even if it has the blocks
later (once in five seconds at the most, and more seldom the later it has them). Where there were many new slots, a
quarter of them is tried first. What the door wants, and what fails with nothing said of whose fault it was, is let go
after three failures in a row: it is fetched each time it is asked for. And what a view that failed had found to be
needed, the next asks for at once.

But a view comes whole from one JSON-RPC. So while one of the list is held that some JSON-RPC does not give, the views are
another's that does, even if it has the blocks later (up to five seconds). The views go on without that contract when a
block has waited five seconds for one, or, where nobody else gives views, when three in a row failed for it. It is held
again when the other is back, which is looked at every 15 seconds. What only the door asked for is not held where one
JSON-RPC refuses it, but fetched from another each time it is asked for.

## The other switches

| switch | |
|---|---|
| `--chain NAME` | the chain, if it is one whose signed blocks are heard: `arbitrum` (Arbitrum One), `robinhood`, `base`, `optimism` (OP Mainnet), `unichain`, `ink` or `world` (World Chain); its number does as well (`8453`). Anything else ends the program: for other chains there is `--chain-id` |
| `--far URL` (several) | the JSON-RPCs asked for proofs. They must answer `eth_getProof` for a block named by its hash (on the OP Stack for their newest one is enough). None named: the chain's own public one, alone, which on Robinhood and Base bears the fewest calls of all that were tried (Base's 25 a second, Robinhood's at times under 10; with that one alone 81 views came in 150 s, 0.9 s old, the whole list after 50 s): name others. One that is another chain's is named in the log, and nothing of what it says is taken; if all of them are, or where nobody signs the blocks (`--chain-id`), the program ends, as it does if the same one is named twice |
| `--every MS` (500) | the shortest time between two views asked of one of them. The forecast asks up to 64 calls a second of each beside them (a busy list wants some 40 in all); one that said "less often" is asked nothing for it for 15 seconds, then half as many, and all of them again after some minutes (`--no-ahead`: none). 0 with a node of one's own and no public one beside it: the forecast may then ask 1,600 a second of each |
| `--idle MS` (0) | wait this long for the next proof while no transaction heard may have reached what is held: far fewer questions for a quiet list. Only where transactions are heard and run: not with `--chain-id` or `--no-ahead` |
| `--ethereum URL` | an Ethereum JSON-RPC: asked at the start and every five minutes whether the signing key is still the chain's. If not, the program ends (exit 2) where that is so at the start, and later nothing more is taken until the answer is yes again. No answer at the start ends it too; later that changes nothing, and it is asked again in a minute. Its word is taken: name one that proves what it says (`evm-shard run`, holding the contract named below) -- or add `--attested` |
| `--attested` | with `--ethereum`: that JSON-RPC, any at all, is asked for a PROOF, which is held to a block that two thirds of Ethereum's sync committee signed. What is trusted is then one root: `--trust 0xROOT`, `--trust-file FILE` (kept fresh by the program, and taken before `--trust` unless it is older than two weeks), or what four of five public servers call final (`docs/attest.md`; `--beacon URL` for other beacon nodes) |
| `--ladder` | with `--chain` and `--ethereum`: every five minutes that JSON-RPC is asked which of the chain's blocks is asserted on Ethereum, and which confirmed; with `--attested` too nobody's word is taken for it: "The ladder" |
| `--events URL` (several) | with `--ladder`, on Arbitrum One and Robinhood: who is asked for the events of Ethereum's that the `--ethereum` one does not give (not named: two public JSON-RPCs that gave them on 2026-12-24) |
| `--ring PATH`, `--status FILE` | every change on a ring, and how the node stands as a line of JSON: below |
| `--whole 0xADDRESS` or `v4:0xPOOLID` (several), `--whole-most N` (300,000) | every slot of these contracts, every tick of these v4 pools, beside the slots that are followed; a contract with more slots than N is not taken: "Contracts held whole" |
| `--no-receipts` | on Base alone: all that is held is asked for with each view, and not only what a block is known to have touched, by its header and its receipts: "Asked only where something moved" |
| `--no-ahead`, `--near N` (40) | no forecast; how many contracts beside the list's are followed by running, for the forecast's sake |
| `--explain FILE` | a line for every forecast that was not right: what was said, what is, how each transaction went |
| `--chain-id N --far URL ..` | any other chain: the newest block is then the newest that more than `--agree N` of the JSON-RPCs name by the same hash (1 where several are named, else 0). As many as must agree are asked every `--poll` (500 ms), all at once and none waiting for another; the rest every eighth time, or each time while a block that one of them named waits for more than a second. Nobody's signature is checked, and no transactions are heard: `pending` is `latest` (but `eth_getTransactionCount` counts there what went from here), `shard_tx` finds nothing, sending needs `--send-to`. One of Arbitrum's kind is known by its ArbSys and run as one: as many must say the same of that at the start, or the program ends. `latest` goes back to a lower block where as many as must agree say so with their last word (the chain was put back; or, with `--agree 0`, one JSON-RPC had said one that nobody has): ten to twenty seconds later. Those that are only behind put nothing back, however many they are, as long as one that has the block goes on from it. Where blocks come faster than `--poll`, or one of the JSON-RPCs is some blocks behind the others, a kept block asked for by its NUMBER may be of a branch given up since: compare its hash, or ask at `latest` |
| `--send-to URL` (several), `--warm N` (2) | where transactions go, instead of the chain's own sequencer; how many connections to each stand ready for them while somebody sends (0: none ever, one is made for each transaction; 8 at the most; only with `--rpc`): "Sending" |
| `--feed URL`, `--want N` (8), `--lag MS` (500), `--ring-mb N` (16), `--seconds N` | another relay of the sequencer's feed; how many peers of a gossip to keep (1 to 32); how long after a block is heard a JSON-RPC is taken to have it before it was looked at; the ring's size; the time to run |
| `--listen 0.0.0.0:PORT`, `--at IP` | the OP Stack's chains alone: others may call this node at that port (UDP and TCP), and the address they reach it at, if it is not to be found out: the next section |

A switch that is none of these ends the program, and so does one that could do nothing beside the others (`--attested` or
`--ladder` without `--ethereum`, `--send-to` without `--rpc`, `--archive` where no sequencer has a feed): what somebody counts on is
not passed over in silence. (Not each is looked at so: `--ring-mb` without `--ring`, say, and `--near` and `--explain` with
`--no-ahead` or `--chain-id` are of no use, and nothing says so. `--idle` is of none there either, and the log says it.)

## Contracts held whole (`--whole 0xADDRESS`)

Of a contract a view holds the slots that are followed. Of one that `--whole` names (once for each; one of the list, or one more)
the node holds every slot there is, in a copy beside the views. That answers what a window of ticks cannot:

* **a swap of any size**: `eth_call` finds every tick that it comes to, and nothing is fetched for it;
* **`shard_pool`**: a v3 pool with the ticks in use as far from its price as is asked for, and what moving that by 1, 5, 25 and
  100 bp takes. It is the JSON that `run`'s door gives (`docs/interface.md`), made by the same function;
* **a slot that nobody named before**, and that a slot holds nothing: this is known then, and not asked for.

And one number says whether all of it is right: its storage root.

**How it is taken.** Once there is a view, for the views come first. A question with 64 keys from all over the contract's trie
tells about how many slots it has. One with more than `--whole-most` (300,000) is left at that, for some hundred kilobytes, and
the log and `shard_whole` say so. (The PoolManager that `--manager` names is refused at the start.) The rest comes in pages of
4,000 slots, from whichever JSON-RPC knows `debug_storageRangeAt`. A page brings no proof and needs none: with its slots the trie
comes to the hashes that are proved further up, or it does not, and then it is seen where. Few JSON-RPCs know the method: dRPC's
free ones did on 2026-12-25, for Arbitrum One and for Robinhood; for Base nobody was found. (Do not count on it: dRPC
[wrote in 2025](https://blog.drpc.org/upcoming-changes-to-drpcs-free-plan-effective-june-1-2025/) that `debug` methods are switched
off for whoever does not pay. On the day that they are, proofs take their place.) While the one that knows it rests, for
it said "less often", the others wait. (For one that was not asked for a page yet, and may be one that has none, they wait through
its first rest, 15 seconds, and no longer.) Only where nobody knows it, or that one wants its rest for longer than half a minute,
the slots come by proofs. These are ten to thirty times the bytes, and minutes instead of seconds; and some places stay open,
because no slot's number is found whose hash leads there. What lies in these is told as not known. (Who does not pack away what
proofs have in common is asked for them only while nobody can be who does. And the numbers are looked for by one thread of the lowest
priority: for each place with two thirds of a processor for five to eight minutes, then with a quarter of one, and for none longer than
an hour or so. For two contracts with some 300 such places each it had hurried enough after 435 seconds of a processor's time. But where
others want the processors too it takes a twentieth of one, and the last places may take hours: a low priority counts only among the
threads of one service, and beside other services this one had as much of a busy machine as the thread that makes the views.)

Three contracts are taken at a time, however many are named; the others wait for their turn. What all of them together may take of
the memory is told at the start: each as many slots as `--whole-most` allows, of 290 bytes. Nothing else holds them to less.

**How it is kept.** Each view proves the contract's account, and that has the storage root. What the forecast says that the
blocks since the last view wrote, and what the view itself proved, is put into the copy. If its root is the account's then, every
slot of it is proved at the view's block, and nobody was asked for that. If not, the hashes in the trie show where the two part,
and just these places are asked for: a walk of a few questions, two seconds after the last one at the soonest. It is the same
after the chain turned, or a feed was silent for a while: what differs is found by its hash, and nothing has to be put back first.

A walk may wait, and `shard_whole` says for what (`last`, with the `walks`). It matters the least of all that the JSON-RPCs are asked
for: while each of them is left alone, for it said "less often", nobody is asked. (Else a quarter of the calls that one bears is for
the takes and walks, even if the forecast wants all of them.) Where much lacks, it waits for who gives pages, as the first take
does. And a slot whose key parts from another's only after the fifth nibble (9 of 100 do in a contract of 100,000 slots, 17 in one of
200,000) is asked for by a number that leads there, if the pool's layout does not name it: that is looked for by hashing, some
seconds of one processor, or a page of just that place shows it.

Some contracts are never whole: in every block something changes that nobody foresees, and whenever such a one is looked at
something is open. (Where no transactions are run, with `--chain-id` or `--no-ahead`, that is each one that every block writes to.)
It is held all the same, and all that is not open is told. But a walk ends after eight answers then, and each such walk comes twice as
long after the last one as that did, a minute at the most; what is open meanwhile is fetched when somebody asks for it. `shard_whole`
says `open` of it, and `whole_at` stays where it was. Nor do the walks of one contract bring more than 50 kB a second over time, which
is 4 GB a day, whether they leave something open or not: where each is large the next one comes the later. (20 MB may come at once,
for much may have changed while a feed was silent.)

**What is told is of one block.** What a view has is told as the view has it. The copy tells a slot only as what it is after the
very block that is asked about, by that block's hash: the one that it stands at, or one of the last `--keep` before that. Where
something may have changed (the slot shares a place in the trie with one that did, and that place is not walked yet) the copy says
nothing, and the slot is fetched with its proof, as of any other contract. So an older value is never told as the newest one.
`shard_pool` names its block: the newest view's; or, if something that it reads is open there, that of a view heard five seconds
before it at the most; and if there is none, what lacks is fetched. To find a pool's ticks it must be known how far apart they are.
Where neither the fee nor the name says that of a v3 pool, its own code is run for it (`tickSpacing()`, proved like all code
here); one that does not say it either is refused, and not told as a pool without ticks.

What a call reads of such a contract is not followed slot by slot afterwards: it is held anyway. The ring, `shard_held` and
`shard_slots` tell of the slots that are followed, as before, and not of all.

**A v4 pool** is no contract, but some slots of the PoolManager. With `--whole v4:0xPOOLID` (one of the list, or one more with its
name after it, `v4:0xPOOLID=v4-A-B-FEE-SPACING`; and with `--manager`) the views themselves hold all of its bitmap and every tick
in use, however far from the price: that is all that a swap reads and `shard_pool` tells. They are held and proved as the slots
around the price are. (The pool's positions are not among them.) Its line in the list must say how far apart the ticks are
(`v4-A-B-FEE-SPACING`): with `-kXXXXXXXX` there the program ends and says so. The bitmap has 694 words where the ticks are 10
apart, and 6,932 where they are 1 apart; what that costs is below. On Base, where only what a block touched is asked for, such a
pool is held so while its logs are known: until a few blocks have come with their receipts, and again when nobody gives these any
more or something of it changed without a log, it goes by its window like every other pool (each block that touched it would cost
all of its slots), and is told as one that `waits`. It does so, too, when no view has come for two seconds and a question would be
for more than 300 of its slots far from the price: then it is for the window alone (and for what the door was asked for of late),
so that the answer comes in time. The ring says GONE of the others. Once no view was late for ten seconds the next ones bring them
back, some with each.

`shard_whole` tells how each stands, and the status the same in short. `is`: `taking`, `whole`, `open` (something is to be
walked) or `too large`; its `slots`; the `block` that the copy stands at, how many places are `open` there, and the last block
at which none was (`whole_at`). Of the `views` since it was taken: how many found its root unchanged (`same`), closed with what
was known to be written (`alone`) or with the nodes that the view had besides (`shown`), left something `open`, or came when the
copy was a block ahead (`later`); and how long they waited for it (`ms`, `ms_most`). What the `walks` cost, and what the first
take did (`taken`): requests, bytes that came (`received`), time; in `shard_whole` more of that. (A first take that was broken
off after two minutes, for others waited, is counted among the walks.) Of a v4 pool: how many of its `slots` are here, and how
many more it `lacks`, at the newest view; `is` of it is `whole`, `taking` or `waits` (above).

**What it costs**, measured on 2026-12-25 on a machine of two small processors, beside the views and out of the same free
JSON-RPCs, dRPC's among them:

| contract | slots | taken in | questions | received |
|---|---|---|---|---|
| Robinhood, three at once: WETH/USDG 0.01% | 97,751 | 19.5 s | 20 | 11.3 MB |
| WETH/USDG 0.05% | 43,301 | 20.2 s | 11 | 4.7 MB |
| WETH/NVDA 0.05% | 40,915 | 12.7 s | 12 | 3.8 MB |
| Arbitrum One, three at once: WBTC/WETH 0.05% | 196,722 | 15.9 s | 36 | 12.8 MB |
| WBTC/USDC 0.05% | 103,648 | 22.9 s | 19 | 7.1 MB |
| WBTC/USDT 0.05% | 96,916 | 12.5 s | 19 | 6.9 MB |
| Arbitrum One: WBTC/USDT 0.3% | 7,650 | 0.7 s | 5 | 0.5 MB |
| WETH/USDC 0.05%, with `--whole-most 1000000` | 585,219 | 94 s | 113 | 43 MB |

(To the last dRPC said "less often" three times. By an earlier build, whose others did not wait for it, 284 s and 120 MB.)

How long it takes is for the one to say who gives the pages. Of ten starts of that day with three pools each seven had all of them
after 20 to 32 s; the other three, before which the same JSON-RPCs had been asked for some minutes from the same address, after 86 to
112 s, for dRPC wanted its rest. The bytes were the same each time: 19 to 20 MB on Robinhood, 27 on Arbitrum One.

* **By proofs alone**, where nobody gives pages, each contract with nothing beside it (2026-12-24): on Robinhood 40,915 slots in
  45 s and 11.6 MB, 5 places left open, and 97,706 in 94 s and 34 MB, 26 open; on Arbitrum One, whose JSON-RPCs compress less,
  96,845 in 129 s and 183 MB, 32 open; on Base 75,349 in 44 s and 30 MB, 89 open.
* **Memory**: 290 bytes a slot, 29 MB for 100,000. The whole process, with what else it holds, had 115 to 131 MB after three to five
  minutes with the three pools of Robinhood (182,000 slots), 166 to 217 MB after five to seven with the three of Arbitrum One
  (397,000) and a v4 pool, and 171 MB after three with WETH/USDC.
* **To go with the blocks costs next to nothing.** With the three pools of each, in 15 minutes on Robinhood and 28 on Arbitrum One,
  views found a root changed and had with what the forecast and they themselves knew all of it 683 and 372 times: nobody was asked for
  anything. Else a walk brought what lacked, mostly within a few seconds: 6 of these on Robinhood, 16 questions and 0.2 MB in all, and
  15 on Arbitrum One, 26 questions and 1.0 MB. (Twice a copy stood open for a minute. The build of then left the walks nothing for as
  long as the forecast wanted all that the JSON-RPCs bear.) A view waits for a copy 0.01 to 0.5 ms in the mean and 35 at the most, and
  up to 144 while a contract is being taken or just was.
* **A v4 pool costs more**: all its slots are proved with the views, and each view that is kept has a table of its own of them.
  SPY/USDG on Robinhood, whose ticks are 1 apart: 7,104 slots for 56 ticks in use, 2.7 MB a view, which is 170 MB for 64 of them; 1.9
  rounds a view instead of 1.4, and views 284 ms old in the median instead of 175. (`--keep 16` makes the memory a quarter.)
  ETH/USDC on Arbitrum One, whose ticks are 10 apart: 3,776 slots for 1,026 ticks, which is no burden.

**Held against public JSON-RPCs** at the same blocks, on both chains (2026-12-25, 105 comparisons in 47 minutes): 35,631 slots,
those taken at random as well as the words of the bitmap and the ticks around the price, were the same, and none was another.
`shard_pool` told the ticks that are marked there and no others (167 to 727 a pool). What it says that moving the price by 1, 5, 25
and 100 bp takes, paid into the pool by the pool's own code (Uniswap's QuoterV2, run here and there), moved it by that to within
0.00002 bp. Swaps five times as large as the largest of these crossed up to 157 ticks: in 2 to 30 ms here, and with the same
outcome there.

**It is kept in no file.** After a restart it is taken again, which is seconds where somebody gives pages. A file would spare most
of that after some minutes away, and after a day little: what changes would be another by then.

## Asked only where something moved (Base)

On Base five blocks come in a second, and most of them (81 to 98 in a hundred, on 2026-12-24) touch no pool of a list like
`data/pools-base.txt`. To prove each of them is to ask for the same words again and again. But it can be known what a block
touched before anybody is asked for a proof, and then that alone is asked for. (`--no-receipts` turns this off: all that is held
is asked for with each view, as on the other chains.)

1. **The block itself says most of it.** The sequencer signs the whole block, so its header can be made again here (it has to
   hash to the block's hash). The header has the bloom of all that was logged in the block. Whatever is done to a v3 pool is
   logged under the pool's address, and to a v4 pool under its id. If the bloom lacks these, the pool is as it was, and nobody
   had to be asked.
2. **The receipts say the rest.** A bloom may have a pool by chance, and it does not say what was done. So of a block whose
   bloom has a pool of the list the receipts are fetched from Base's own nodes, which give them to strangers: five sessions with
   nodes of its execution network, found by that network's discovery. The two that are the soonest are asked, and what they give
   has to hash to the root of the receipts in the header. A swap's log says the price, the tick and the liquidity after it, and
   so which words it wrote.
3. **The view of a block that touched nothing** is the one before it under the next header. It is made at once, and nobody is
   asked. For any other block the question is for what was touched alone: the words of one pool that a swap wrote, and not every
   word of every pool. (Where a pool logged so much in one block that this would be more than a thousand words, it is asked for by
   what is held of it.) A block whose receipts are on their way is waited for as long as they usually take (300 ms after it was
   heard at the most). If nobody gave them within 2.5 seconds, they are asked for again of every session, at once and as often as
   a view stands behind that block, and waited for in the same way: all that it may have touched can be thousands of slots. (Where
   more than five such blocks lie before the one that is asked for, only the one right after the view is, if it is one of them:
   the others would not all come in the time there is, and those of newer blocks would wait behind them.)
4. **Nothing is taken for granted for long.** What is known to be as it was is proved again all the same, a few with each question:
   each contract within a minute or two, each slot in v4's manager within five to ten (of more than 600 two a second), while a
   JSON-RPC answers. If a word is found to have changed though no log said so, the program's log names the pool, the status counts
   it (`unsaid`), and that pool is asked for with every view from then on.

So most views need nobody, and the few questions there are come in twos and threes: one swap follows another. A JSON-RPC that was
asked for little of late is asked for a few of them 100 ms apart. All together none is asked more often than `--every` says.

What this rests on, beside the signature, is that a pool logs whatever it writes. That is a matter of its code, which nobody
can change and which is proved like all else. So a pool is known by its logs only if its code is, byte for byte, Uniswap's v3
pool, PancakeSwap's, or Uniswap's v4 manager (but for what was put into it when it was made: its tokens, its fee, its own
address). The log of the program says how many contracts of the list have another code. They are asked for with every view,
and so is everything of which nothing is known by logs: a contract of the list that is no pool (a token, say), and whatever
the door asked for, as long as it is held (`--forget`, 60 seconds here). **One of these is enough for every view to cost a
question**, if a smaller one than without all this; and the view that lets go of it costs one more, for a single account. (A
contract that has no way to write to its storage costs none: Multicall3 has none, nor have v4's StateView and Quoter; v3's
QuoterV2 has, and the tokens that it moves are read as well. Nor does the address of noughts, from which a call comes that names no
sender; a sender who is named does, for he may send something at any time.) The hooks of a v4 pool may set its fee,
which stands in its first word, and no log says so: that word is asked for each time of every pool whose id does not show that it
has none, whatever fee and spacing the list's name for it says.

**At the door:**

* `shard_pools` and `shard_held` say `proved`: the block at which a pool, or a contract, was proved the last time. Since then it is
  known to be as it was. (A contract's `storageRoot` is the one it had when somebody was last asked for it.)
* `shard_pools` at `pending`, where nothing is run ahead, says how each pool is as soon as the receipts of a block that touched it
  are here, long before a proof is: as the last swap left it, and with what was put into it or taken out of it since. `swapped` is
  that swap's block, `modified` the last one in which liquidity was put in or taken out, `logs.block` the last block of which all
  is known. That is what the pool logged in blocks that the sequencer signed, and no proof of its state; and it is only the price,
  the tick and the liquidity in range: the counters of fees are the last view's. And it is `shard_pools` alone: `eth_call`,
  `eth_getStorageAt` and `shard_pool` know nothing of these logs, and `pending` is `latest` for them where nothing is run ahead.
* `eth_getLogs` is answered from the same receipts where they say all that is asked for: what the list's pools logged, one block
  or many, as far back as the blocks are remembered (the last 1,024 that were heard: three minutes and a half) and their
  receipts are kept (those of the last 256 blocks that may have touched a pool). None can be missing, for the root in the header
  is that of all receipts. With a `blockHash` it is that very block, and not another that the chain has at its height by now;
  but a hash is known here only while a view of that block is kept (`--keep`: about a minute if nothing else is said). An older
  block, or one that was passed over, is asked for by its number: by its hash the question goes on to `--pass`. If one of the
  blocks lacks its receipts (nobody gave them; it was heard before there was a session; all that are kept had more than 48 MB
  together, and it was among the oldest), the question goes on to `--pass`, and nothing in the answer says that it is unproved:
  whoever wants only what is proved starts the node without `--pass`, and is refused then (`-32601`). Such a block's are asked
  for again after 5 seconds, after 20 more, and after another 60; and at once if the next view stands behind it.
* `eth_getBalance` of a contract that nobody was asked for in the newest view is fetched each time: money can be sent to a contract
  without a word.

**Blocks that the gossip did not bring** are asked for from the same nodes, by the hash that the block after them names: five times
within a second and a half, each time another node, and once more after 5, after 20 and after 60 seconds. What such a block did is not
known without it: so it is waited for for 200 ms, and only then all that is held is asked for.

**What those nodes can cost.** They are strangers whom the discovery names, and anybody can have himself named there. So each has
four seconds for its first word and eight until the greeting is over. A message of its has 4 MB at the most, packed and unpacked,
and so have all those together that a block's receipts come in. As many receipts are taken as the block has transactions, which
the sequencer signed, and a block's body is asked only of a node that gave the header with the right hash. A node that is late has
one block after the other waiting for it: those whose 2.5 seconds are over when it is their turn are passed over. (One that is
asked for again has 2.5 seconds anew.) (Whoever pays for the gas can make a block's receipts longer than 4 MB. Such an answer is
read past, and the node is left for it only if another gives receipts that are not so long. What the block did is then asked of
the JSON-RPCs, like that of any block whose receipts nobody gives. The blocks themselves can be filled as well: of the last
thousand the transactions are kept as long as all of them have no more than 48 MB, and of the older ones only what else is known
of them. `eth_getBlockByNumber` says `transactionsWhole` `false` of such a one. `shard_tips` counts it among its `blocks` and
knows nothing of what was in it; `first.blocks` says of how many it does. And while the newest view is older than it, which is a
dozen such blocks or more, the count at `pending` does not know what was in it either.) A node may send 8 MB that nobody asked
for, and 128 KB more each second (they tell each other of transactions); beyond that it is left. (Looked at every ten seconds in
two trials of ten minutes on Base, 2026-12-25, none had sent more than 0.06 MB unasked.) One whose session ended rests for five
minutes, twice as long each time that it did not last. Only while there is no session at all, and blocks are heard, nobody rests
longer than a tenth of the time since there was one: not less than half a minute, a quarter of an hour at the most. The discovery
is walked a minute after the last time while sessions lack, and twice as late each time that it finds fewer than ten new nodes, up
to half an hour; and while no blocks are heard not at all.

**A pool held whole** (`--whole`, the section before this) goes with these views in the same way. A block that did not touch it costs
nothing. Of one that did, the question names every slot that the pool's logs say was written, near the price or far from it, a
position's and the oracle's too, and what is proved of these for the view closes the copy as well. So the copy has no question of its
own, but after a block whose receipts nobody gave, after a silence, and where a log does not say which slots it means (somebody had
the pool keep more of the oracle's words): there a walk finds them. `whole_at` is the last block at which all of it was proved, a
minute or two ago while a JSON-RPC answers; since then the pool is known to be as it was. (When the chain has turned it can be the
number of a block that is not the chain's any more, until all of it is proved again.) A contract that is no such pool costs every view a
question here, held whole or not; and so does a pool of which neither the list nor the switch says which one it is
(`--whole 0xADDRESS=v3-A-B-FEE`).

Nobody was found who gives pages for Base, so each comes by proofs alone. That is seconds to two minutes for nearly all of it, and
minutes more for the last few places, whose keys have to be found first (2026-12-25; the first with each of the three JSON-RPCs
alone, the others with all three and beside the views, the last two at the same time and within what the service is given):

| pool | slots | taken in | received |
|---|---|---|---|
| WETH/USDT 0.3% | 3,460 | 3 s but for 8 slots, 45 s with these | 1.1, 1.2 and 1.7 MB |
| noice/WETH 1% | 9,520 | 36 s | 3.8 MB |
| WETH/cbBTC 0.05% | 71,900 | a minute but for some 300 places; after 6 minutes 10 to 12 are open, after 9 minutes 9 | 29 to 33 MB in four trials, with the walks of ten minutes |
| USDC/cbBTC 0.05% | 116,900 | two minutes but for 300 to 500; after 6 minutes some 30, after 9 minutes 19 to 21 | 54 to 63 MB |

WETH/USDC 0.05% has some 412,000, more than are taken. How many bytes it is depends on who is asked: for the same 250 neighbouring
slots Blast sent 545 KB, mainnet.base.org 111 and PublicNode 92. So Blast is asked for a copy's proofs only while neither of the
others can be; before that was so the last two took 76 and 140 MB, and nearly all of them was there somewhat sooner: after 54 and 84
seconds. A v4 pool costs less here than on the other chains, for its slots are not asked for with each view: what the logs say was
written is proved at once, and of the others two a second, which is 36 to 72 minutes for the 4,300 of both pools of the list with
all their ticks.

**A start while the gossip is silent costs two to three times as much.** Twice on that afternoon hardly any blocks came in the first
minutes. Then the two large copies took 68 and 98 MB, and 99 and 209, in 107 to 141 seconds and in 170 to 180; most likely because
PublicNode, which proves its newest block alone, cannot be asked while that is not known, and Blast is. After nine minutes 27 and 64
places of the first were open still, and 203 and 233 of the second: more than in the table, whose trials gave the search for the last
places all of the processor that it could use, and not two thirds. How long it takes now until none is open was not measured.

Only after a silence of the gossip all of them are asked for at once: 15 MB; and again with each block that comes
until somebody has said what the missed ones touched. In a trial where blocks were missing again and again in the first 100 seconds
that came to 134 MB instead of 25 to 36. (A question for more than 4,000 slots goes in several parts at the same time, and all their
answers are held until the last is here. So a v4 pool with some 10,000 slots or more is better not held whole on Base, where a proof
in v4's manager is up to 7 KB long.)

In the last of these trials, ten minutes with `deploy/part-base.args` as it is on a machine of two small processors (2026-12-25, 10:31
UTC), the node had 199 MB of memory at the most. The search for numbers took 435 seconds of a processor, and all else 135. (That was all
there was for nine minutes, and the views stood still for it now and then. It leaves a third of the time to them since.) There was a
view of 2,697 of 3,054 blocks, 1,595 of them without a question; half were there 15 ms after the block, and some 200 ms later while the
door was asked for contracts of which no log tells. (Two and a half hours before it was 2,923 of 3,194, and half after 5 ms: 433 blocks
touched a pool then, and now 791.) The questions for the views were 82 MB beside those for the copies. A view found one of the two
copies changed 405 times, and each time closed it with what it had asked for anyway. The walks, 53 with 72 requests and 5 MB, were for
the last places, whose numbers are found one after the other. All that was looked at was as another JSON-RPC proved it: 128,252 slots of
the views at 22 moments, 4,968 slots of the copies and of the v4 pools at 24, and 32 quotes by Uniswap's own quoter beside what
`shard_pool` says.

**Five days of it** (2026-12-25 13:02 to 12-30 09:31 UTC, with the list and the switches of `deploy/part-base.args` but no port, beside the
service, which was the release of before, without all this):

| | with it | without |
|---|---|---|
| blocks heard, and missing | 2,096,510, none | 2,283,628 in 5.3 days, 25 times some were |
| of them with a view of their own | 98 in a hundred | 40 |
| views without a question | 92 in a hundred | none |
| age of a view, the last 600 on the last morning: half, nine in ten, 99 in a hundred | 12, 91 and 254 ms | 217, 489 and 770 |
| from JSON-RPCs | 7.2 GB, 1.5 a day | 206 GB, 39 a day |
| memory | 205 MB, which it had after two hours | 118 to 157, 230 at the most |
| processor, over all of it | 22 in a hundred of one | 7 |

The receipts of 212,031 blocks were asked for, and all came: half within 22 ms, 99 in a hundred within 73, 3.4 GB, and none that did not
fit the header. What was known to be as it was was proved again 107,271 times, and never had anything changed that no log had said. At the
end 10,878 slots and eight accounts of the views were as mainnet.base.org gave them at the same block, and so were 691 slots of the four
pools held whole and the roots of all four. (The two large ones still had 5 and 7 places open, of 72,342 slots and 117,458: the hashes
of what is there are known, and its numbers are not. A walk had looked for them 1,267 times.)

**With hardly a processor.** In the night to 2026-12-31 the service, then of the release of 2026-12-30, had no new view for 12 to
59 seconds four times, each time while the programs on its machine together wanted more than all six processors. The receipts came
seconds late; so each question was for all that a block may have touched, 5,000 slots; and no JSON-RPC answered that in the time
there is. The release of 2026-12-31 asks for such receipts again at once, and does without what is far from the price while it is
late ("The view of a block that touched nothing", above; `--whole v4:`). The two were tried side by side that morning, with the
list and the switches of `deploy/part-base.args` but no port and one of the two large copies, each with 0.15 of a processor for
four minutes, their doors asked twice a second:

| | release of 2026-12-30 | release of 2026-12-31 |
|---|---|---|
| behind the newest block: half of the looks, nine in ten, the most | 0.2 to 0.4, 3.4 to 17.4 and 24.4 s | 0, 0.2 to 0.4 and 1.6 s |
| more than 3 s behind | in 24 of a hundred looks, for 36 s at a stretch | never |
| of a processor, right after with a whole one each | 17 in a hundred | 13 |
| views, and blocks passed over, in the nine and a half minutes since their start | 1,049 and 1,765 | 2,482 and 346 |

(Where half and nine in ten are given twice it is for each two minutes. The search for the last places of the large copy takes a
third of what the new one uses, and has a twentieth of a processor at the most where others wait for one.)

## Called by others (`--listen 0.0.0.0:PORT`)

Most peers of an OP Stack chain have no place for a stranger who calls. But they call others themselves, whom they find by
the discovery. On a machine with a port that the world can reach, `--listen` lets them: this node's record in the discovery
then names the chain, the machine's address and the port (1024 or above; UDP for the discovery, TCP for the gossip), and one
who calls and brings signed blocks is a session as good as one that was won. Without the switch no port is opened.

* **The address** is what others see. Nodes of the discovery are pinged, and their answer says where the ping came from: three
  must say it, and more than half of them the same. They are asked again every ten minutes. `--at IP` says it instead. (IPv4
  alone. Where something translates between this machine and the world, the same port there has to lead here.)
* **What a stranger can cost** is bounded, for it is he who chooses when and how often he comes. There are 16 callers at once,
  two of one address, and 120 calls let in in a minute; the handshake may take ten seconds. He is left when he has brought no
  block of the present for 20 seconds, at the fourth message that is not the sequencer's, and when he has sent 4 MB more than
  three times what all blocks weighed since he came (of which he can save up 16 MB). A message of his has 2 MB at the most,
  packed and unpacked, and one of a topic that is not the chain's blocks' is passed over. After a call that came to nothing his
  address rests for a minute, each time twice as long, to an hour. (Only for ten seconds if he hung up at once: then he is full
  himself, and may have a place the next time. After five of these in a row that rest doubles too, to 160 seconds.)
* **To bring blocks** is to bring one of the last 20 seconds that he was not given here. To say again what he was given is
  nothing, and to say that he has what he was told of is nothing either. So that the others can show what they have, one block
  every four seconds is given, or told of, a second later than the rest: whoever has the blocks from elsewhere brings that one
  meanwhile. (Of 4,213 blocks that a second peer brought within ten minutes on 2026-12-24 all but four came within a tenth of a
  second of the first.) And a block is one block, however often it was sent: one signature can be written in four ways and go
  under several topics, each time as a message with another id. It weighs once, and only the form that the network uses is
  passed on. (Who passes on what he has from others only to hold a place here is a peer like any.)
* **The discovery** reads 50 packets a second of one address, and 2,000 of all; beside these the answers of whomever this node
  asked itself. Of a flood it looks at 20,000 packets a second and leaves the rest to the system, which drops them for less. It
  sends ten challenges a second to one address, checks no more handshakes in a second after ten wrong ones of one address or 500
  of all, names others' records for 8 KB a second to one address and 64 KB to all, and knows two nodes of one address. No answer
  goes to anybody who has not shown that he reads what is sent to his address, but for the challenge, which is no longer than
  what it answers.
* **Whom this node calls** is what records name, and anybody can write a record. So nothing is dialled but public addresses at
  ports from 1024 on, never this machine's own; two at one address at once. A search takes four of the chain's nodes from one
  answer at the most, and two of one address: a node that names only its friends does not decide what is found. While no blocks
  are heard, each address is called again after a tenth of the time since the last one, but not before half a minute, and after
  a quarter of an hour at the latest: a chain that stands still for a day is no reason to knock at 200 doors twice a minute.
  (Where twenty calls in a row reach nobody at all it is this machine's own line that is down: then it is half a minute, and the
  time is counted from when the line was back.) Up to half of the `--want` sessions stay open meanwhile, if their peers brought
  blocks before.
* **If another program has the port** the node says so loudly and goes on without being called: blocks are heard, the views come,
  and the port is tried again every minute. The status says why meanwhile (`shut`).
* **Who calls does not decide what is heard.** Strangers who use up all the places and all of a minute's calls keep other
  callers out, and nothing else. Three sessions are always of this node's own choosing (all, if fewer are wanted), however many
  call. Nobody more is dialled once there are `--want` sessions and three of its own among them. A
  peer that has this node in its mesh sends it every block whole and at once: with callers it is in the mesh only while there
  are fewer than `--want` such peers, with those of its own choosing always.
* **What is given back**, with `--listen` and without. Of such places a peer has few, and something is owed for one. So this
  node passes on what it has checked to be the sequencer's and of the present, and nothing else. A peer that asked for that
  (gossipsub's GRAFT) gets each block at once; the others are told once a second which there are that they have not shown to
  have, and get those they ask for. All together that is 1 MB a second at the most. (Nobody insists on it: by their sources
  neither op-node nor Base's client counts what a peer delivers unless its owner switched that on. What they do count is a
  block told of and then not given, and more than ten peers of one address.)
* **Tried** on 2026-12-25 on a machine with two processors: eight minutes of Base with `--listen`, and a program of our own that
  called it on the machine itself, each time from another address, in every bad way that we could think of. Of 51,000 calls 638
  were let in. Some said nothing, or a byte each half second, or random bytes, or half a handshake; others made a right one and
  sent without end what was too large, unsigned, of other topics or blown up, thousands of pings, questions and ids, or what they
  were given. The discovery had 800,000 packets at 20,000 a second and 11 million at 365,000. The views came as often as before
  (1.2 to 1.3 a second, 493 ms old in the median), and none of 2,495 blocks was missing. Memory: 73 MB at the most. Threads: 33.
  Of one processor 83% in the worst five seconds and 17% in the mean while the loud ones were let in, 5% under the silent, 9 to
  11% under the packets, 4% when left alone. (All from one machine, and for minutes. Whoever has a faster line than this machine
  can fill it, and nothing here helps against that.)

## The ring and the status

The ring's records are those of `run` (`docs/interface.md`), read by the same rules, with these differences:

* **What is held changes here.** A slot is on the ring from the first block that says it (one newly held is said with
  its value, changed or not); what the door answered before that is true of its own block and is not followed. A slot
  let go is said with a record of its own, GONE (39): `number u64 | address [20] | key [32]`; a contract let go with
  HELD, of 0 slots. A reader forgets both, and asks the door if it wants them again.
* START says block 0: nothing was held before it, and names the contracts of the list that the first view has. The listing
  of every pool (POOL, bit 8) comes once, with the first block that finds the words of all of them held, some views later;
  a pool whose contract one JSON-RPC refused three times is not waited for (it is told when it comes).
* No CODE records; the door has `shard_pool` only for what `--whole` names, and no `shard_attested`.
* On Base nearly every block has its BLOCK record, most of them with `changed` 0 and no other record before it: the block
  touched no slot that is held. An account's own ETH and its storage root are told when they are proved, a minute or two after they
  changed (those of v4's manager change with nearly every block).

The status (`--status FILE`, `shard_status`) beside what its names say: `old_s` is how old the newest proved block is by its
own time, in seconds (the one number that tells whether `latest` is the present: `behind`, the blocks heard and not proved
yet, stays small where nothing is heard any more, and `heard_ms_ago` where only the proofs are missing); `age_ms` and
`apart_ms` are of the last 600 views, the other counts of all; `feed.gaps` counts what did not come between the first and the
newest that were heard (the feed's messages, a gossip's blocks): their transactions are not known here, what they changed
is, by the next proof. `feed.late` counts what did not come in its turn and came later: by the other feed or from the archive; on
the OP Stack by the gossip itself, and on Base also from a node of its execution network (not with `--no-receipts`).
`feeds` says of each feed whether it is connected (`up`), how many messages it `told`, how many of these were not known (`first`), and
how long after whoever was first it said them (`behind_ms`: the median of the last two hundred; null: not so many yet). The first feed's
is 0 and the second's some 460 on Robinhood and 740 on Arbitrum One: where that is near 0 too, the first one is late, or not
connected (`up`).
`feed.untimely` counts blocks signed by the right key and of another time, `feed.off_s` how far the
last one was off (after a break: those that were missed; many of them, and nothing else heard: this machine's clock is
wrong, or the relay is behind); `feed.odd` blocks whose message is signed and not written as the sequencer writes one (the
block is taken, its transactions are not); `feed.turned` numbers signed twice. With `--chain-id`, `feed.not_theirs` counts
how often two of the JSON-RPCs named different blocks at one height, `feed.not_read` how often one named none. `signer` is
what `--ethereum` last said of the key and how long ago; `far` each JSON-RPC (`names`: with `--chain-id`, the newest block
it named; `late`: how often it did not have a block yet, `too_old`: how often no more its state, `slower` and `failed`: how
often it said "less often" to the views, or nothing of use, `ahead_most`: how many calls a second the forecast may ask of it
now: fewer than 64 where it was told "less often"; `newest`: whether it is asked for whichever block is its newest, how often
it was, how often all of the answer was of one block, and how often of one that nobody had told of here), `aside` what was
asked of them for the door and the forecast. `started` is when this process began (seconds since 1970): it remembers what it sent since
then. `send` says
of each address that transactions go to how many connections stand `ready`, how many were `made`, found to be `over` and `used`,
how long one may stand (`lasts_s`), and for how long yet they are kept if nobody asks for more (`wanted_s`; 0: nobody sends).
`gossip`, on the OP Stack: the `sessions` whose peers bring blocks and how many of these are `callers`; where others reach this
node (`at`; null: not known, or no `--listen`); `shut`, only while the port of `--listen` is another program's: why nobody can call;
how many calls were let in (`called`), how many `turned_away`, and how many of
the callers `stayed` to bring a block; the bytes `received`; the ids `announced` by peers, how many of them were `known` already
and how many `asked` for; and the blocks `given` to peers with their bytes (`given_bytes`). `ladder`, only with `--ladder`: number
and age of the newest asserted block and of the last confirmed one, whether the first is in the chain that is signed, whether
anybody disputes it, and how long ago the last look was over that found out all of this. `receipts`, on Base: of so many
`blocks` heard so many were `clear` (by the bloom alone no pool of the list was touched), in so many the bloom had one
`by_chance`, and so many `touched` one; `carried`: views made without a question (they are among `views` and in `age_ms`;
`rounds`, `slots_first` and `slots_further` are of the others); `checked`: contracts proved again though they were known to be
as they were, `unsaid`: how many pools were not. Its `peers`: the `sessions`, the nodes `known`, how many blocks were `asked`
for and how many `came`, how many nobody gave within 2.5 seconds (`none`), answers that were not the block's (`false`), the
megabytes that came, how long after a block its receipts were here (`after_ms`), and each node with how soon it has them, for how
long there is this session, and how many megabytes came in it (`mb`; `unasked_mb`: those of messages that nobody asked for, unpacked).

## As a service

`deploy/evm-shard-part@.service` is one unit for all rollups, an instance a chain: `evm-shard-part@arbitrum`,
`evm-shard-part@robinhood`, `evm-shard-part@base`.

```sh
tools/box.sh part-unit arbitrum robinhood base     # the unit, deploy/part-NAME.args, the lists of data/; enabled, not started
tools/box.sh svc start arbitrum                    # (or stop, restart)
tools/box.sh status                                # what each says of itself
```

| instance | door | ring and status, in `/dev/shm/evm-shard-part/` |
|---|---|---|
| `arbitrum` | 127.0.0.1:8557 | `arbitrum.ring`, `arbitrum.status` |
| `robinhood` | 127.0.0.1:8558 | `robinhood.ring`, `robinhood.status` |
| `base` | 127.0.0.1:8559 | `base.ring`, `base.status` |

* **An address with a key in it** (a paid JSON-RPC) does not go into `deploy/`: it goes into
  `/etc/evm-shard/private/part-NAME.args` on the machine, as `--far https://...`, beside the free ones. Only root and the
  service can read that folder. The unit names `part-NAME.args` by `--args FILE` and this one by `--args-if FILE`: the words of
  such a file stand where the switch does, and `#` to the end of a line is a comment. If there is no such file the first ends the
  program, and the second is passed over.
* It runs as a user of its own (`evm-shard-part`), which can write nothing that is the Ethereum node's.
* **`base` may be called** by its network's peers (`--listen`), at port 30304 for TCP and UDP: the only one of these ports
  that is open to the world. "Called by others" says what a stranger can cost.
* `tools/box.sh install REV` restarts it on a new binary if it runs, and leaves it as it is if it was stopped.
* It has 500 MB of memory at the most and one processor (a node takes 70 to 230 MB, and 4 to 14% of one; `base`, with pools held
  whole, took 22% over five days before the release of 2026-12-31, and 14.2% in the first 4 hours of that). `base` holds four of
  its five pools whole, two of them by proofs alone: for these it wants two thirds of the processor for some ten minutes after a
  start, and a quarter of it until the last places are found or given up, which by the pace measured is within an hour or so.
  Where the machine has no processor to spare it takes a twentieth of one, and needs some hours. A few places stay open for long:
  17 of these two pools' 190,140 slots after 4 hours on 2026-12-31, and 11 after almost eight the night before, with the release
  whose search took its quarter whether others wanted it or not. What lies in them is not told but fetched, with its proof, when a
  call comes to it.
* **What to watch**: `old_s` in the status (seconds since the time of the newest proved block; above ten for longer than a
  minute something is wrong), `far` (which JSON-RPC still gives), `signer` (whether Ethereum still says that the key is the
  chain's, and how long ago it was asked).
* `--ladder` is on for all of them: `shard_ladder` says which of the chain's blocks Ethereum has by now, asserted or confirmed
  ("The ladder").
* It starts from nothing each time: the first view after a second or two (of `base` after some seconds to two minutes, for there
  a session must be won first: "Known limits"), the list whole after some more, and what `--whole` names after that (seconds
  where somebody gives pages, minutes where nobody does). Nothing is kept on disk but the root of Ethereum's last final block
  (`--trust-file`).

## What is proved, and what is taken on trust

**Proved**: every account, slot and code answered at `latest`, against the state root of a block whose hash the
sequencer signed. The tests change one byte of a node, of a header, of a value, and nothing passes. On Base most of it was so
proved at an earlier block (`proved` says which), and that no block since wrote to it follows from the headers and receipts that
the sequencer signed, and from the pool's code: "Asked only where something moved". Whoever wants each view proved against its
own block's root takes `--no-receipts`.

**Taken on trust**: that the sequencer ran the block honestly, and says one thing to everybody. Ethereum settles that later;
how far it has come `--ladder` tells (the next section). Two blocks signed for one number are both well signed: the one signed
later is followed (by their own times where a feed says them; the one heard later in a gossip, until a block names its parent), the
earlier's transactions are no more, and the status counts it (`feed.turned`).

**Whose signature counts** is written in the code, and Ethereum's state says the same. Arbitrum and Robinhood: the key
is a batch poster of the chain's `SequencerInbox` (slot `keccak(key, 3)` holds 1). OP Stack: the key is a word of the
chain's `SystemConfig` (slot `0x65a7ed54..81c08`). All seven were read on Ethereum on 2026-12-22 and agreed.
`--ethereum` keeps asking, and with `--attested` nobody's word is taken for it.

| chain | signed by | said by, on Ethereum |
|---|---|---|
| Arbitrum One | `0xc1b634853cb333d3ad8663715b08f41a3aec47cc` | `0x1c479675ad559dc151f6ec7ed3fbf8cee79582b6` |
| Robinhood | `0xdaa526086787d9debe1d7f3ffdb1fe50cf8687f4` | `0xbd0d173eeb87d57a09521c24388a12789f33ba96` |
| Base | `0xaf6e19be0f9ce7f8afd49a1824851023a8249e8a` | `0x73a79fab69143498ed3712e519a88a918e1f4072` |
| OP Mainnet | `0xaaaa45d9549eda09e70937013520214382ffc4a2` | `0x229047fed2591dbec1ef1118d64f7af3db9eb290` |
| Unichain | `0xfaaca0a10e4a23c5e01485de07767547d4d8056d` | `0xc407398d063f942febbcc6f80a156b47f3f1bda6` |
| Ink | `0x7b322282df45e537e5de76d60e1432db3cf3f8e1` | `0x62c0a111929fa32cec2f76adba54c16afb6e8364` |
| World Chain | `0x2270d6ec8e760daa317dd978cfb98c8f144b1f3a` | `0x6ab0777fd0e609ce58f939a7f70fe41f5aa6300a` |

`pending` is a forecast, and nothing proved rests on it. How often it is right the status says (`ahead`; `null` where nothing is run
ahead). Of the changes of the list's contracts from one view to the next so many were foretold in every slot (`right`), came
otherwise (`wrong`) or were not foretold at all (`missed`), and so many were foretold and did not come (`vain`). `lately` says the
same of the last 300 views, and `after_ms` how long after a block was heard its forecast stood.

## The ladder

What a sequencer signed is one party's word. With `--ladder` the node looks every five minutes at what Ethereum says of
the chain's blocks, and `shard_ladder` tells it as three rungs:

| rung | who says that the block is the chain's | how old the newest such block is |
|---|---|---|
| `signed` | the sequencer | no older than a block takes |
| `asserted` | somebody who loses money on Ethereum if it is shown to be wrong | 1 to 2.1 hours on Arbitrum One, 0.6 to 1.3 on Robinhood, 0.7 to 1.7 on Base, 0.3 to 1.5 on OP Mainnet, Unichain and World Chain, up to 12 on Ink |
| `confirmed` | nobody showed it to be wrong in the time there is for that | 6.4 to 6.5 days on Arbitrum One and Robinhood, 5 on Base, 7 or somewhat more on the others |

So whoever takes a payment can choose how much of Ethereum he wants behind the block that it is in: that block is as sure
as the highest rung that is not below it and whose `in_chain` is true.

**What is told of a rung**: `number`, `hash`, `time`, `age_s`; since when it is known here (`since`); `by` what:
`signature`; `proof`, from a block of Ethereum's that two thirds of its sync committee signed; or, without `--attested`,
`word`: that the block was Ethereum's newest was the JSON-RPC's word, and the rest is proved from it. And which
`assertion` or `game` it is that names the block, when that was `posted` (of an assertion: at the latest), and in which of
Ethereum's blocks. Beside the rungs: Ethereum's block that was looked at last; `looked`, when the last look was over that
lacked nothing; and what the last one `lacks`, in words. What a look does not find out stays as it was told before; but what
was told of a rung's being in the chain goes when the chain that is signed is another than at the look before.

**`in_chain`: whether the block is in the chain that is signed now.** One could be signed and another asserted, and then
this is `false`, and the log says it in capital letters. `null`: it is not known. `linked_at` is the signed block as of
which it is, and `link` says by what:

* `history`: the chain itself keeps the hashes of its last blocks in a contract (EIP-2935): of 393,168 on Arbitrum One and
  Robinhood (a day and more; 11 hours), of 8,191 on the OP Stack (27 minutes on Base, 2.3 hours on Unichain and Ink, 4.5
  on OP Mainnet and World Chain). So one slot, proved at the newest view, says which block stands at a number. What is
  further back is reached in steps of that length, each at the block that the one before gave: for that somebody must
  still have that block's state.
* `heard`: the sequencer's signature on it was heard here when it was made, and nothing that was heard since took it back.
  For this the OP Stack's last 65,536 hashes are remembered (3.6 hours of Base's).
* `assertions`, of a confirmed block, **and `in_chain` is `null` beside it**: the asserted one is in the chain, and stands on
  this one by the hashes of all that lie between them. That is the word of whoever made the newest, with his money behind it, and
  no more. Nobody has judged yet what his stands on, and a confirmed block of another chain would look the same.

**`disputed`: whether anybody contradicts it.** On Arbitrum One and Robinhood that is another assertion on the same one
before it, or on any one between it and the confirmed one: `rivals` counts where that is so, `pending` how many wait for
their time to be over. The newest two and eight more are looked at each time, so an old one is found to be disputed after
1.6 hours at the latest on Arbitrum One and 2.9 on Robinhood; `rivals_at_block` is Ethereum's block up to which none is
missed. On the OP Stack it is whether anybody has moved against this claim, or the registry counts none of its time any more. A
claim of Base's comes with a proof: whoever shows that the program which checks these can be deceived takes it away, and the claim
does not hold without one, so that is told as disputed too. One that was settled against its claim, or that the registry's
guardian struck off, is passed over like one that claims something else. `null`: not all that it takes is known.

**What is read.** *Arbitrum One, Robinhood*: the rollup's contract keeps a few words under each assertion's hash, and what
it says is told once, in an event. Whoever gives events is asked for it, and need not be believed: one that says anything
else hashes to something else, one that the rollup does not have is thrown away, and one that is left out is missed,
because each names the one before it. *The OP Stack*: a claim is a contract of its own (a "game"), and is written in its
code, whose hash is in Ethereum's state: a hash over a state's root, the withdrawals' and the block's hash, which is held
to the chain's header. Anybody can make one. So the last eight of the factory's list are read, the newest first, until one
claims what the chain has; `others` counts those that are newer and do not. (OP Mainnet's, Unichain's and Ink's claim for
a time, and for several chains at once: the block is the last one up to that time.) The confirmed one is the one that the
chains' own registry names as the last that held.

**What it costs**, measured on 2026-12-24 as it travels (compressed):

| | of Ethereum's side: the first look, each one after | of the chain's |
|---|---|---|
| Arbitrum One | 22 to 26 calls with 510 to 570 KB, 2 with 30 to 36 KB (4 with 42 KB where one more was asserted) | 3 with 8 to 9 KB, 1 or 2 with 6 to 7 KB (3 with 14 KB) |
| Robinhood | 28 or 29 with 0.9 to 1 MB, 2 with 28 to 34 KB | 3 with 8 to 9 KB, 1 or 2 with 6 to 9 KB |
| Base | 8 or 9 with 48 to 54 KB, 4 to 6 with 20 to 28 KB | 5 to 9 with 18 to 34 KB (two or three steps), 1 or 2 with 6 to 8 KB |
| World Chain, Unichain | 8 with 44 to 46 KB | 3 with 8 to 17 KB |
| Ink | 8 with 49 KB | 11 with 82 KB (five steps) |

(Those were trials of five minutes. A look at an OP Stack chain that finds a new claim takes 8 calls of Ethereum's side, and 10
if another one was confirmed as well.) With `--attested` each look asks a beacon node as well for the newest block that is
signed: an answer of 2 to 5 KB. A look that lacked something is made again after a minute, five times at the most, and then
every five minutes.

**What it does not say, and what it needs**

* The contracts' addresses are in the code, as they were on 2026-12-24. A chain that moves to others is asserted there:
  here the rungs then only get older. The same where the OP Stack's chains go over to a type of game that is not known
  here; `lacks` says that.
* On Robinhood two named validators may assert and dispute, and nobody else. That nobody disputes says less there.
* **Old events**: the last confirmed assertion is a week old, and most who are asked for nothing give no events of that
  time. Where none of those that are asked does, or none in time, the newest is told all the same; `disputed` and what
  links the confirmed one stay `null`, `lacks` says what each of them answered, and they are asked again at the next two
  looks and then every ten minutes. (One of three starts on Arbitrum One met that, and one
  on Robinhood, which had them a minute later.)
* **On Base** a claim's block is 40 to 100 minutes old and the chain remembers 27. Its own JSON-RPC proves a state of 27
  minutes ago, if the block is named by its number, and none of 33: that is two steps, 54 minutes, and seldom enough. So
  after a start the link takes another JSON-RPC, one that has older states (`--far https://base.drpc.org` did on
  2026-12-24), or an hour or two of hearing; then it is `heard`. (That way was tried in the tests alone, not yet on the
  live chain.)
* **Whether the confirmed one is in the chain is known only once the node has run for as long as it takes to be confirmed**: it
  knows what it linked itself while that was the newest. (To go down to it in steps somebody would have to prove states that are
  a day old and more. On 2026-12-24 Arbitrum One's own JSON-RPC proved that of 1,000 blocks ago and not of 390,000, where the
  first step ends; PublicNode's and Pocket's, and three of Robinhood's, not even that of 1,000.)
* **On the OP Stack** one of the `--far` has to prove a block that is some seconds old: each chain's own does, PublicNode's do
  not. Where nobody proves the chain's memory for longer than it goes back, what was linked before stays so if the signature on the
  block of the last look was heard, and is told as `heard` from then on; else it is looked for anew.
* **On Base each claim stands on the one before it, and falls with it.** Some 365 that are not settled lie under the newest; they are
  not looked at, nor whether the program that checks the proofs was given up. `disputed` is of the newest claim itself. (What it
  claims is held to the chain's own header here: it is right even if it falls with another.)
* Nothing is kept on disk: a start begins anew.

## Measured

2026-12-24, 08:19 UTC, by the build that stands here: both chains at once for five minutes on one small cloud machine (two
virtual processors), with three keyless public JSON-RPCs each and `--every 500`. The day before an earlier build ran while the
machine's host withheld 80% of its processors' time (its credit was used up): that shows what a machine too small does. Watched
were the pools of `data/pools-arbitrum.txt` (4 contracts of v3 and the PoolManager, some 1,220 slots) and of
`data/pools-robinhood.txt` (3 and the PoolManager, some 930). Age: from the moment a block was heard to the moment all that is
held of it was proved.

| | proved views | age: median, 90%, 99% | rounds a view | a view | forecast after | changes foretold |
|---|---|---|---|---|---|---|
| Arbitrum One | 474 | 228, 398, 1,364 ms | 1.33 | 72 KB | 1.0 ms (90%: 4.8) | 67 of 139 |
| Robinhood | 693 | 176, 345, 602 ms | 1.27 | 124 KB | 1.1 ms (90%: 10.3) | 151 of 234 |
| with a fifth of the processors: Arbitrum One | 433 | 250, 567, 1,215 ms | 1.16 | 39 KB | 1.9 ms (90%: 76) | 33 of 53 |
| the same: Robinhood | 355 | 326, 641, 1,122 ms | 1.41 | 119 KB | 60 ms (90%: 251) | 76 of 179 |

* **Foretold** is meant strictly: of the held contracts that changed between two views, those of which every changed
  slot had been said beforehand with its exact value. How many depends on who is trading: in the runs of these three days
  it was 24 to 88% on Arbitrum One and 34 to 74% on Robinhood. The others were missed (transactions of senders, and
  through contracts, that were not met before) or, the more so the more blocks lie between two views, said and came
  otherwise. Of 86 of these that were looked at a third had the price right and a counter of fees not; in the rest the
  price was off by 0.2 basis points in the median and by 1.4 at the most, where it had moved by 0.6 in the median. The
  forecast is also the first to go without where a JSON-RPC limits its callers: of two programs behind one address each
  foretold 30 to 60%, and once none of 16.
* The age is mostly the JSON-RPC's: how soon it has the block and answers for it. How many views there are is, too: five
  minutes gave 243 to 528 on Arbitrum One and 355 to 857 on Robinhood, by how many of the three were well.
* What the forecast's runs lacked, and what the door asked for, came to another 30 and 74 KB a view; all together 161 and
  457 KB a second.
* Memory in these five minutes 51 and 75 MB at the most, 4% and 8% of one processor. In 25 minutes (`--every 2000`) it rose
  to 83 and 112 MB at the most, beside the 13 of the program's own file, and was 81 and 106 at the end: what transactions
  needed before is remembered. The same by an earlier build for half an hour: 109 and 138 MB at the most, 3% and 6% of one
  processor.
* A start: the first view after 1.6 s, the whole list after 2.8 s on Robinhood and 4.2 on Arbitrum One (at other times up to
  2.1 and 8).
* **Held against the chain** (08:21 and 08:33 UTC): every slot held at one block, 959 on Robinhood and 1,266 on Arbitrum, read
  from a public JSON-RPC at the same block, its hash the same (Robinhood's own there): all equal, and so were every account's
  balance, nonce and code. Eight quotes by Uniswap's QuoterV2 on each: equal, in 1 to 2 ms once what they read is held.
  `eth_estimateGas` of five calls on each: 1.000 to 1.004 times what those say. Followed by `--chain-id`, seven calls' gas
  on Ethereum and on Hoodi (Amsterdam's rules) came out as Geth says it, but for one that Geth puts 1.4% above the need.
* **Base**, by its gossip, with nothing beside it but the chain's own free JSON-RPC (25 calls a second): in five minutes 348
  views, 500 ms old in the median (90%: 793, 99%: 1,202), the first after 7.2 s, 71 MB. By an earlier build for 25 minutes:
  1,666 views, one every 0.9 s, the last 600 of them 389 ms old in the median (90%: 562, 99%: 786), 861 slots, 93 MB at
  the most. In another run all 874 slots held at one block were the chain's. Of 7,469 blocks 303 were not heard, all but
  a few in the first three minutes, while sessions were being won: in these the longest time without a view was 11 s, in
  the other run 27 s; in the last, of five minutes, none of 1,475 blocks was missing. The forecast is worth little there:
  21 of 410 changes came true, in the last run 8 of 147. That JSON-RPC answers no `eth_getLogs`, which tells whose
  transactions move a pool, and refuses more than 25 calls at once, which these often need (`--no-ahead` spares it the
  forecast's calls, one in six).
* **Base, asked for the newest block as such** (the same day, `--every 500 --no-ahead`, runs of 100 to 200 s). Of seven free
  JSON-RPCs that give proofs at all five prove no block but their newest, or hardly ever. What was tried gave so many views for
  each hundred blocks that were heard here (there are five a second; with one JSON-RPC 40 is the most):

  | JSON-RPC | asked by a block's hash | asked for its newest |
  |---|---|---|
  | PublicNode's alone | 13 (seven runs: 5 to 20) | 20 (fifteen runs, the last by this build: 13 to 25) |
  | ZAN's alone: it says "less often" after some 200 calls | 2 | 3 and 2 |
  | bloXroute's alone: its answer to six calls takes 0.6 to 0.8 s | none | 2 and 1, four to seven seconds old |
  | the chain's own, PublicNode's and Blast's together | 46, in the median 290 to 400 ms old (three runs) | 49, 220 to 320 ms (five runs; only PublicNode's is asked so) |

  So it helps where the answer takes less than a block's life. What decides is the second round, which most views need: a round
  takes PublicNode some 100 ms, and one question in three still comes to nothing, because the next block came there later than
  usual or one of the rounds took longer. The chain's own JSON-RPC and Blast's prove older blocks, and are asked by the hash as
  before (24 to 26 views, alone).
* **Base, called by others** (`--listen`, the same day, from a machine whose port can be reached, three times 15 minutes). 425
  calls were let in. 210 of them spoke something else: execution peers, who look for whoever had that port before. 200 hung up
  at once (where that was timed, all but one within 0.3 s): those are full themselves. (Base's client calls whomever the
  discovery finds it, and counts its sessions only when one more stands.) Ten brought blocks, two, five and three in the three
  runs, and two, three and one of these were there at the end. In all three the first sessions were callers': after 30 s there
  were one, three and one, and none yet that was won by calling others. After five minutes three to six sessions were open all
  the time, and from the first block that was heard on none of 13,413 was missing. 879 blocks (7 MB) were given to peers, and
  380 MB came.
* **Strangers of the bad kind** (a program of our own, beside such a node): 22,700 calls in two minutes, silent, slow (a byte each
  half second), with random bytes, with half a handshake and random bytes after it, with another protocol, or gone at once. In
  that run of five and a half minutes 406 calls were let in, real peers' among them: that is what the limits leave. The node took
  5 to 8% of one processor (3 to 4% otherwise), 30 threads and 54 MB at the most, kept its sessions, and missed none of 1,628
  blocks. But while that goes on hardly any other caller finds a place.
* **Base, asked only where something moved** (the night after, `--every 500 --no-ahead`, the pools of `data/pools-base.txt`: some
  890 slots of four contracts). With it, and with `--no-receipts`, one run after the other:

  | | three JSON-RPCs (the chain's own, PublicNode's, Blast's), ten minutes | the same, `--no-receipts` | PublicNode's alone, four minutes | the same, `--no-receipts` |
  |---|---|---|---|---|
  | blocks heard; those that touched a pool | 2,954; 633 | 2,779; not known | 1,261; 39 | 1,092; not known |
  | views; those that nobody was asked for | 2,864; 2,200 | 1,300; none | 1,246; 1,195 | 248; none |
  | their age: median, 90%, 99% | 1, 150, 252 ms | 262, 478, 886 ms | 0, 1, 106 ms | 188, 300, 396 ms |
  | from the time that a block bears until `latest` is that block or a later one: median, 90% | -81, 135 ms | 311, 849 ms | -86, -65 ms | 485, 1,019 ms |
  | the same of the blocks that touched a pool | 81, 267 ms | not known | 12, 76 ms | not known |
  | the same at `pending`, by the swaps' logs: median | -47 ms | none | -44 ms | none |
  | asked of the JSON-RPCs | 1,106 calls, 29 MB | 7,708 calls, 374 MB | 141 calls, 3.6 MB | 2,172 calls, 85 MB |
  | receipts from Base's nodes: how long after the block was heard, median and 90% | 698 blocks, 9.4 MB: 26, 56 ms | none | 57 blocks, 1 MB: 23, 49 ms | none |
  | slots held against the chain's own JSON-RPC, every 20 s | 24,274: all equal | 24,711: all equal | 8,780: all equal | 9,006: all equal |

  (Less than nought is no mistake: Base's blocks are heard some 90 ms before the time that they bear.) How much is saved goes by
  how much is traded: in the runs of that evening 2 to 21 in a hundred blocks touched a pool, and the more do, the more often
  somebody is asked. Of the contracts that were proved again though they were known to be as they were none had changed (`unsaid`
  0 in every run). It costs memory and threads, not the processor: 85 MB at the most and 30 threads after ten minutes, against 49
  to 76 MB and 14; 5% of one processor either way. `eth_getLogs` of the list's pools in the last 130 blocks, asked every 20 s, was
  answered from the receipts from the third time on (before that some of these blocks had been heard before there was a session).

## Sending

`eth_sendRawTransaction` gives the signed bytes to the sequencer, which is the only way in: these chains have no public
mempool, so there is nobody to broadcast to.

**What is answered is true as far as it goes**, because whoever is told that a transaction was refused signs another in its
place, and pays twice if the first was taken after all.

| answer | says |
|---|---|
| its hash | a sequencer took it, or has it from before (`already known`: that comes written as a refusal, and is none), or a block has it. **That it is in a block is told by the signed feed** (`shard_tx`): a sequencer may answer before it has run it |
| `-32000` | refused for certain: each sequencer that it went to said so of its first coming from here, in words that Nitro, Geth or Reth have for that, and its number is not used (by the newest proof; or by those words, where there is no proof in a moment: it may have gone before this process began, or another way); or a block that was heard has another transaction of its sender's with its number. The words come first. After them, and as JSON in `data`: the number the account's next transaction needs, after all that count here (one whose time is over does not, though `out` may name it still: another with its number takes its place, and what it was for is not paid then), and its number, its balance and the base fee after it as they were proved last; and where another of its sender's with the same number is known, `used_by`: a block has that one; or `out`: it went from here, and a block may have it or come to have it |
| `-32007` | **not known: it may have been taken.** There was no answer; or a failure of the sequencer's own, its time that was over, or words that are not known here (with the code of a refusal Arbitrum's say as well that they could not pass it on, and that they broke); or a refusal of what went before, however long ago, whatever the reason (they look at its price before its number: too low a price now says nothing of whether it ran); or its number is used, and it may have been by itself, or nothing shows just then that it is not used. `shard_tx` tells when a block has it. If its number is used and no block that was heard has it, its receipt tells: the fourth rule below. Where `data` names `next_nonce` it was not passed on this time. Where `data` is `{"hash", "said"}` a sequencer was given these bytes just now, and it may be these that used the number. (Sent again some seconds later, when that is proved here, `data` names both) |

A transaction whose number is proved to be used is not passed on, and answered at once. What was sent is remembered for as long as
the process runs, and once 10,000 are, for an hour after it last went: after a start nothing is, so that a transaction is not known here
does not say that it never went. What is refused with `-32000` goes to nobody from then on, unless it is sent anew: not for an earlier
question with the same bytes either that waits here still, behind others in its list. That one is answered with `-32010`, ask again.

Programs look for words in an error's message (ethers and viem take "nonce too low" for a reason to sign another), so there are none
of these in the message of a `-32007`. What the sequencers said is beside it, in `data`: `{"hash", "said"}` (that phrase in other
words there too, for ethers, web3.py and alloy write `data` into the text of what they throw); of a number
that is proved here to be used `data` has the same as with `-32000`. Go by the code, and by `data`: ethers has both in `e.error` or in
`e.info.error` (its own `e.code` is a word), viem in `e.walk((x) => x.name === "RpcRequestError")`, web3.py in
`e.rpc_response["error"]`.

**Never to pay twice**, go by the payment, and not by one transaction for it:

1. **Sign, write the bytes down, and only then send them.** Whatever comes back that is no hash, and nothing at all, leaves you these
   bytes: send them again as often as you like, for they are one transaction. (viem ends a question after 10 seconds and web3.py after
   30, if nobody tells them otherwise, and the sequencer may have it all the same. `sendTransaction` of an ethers wallet, or of viem,
   signs and sends in one, and hands the bytes to nobody: called again it signs another, with the number after the first.)
2. **Another for the same payment has the same number**, whatever `next_nonce` or `eth_getTransactionCount` say, for as long as one that
   was signed for it before may be in a block or come into one: only one of them can ever run.
3. **It has a later number, the `next_nonce` of `data`, only where none of those before it can come into a block any more**: each was
   refused with `-32000` or `-32006` each time that it was sent, and was sent nowhere but here; or its number was used by one that is
   none of them (`used_by`). If one of them used it, that was the payment, and its receipt tells whether it went well. A question that
   you had no answer to is no refusal. Send the same bytes once more, within the hour: if they are refused then, that holds for the
   earlier question too, if that had come to the door by then and the same process runs still (`started` in `shard_status`). After more
   than an hour it does not (10,000 are remembered, and past that those of the last hour): then the second rule holds, and another for
   the same payment keeps the number. A tunnel or a proxy between may hold one back and hand it over later: that is a new one to this
   node, and goes on.
4. **Where the number is used, and not known by which**, ask a JSON-RPC that has receipts (this door has none of its own, and hands on what
   `--pass` says) for those of all that you signed for this payment. There is one: that one ran. That there is none says nothing before a minute has gone by since that
   JSON-RPC itself named the `block` of `data`, or a later one, as its newest (`eth_blockNumber`): a machine behind its address may not
   have come to that block yet, and one that stands still never does. Still none: no block can have any of them any more. If you gave
   none of them to anybody before, it was something else that used the number.

**Numbers are counted here.** Asked for `pending`, the sequencers count an account's transactions as for `latest`. So whoever
sends the second before the first is in a block would have to count for himself; here `eth_getTransactionCount` at `pending`
counts what was proved, then what was heard, then what went from here. What went counts until
* a block has it, by the feed; or it was refused for certain. (It counts for each time that it went: a refusal takes that one
  time out, and the others go on counting);
* its time is over: 14 seconds on Arbitrum's chains, whose sequencers let go of what they could not put into a block for 12; a
  minute on the OP Stack. (There the pool keeps one for hours. But what no block has taken for a minute is stuck at its price,
  and its number is the one its sender needs to put another in its place.) One with conditions: until its last block has been;
* and only where the one before it is not missing. The missing number is the next to be signed, whatever went after it. Arbitrum's
  sequencers hold a transaction whose predecessor is missing for one second.

An authorization uses a number of whoever signed it, as a transaction does (EIP-7702: it comes with a transaction of type 4, his own
or anybody's). Those that were heard are counted, and those that went from here, where the number is the next just then, until a
block has their transaction: what came of them the blocks say.

What the same account sends from elsewhere is known here once a block has it.

**Connections stand ready.** The handshakes of a new connection are two or three ways there and back before the first byte of a
transaction goes. So `--warm` (2) connections to each sequencer are kept, their handshakes done. They are kept only while somebody
sends: from the first question on that a sender asks (`eth_sendRawTransaction`, `shard_sendIf`, `eth_getTransactionCount` at
`pending`, `shard_cost`, `shard_tips`), and for ten minutes after the last. Whoever asks for his next number before he signs so finds
one ready when he sends. A node that sends nothing makes none (day and night they would be 720 handshakes a day with each server).
Measured on 2026-12-24 from
Europe with a transaction of no bytes (`"0x"`, which every sequencer refuses as too short, so that nothing is sent), in ms to the
answer, the middle one of seven and the least and the most:

| | over a new connection | over one that stood ready |
|---|---|---|
| Robinhood | 375 (369 to 535) | 125 (125 to 125) |
| Unichain | 351 (343 to 491) | 118 (118 to 119) |
| Arbitrum One | 152 (147 to 175) | 139 (136 to 139) |
| World Chain | 131 (96 to 160) | 42 (40 to 42) |
| Base | 126 (115 to 452) | 114 (111 to 124) |
| Ink | 88 (86 to 126) | 29 (29 to 29) |
| OP Mainnet | 86 (83 to 115) | 31 (31 to 272) |

(Arbitrum One's and Base's stand behind a network that ends the connection nearby, whose handshakes are short.)

They are greeted with a `GET` when they are made (Arbitrum One's and Base's end one that never asked anything after 15 seconds),
replaced before they are four minutes old, and sooner where they are found to end sooner. (A server that ends the connection with its
answer to the `GET`, or does not answer three in a row, is not greeted for an hour.) One is looked at before it is used. If
it ends all the same after the transaction was written and before a word came back, nobody knows whether it was read: the same
signed bytes go once more over a new connection. They are the same transaction however often they come. But what is then said
against the second is not said of the first (Arbitrum's sequencers call it "nonce too low" once the first has been run): so a
refusal is told as `-32007`, unless a block shows it within a second.

## Tips

Order inside a block goes by what a transaction pays above the base fee for each unit of its gas, and only then by when it came:
on Arbitrum One since 2026-09-23 (in each of a block's two rounds of 125 ms), on Robinhood since 2026-12-17, on the OP Stack's
chains among those that had come when the block was begun. That is min(`maxPriorityFeePerGas`, `maxFeePerGas` less the base
fee), it is really paid, and it is paid when the transaction fails too.

`shard_tips [100, "0x.. or a pool's name"]` tells what that came to in the last blocks: `txs` of all their transactions (how many
paid any, and of these the median, 90%, 99% and the most), `first` of the first in each block (the least that was enough, the
median, the most; on Arbitrum One that is the first of the block's first round), and `of` the same of those that have to do with the
contract or the pool, each with its block, its place there and how it is known: its data names it (the address, a v4 pool's id, or
its tokens and its fee as the exchanges' own contracts write them), or it changed it when it was run here. The numbers are wei a
unit of gas.

They are the sequencer's word and not proved, but for the base fees: those are of proved headers, and a block whose own was not
proved is reckoned with the nearest that was (`own` says how many had theirs). So a tip can be off by as much as the base fee moved
in between: 74 of 88 were what their receipts say, and the furthest was off by 294,000 wei. One that reaches a pool through a
contract that was not met before is missed.

For a measure, on 2026-12-24 about 12:50 UTC, in wei a unit (the base fee was 20 million on Arbitrum's two and 5 million on Base):

| | blocks, transactions | paid any | of these: median, 90%, 99% | the first of its block: least, median |
|---|---|---|---|---|
| Arbitrum One | 69, 183 | 71% | 2.0, 250, 250 million | 0, 1.0 million |
| Robinhood | 100, 278 | 63% | 4.0, 40, 100 million | 0, 4.0 million |
| Base | 88, 3,392 | 97% | 2.5, 16, 164 million | 1.5, 21 million |

## What a transaction costs

`shard_cost [RAW]` of a signed transaction, or `shard_cost [{call}]` as for `eth_estimateGas`; after it, if it is not to be
`latest`, the block. This one of Base's was in the next block, and cost that to the wei:

```json
{"block":74634219,"ahead":null,"tx":"0x66944a36..","fails":null,"gas":{"used":128837,"needs":129931,"limit":1141119},
 "base_fee":5000000,"base_fee_by":"header","tip":24734787,"price":29734787,"execution":"3830940752719",
 "bytes":{"size":338,"pressed":275,"fee":"1978558418","exact":true},"operator_fee":"0","all":"3832919311137",
 "run_in":{"block":74634220,"time":1798117219},"base_fee_block":74634220}
```

* `gas`: `used` by running it on the proved state of `block` (or, at `pending`, on the forecast of the block `ahead`) **as the first
  of the block after that**, which is the soonest it can be in: with that one's number and its second (`run_in`: as it was heard, or
  by the chain's timetable; on Arbitrum's kind, which has none, and where too little was heard, by the clock). `needs` is the least
  limit it does not fail at, `limit` its own. If it `fails` it costs all the same. Whether its sender can pay is not looked at.
  On Arbitrum's chains the gas for the bytes is taken off the limit before anything is run: where that is enough for the run and not
  for both, `fails` says so. (Reckoned with the most that the bytes can cost: one whose limit is short by a little may go through.)
  Where data has its least price (EIP-7623: on Robinhood), that is held against both together. If it is more, it is what they cost,
  and `used` is what the bytes leave of it. (Three of 198 transactions of Robinhood's of 2026-12-24 cost just that, and the 129 units
  for their bytes were in it.)
  (`eth_estimateGas` and `eth_call` run a call as in the block itself, as every node does, and that is not always the same. Of 50
  transactions that were the first of their block, run on the state before it as in the block before, three went otherwise than in
  their own: one traded in a new second with a pool of Uniswap v3, which writes its price down once a second, for some 5,900 units
  more; two, on Base, went by the block's number, and what the one refused in the one block it did in the next.)
* `base_fee`: that of the block after `block`, by what the state says (`state`: Arbitrum's kind) or by what follows from the header
  (`header`: the OP Stack); `last block`: by what rule it moves there is not known here, and it is the last one's.
  `base_fee_block` is the block whose base fee it is: at `pending` the transaction is run in a later one, and what that one will ask
  nobody can tell yet. `tip`: what it pays above that.
* `bytes`: the part for keeping its bytes on Ethereum. **On the OP Stack exact**, by the prices that `block` has: Ethereum's base fee
  and blobs' price and their weights are slots of the contract `L1Block`, proved like all others, and the bytes are pressed as the
  chain's nodes press them (FastLZ's length, op-geth's way of counting it). The prices move when the chain takes over Ethereum's
  next block, every 12 seconds or so: leave a margin. Held against receipts' `l1Fee`: 440 of 440 transactions of 14 blocks of
  Base and all 26 that were longer than 8 KB came out to the wei, and 36 of 36 on OP Mainnet; 24 are kept as a test, with their
  proofs. `operator_fee` is reckoned by the rule, and nobody asks for one: that was not held against a receipt.
* **On Arbitrum's chains it is the most it can be** (`exact` is false): there the price of a unit is a slot, but the units go by what
  Brotli at its level 1 makes of the bytes, and there is no Brotli here. What is told is what they would cost if Brotli saved
  nothing. Of 50 real transactions none cost more; half were within 4% of it, and the one that was furthest off cost a fifth. But
  bytes are little of the whole there: on 2026-12-24, at 2,009,544 wei a unit, the whole cost came out right to 0.4% for nine of ten
  and to 1.4% for all. (At the price of two days before, fourteen times that, the same ones' would have to 5% and to 19%.) The price
  moves: on Robinhood it was 0 up to 2026-12-22 -- then the answer is exact --, up to 5 million wei in the two days after, and 0 again
  in the night to 2026-12-25.
* A call has no signature yet: it is reckoned with one that no compressor makes shorter, as everybody's is, and is right to some
  bytes. On a chain of neither kind `bytes` is null: what it takes for them, if anything, is not known here, nor in `all`.

Held against what followed (2026-12-24, 12:48 to 13:04 UTC): of the first transactions of 60 blocks -- 18 of Arbitrum One, 18 of
Robinhood, 24 of Base --, each asked of the state before its block, all came out with their receipts' gas to the unit (on Arbitrum's
kind without the part for the bytes), with their base fee and price, and failed or did not as was said. The whole was right to 0.02%
on Base; on Arbitrum One it was 0.6% too much at the most and on Robinhood 1.6% (in two runs before that: 1.4% and 10%). Two more on Base were refused: one read more than a free
JSON-RPC gave in time, one needs a contract of Base's own. What comes later in a block finds what those before it left, and that is
not known here. It takes a millisecond where all that is read is held, and a second or two where nothing is. Once more on
2026-12-25, just after midnight UTC (30, 30 and 14 blocks; six more were refused): all 74 as before, the whole to the wei on
Robinhood, where bytes cost nothing just then, and on Base, and 0.5% too much at the most on Arbitrum One.

## Only while a price holds

Base's sequencer takes conditions with a transaction (`base_sendRawTransactionValidity`): it puts it into a block only while they
hold of the state just before it. While they do not, it waits and pays nothing, until the last block that it names has been.
Whoever trades with a pool can so say at which prices he meant to. `shard_ifPrice ["v3-WETH-USDC-500", 2990, 3010, 10]` writes that
condition -- the pool's price between two, for the next 10 blocks: the slot, the mask of the price in it, both bounds -- with the
prices as `shard_pools` tells them, or as the pool has them (`sqrtPriceX96`, `0x..`). `shard_sendIf [RAW, CONDITIONS]` reads
conditions, Base's own words for them (`storage`, `balance`, `nonce`, `block_number`), and passes on only what is well formed: a
field that is none of theirs, a sign that is none, a mask that says nothing, a value with bits outside its mask, more than 64, no
last block or one that has been or is more than 60 seconds away are refused here (`-32602`), with the reason. What is passed on is
written anew from what was read. The answer means what it does for any other: taken, not in a block. But where the sequencer has
the transaction from before (`already known`), and no block has it or another with its number, the answer is `-32007` and not its
hash: with which conditions it has it nobody says. And one that carries blobs or gives accounts code is refused here (`-32602`):
Base takes none of these with conditions.

It was tried on Base's test network (`--chain-id 84532 --send-to https://sepolia-sequencer.base.org`) on 2026-12-24, as far as goes
without money: a transaction of a random key that owns nothing, only while a pool there has its price to 1% and for 50 blocks. The
sequencer read it with its conditions, recovered its sender and refused it: "insufficient funds for gas * price + value: have 0 want
336000000000". That a condition is kept to has not been seen.

**Tried as far as is possible without money.** On 2026-12-22 Arbitrum One's and Robinhood's sequencers were given a transaction
signed by a random key that owns nothing. Both read it, recovered its sender and refused it for want of funds. No transaction that
could enter a block has been sent: that needs its owner's word.

## Known limits

* **One program a machine on Robinhood**, or two: its feed takes two connections from one address and answers a third
  429 (seen on 2026-12-23 and on 2026-12-30). Whoever needs more runs one node and lets the others read its ring or its door. (A
  place that is given up for a new connection can be taken by another program meanwhile: then the second feed is all there is, half a
  second late, until that program goes.)
* **Free JSON-RPCs tire.** They answer 429 ("less often") after some minutes of a view or two a second. They count the
  calls of a machine, not what each is for, so what matters least yields first (and after it, if it is quiet and that did not
  help, the next):
  1. the forecast: nothing for 15 seconds, twice as long each time it is said again, to two minutes; then half as many
     calls;
  2. what the door fetches: nothing for 1 to 4 seconds, and at the least until the view that was refused had its turn again.
     The question waits, and is put again in smaller parts;
  3. from the second refusal in a row, or when a block has waited five seconds, what the views carry because the door asked for
     it: half of those contracts are let go, or all (one that is held costs a call with every view, one that is fetched two when
     it is asked for). Where another JSON-RPC gives the views, that happens once, and not at all if it gives them about as soon;
  4. the views, last: half as often after the first refusal (once in eight seconds at the least), nothing for 15 seconds after
     the second in a row. (One that had answered the first questions of that very view is not left alone: it is asked half as
     often once more.) Where another JSON-RPC gives the views they leave this one alone at once, for 15 seconds, and up to two
     minutes if it says so again. Where none does, and this one goes on refusing for ten seconds, or the list is more than it
     ever gave (another brought it, and is gone), the list itself is made smaller: half of it, or a quarter where a block has
     waited five seconds. The rest comes back in portions, from five seconds after the next view on.

  New contracts that were too much for one view come fewer at a time, and nobody yields for that. What it comes to, with one
  JSON-RPC and a program that asks the door for contracts not held (2026-12-24, Robinhood; the second line is of two runs):

  | it bears | asked at the door, of what is not held | views | longest without one | answered | half of them within, the last after |
  |---|---|---|---|---|---|
  | 25 calls a second | every 30 s a call that reads twelve contracts, then twenty balances | 287 in 200 s | 3.0 s | 126 of 126 | 0.05 s, 2.5 s |
  | 8 calls a second | the same | 165 and 131 in 200 s | 8.0 s | 229 of 252 | 1.0 s, 8.1 s |
  | 100 a second, then 30, each refusal held back for 3 s | a balance every second, 69 contracts being held | 151 in the 180 s after | 10.6 s | 172 of 180 | 0.05 s, 8.2 s |

  A view costs one call, and one more for each contract held: of one that takes 25 at once a list has 23 at the most.
* **PublicNode says "less often" late**: it holds the question for three seconds and answers 429 only then (seen
  2026-12-23; its limit is published nowhere, and it was reached at 15 to 30 calls a second at times, at others not at
  100). So a JSON-RPC that always answered and once says nothing at all is taken to mean that: it is asked again after a
  second or a few (six times what it usually takes), and what matters less yields.
* For a service: a paid JSON-RPC (PublicNode's refusal itself offers a personal token), or a node of one's own beside
  them. **Its key stays here**: logs, errors and the status show a URL only up to its host.
* **Robinhood's terms** (https://docs.robinhood.com/chain/terms-of-service/, read 2026-12-23) give its services for
  testing and development (2.4), say that its RPC is not meant for production (2.1), and forbid making the services
  available to others (5.2). The public feed is not named in them. Read them, and ask Robinhood, before a service rests
  on them.
* **What runs outside the EVM is not run here**: Stylus programs, ArbOS's precompiles, Base's own contracts. A call that
  needs one is refused, not guessed.
* **What a chain itself writes at the start of a block is not foretold**: `shard_cost` and the forecast know it as the block before
  left it. On Base that is the millisecond that its contract `BaseTime` tells, and every 12 seconds or so Ethereum's prices.
* **The forecast leaves some transactions out**: those that give accounts code (EIP-7702's kind, 4), those that make a
  contract, those that name nothing held and went through a contract not met before. The next proof shows what they did.
  In the first minutes after a start it knows few of the contracts around the pools, and is right less often. On Arbitrum's
  chains it runs each with its whole limit, though the chain takes the gas for the bytes off that first: one whose limit is so
  tight fails there and not here.
* **Contracts held whole** (`--whole`) rest on somebody who gives their slots in pages. One free JSON-RPC does, for Arbitrum One
  and Robinhood, and nothing says for how long, or how much it bears: it said "less often" three times in the 94 seconds and 43
  megabytes of one large pool. Without pages it is proofs: ten to thirty times the bytes, and minutes of one processor's spare
  time, in which slot numbers are hashed until one leads to where two keys part late. About one pair among 100,000 slots parts so
  late that none may be found: these two are told as not known, and are fetched when somebody asks for them. (All else goes with
  the blocks as before, by the nodes that the views have of the contract, or by walks.) A PoolManager is too large for either.
  And until all but a fiftieth of a contract is taken, after each start, its copy tells nothing: the views do, as without it.
* **On Base a call sees a contract's own ETH as it was proved the last time**, a minute or two ago, a pool's or that of v4's manager:
  that somebody sent it some is in no log. Where no JSON-RPC answers it is as old as that lasts, though the views go on: `proved`
  says the block. (Its tokens are not its own storage: those contracts are asked for with each view.) What is not known by logs, a
  token that a call read, say, makes every view cost a question for as long as it is held. (With USDC held, 81 and 82 in a hundred
  of the blocks that came in order had a view, two runs of a minute and a half; without it nearly all have.)
* **On the OP Stack a session must be won**: most peers are full (536 of some 600 calls in 25 minutes on Base were answered so;
  one call in 25 to 60 wins a session). The search goes on until blocks are heard; again as long as fewer than three sessions of
  its own choosing are open (or fewer than `--want`, if that is less), every half minute; and as long as fewer than `--want` are
  open in all, every five minutes. Of 63 starts 41 took up to 12 s to the first view, 17 up to 27 s, five 34 to 114 s; and in
  the first minutes the last session may be lost again (27 to 81 s without a block were seen). After ten minutes four or five
  were open, and none was lost. It can be worse: in two starts on the afternoon of 2026-12-25 sessions came and went for three
  and for four minutes before blocks came steadily, one to five were open after that, and of all blocks of these ten minutes
  1,642 of 2,849 and 1,290 of 2,930 had a view, against 78 to 92 in a hundred in three trials of that morning. (What comes late,
  or many at once, is passed over for the newest. The program of the morning, run in turns with the new one in that same hour,
  had no better sessions and no more views.) `--want` says how many sessions are sought, and `--listen` lets others call beside
  that: above it is told what came of it.
* **Of `--listen`**: IPv4 alone. The node has a new key at every start, so to the network it is a new node each time, and those
  who have its old record call in vain for a while. Whoever calls 120 times a minute from many addresses keeps other callers
  out for as long as he does (the sessions there are, and those this node wins itself, are not touched). The address is what
  most of the nodes asked say: a wrong one brings no calls, and nothing worse.
* **A JSON-RPC that is asked for its newest block has to answer sooner than the next one comes.** If its answer to six calls takes
  three blocks, or the machines behind its address are at different ones, few answers are of one block (bloXroute's on Base:
  above).
* **Tips and forecasts miss what does not show**: a transaction that names neither a pool nor its tokens, and goes through a contract
  not met before, is counted among all and not among the pool's.
* What was missed for longer than the archive keeps it (some minutes) stays missed: the views go on from the next block heard,
  but `shard_tx` does not know those transactions.
* **Nor does it know what came to Arbitrum or Robinhood by way of Ethereum.** The sequencer signs the message and the block that was
  made of it, and not which of the transactions in it ran: anybody can put any bytes there, also a transaction that is in another
  block already, and the chain passes over what does not run. Its receipt tells.
