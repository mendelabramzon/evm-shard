// From cochain at 303ee32 (crates/devp2p/src/wire.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! The messages a listen-only peer speaks: the base protocol's four, and of the `eth` protocol what the transaction
//! gossip needs.
//!
//! A message is `msg-id || msg-data`; after Hello the data is Snappy-compressed. Ids below 0x10 are the base
//! protocol's; `eth`, the one capability offered here, takes them from 0x10 on.
//!
//! What a listener does with `eth`: it says the peer's own Status back to it (the same chain, the same fork, by
//! construction -- no chain is kept here to say another), hears `NewPooledTransactionHashes`, asks for what it has not
//! seen with `GetPooledTransactions`, and reads `PooledTransactions` and the `Transactions` a peer sends unasked.
//! Whatever a peer asks of it gets an empty answer: it has nothing.
//!
//! On a chain whose blocks still travel between these nodes (BSC, Polygon: the consensus is the client's own) it also
//! hears `NewBlock` and `NewBlockHashes`, and asks the announcing peer for a block it has not seen
//! (`GetBlockHeaders` by hash, `GetBlockBodies`). BSC's `eth/68` adds one message to the handshake (`UpgradeStatus`,
//! 0x0b: whether the peer wants transactions broadcast to it -- this side does); its `eth/70` does not.

use shard_base::rlp;

pub const HELLO: u64 = 0x00;
pub const DISCONNECT: u64 = 0x01;
pub const PING: u64 = 0x02;
pub const PONG: u64 = 0x03;
/// Where `eth`'s ids begin.
pub const ETH: u64 = 0x10;
pub const STATUS: u64 = ETH;
pub const NEW_BLOCK_HASHES: u64 = ETH + 0x01;
pub const TRANSACTIONS: u64 = ETH + 0x02;
pub const GET_BLOCK_HEADERS: u64 = ETH + 0x03;
pub const BLOCK_HEADERS: u64 = ETH + 0x04;
pub const GET_BLOCK_BODIES: u64 = ETH + 0x05;
pub const BLOCK_BODIES: u64 = ETH + 0x06;
pub const NEW_BLOCK: u64 = ETH + 0x07;
pub const NEW_POOLED: u64 = ETH + 0x08;
pub const GET_POOLED: u64 = ETH + 0x09;
pub const POOLED: u64 = ETH + 0x0a;
/// BSC's, in its `eth/68` only: `[extension]`, the extension `[disable-peer-tx-broadcast]`.
pub const UPGRADE_STATUS: u64 = ETH + 0x0b;
pub const GET_RECEIPTS: u64 = ETH + 0x0f;
pub const RECEIPTS: u64 = ETH + 0x10;

/// The versions of `eth` spoken here: from 68 (announcements carry types and sizes) to 72 (they also carry a cell
/// bitmap, which a listener of transactions does not read).
pub const ETH_VERSIONS: [u64; 5] = [68, 69, 70, 71, 72];

/// A message's data is refused beyond this (the specification's bound).
pub const MAX_MESSAGE: usize = 16 << 20;

/// An announcement of more transactions than this is not read (the specification's soft limit is 4096).
pub const MAX_ANNOUNCED: usize = 8192;

/// A message as a frame carries it.
pub fn message(id: u64, data: &[u8], compress: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2 + 8);
    rlp::put_num(id, &mut out);
    if compress {
        out.extend_from_slice(&snap::raw::Encoder::new().compress_vec(data).expect("snappy takes any input"));
    } else {
        out.extend_from_slice(data);
    }
    out
}

/// A frame's data taken apart: the message's id and its data, decompressed. `None`: malformed, or larger than
/// [`MAX_MESSAGE`] once decompressed (said by the compressed data's own header, before anything is inflated).
pub fn parse(frame: &[u8], compressed: bool) -> Option<(u64, Vec<u8>)> {
    parse_within(frame, compressed, MAX_MESSAGE)
}

/// [`parse`] with a bound of the caller's own on the data (a listener takes less than the specification allows).
pub fn parse_within(frame: &[u8], compressed: bool, max: usize) -> Option<(u64, Vec<u8>)> {
    let (id, rest) = rlp::item(frame)?;
    let id = id.uint()?;
    if !compressed {
        return (rest.len() <= max).then(|| (id, rest.to_vec()));
    }
    if snap::raw::decompress_len(rest).ok()? > max {
        return None;
    }
    Some((id, snap::raw::Decoder::new().decompress_vec(rest).ok()?))
}

/// How many bytes a compressed frame's data has once decompressed, by its own header's word.
pub fn unpacked(frame: &[u8]) -> Option<usize> {
    snap::raw::decompress_len(rlp::item(frame)?.1).ok()
}

/// Hello's data: the base protocol's version 5, who we are, the capabilities, no listening port, our node id.
pub fn hello(client: &str, eth_versions: &[u64], node: &[u8; 64]) -> Vec<u8> {
    let (mut caps, mut items, mut out) = (Vec::new(), Vec::new(), Vec::new());
    for v in eth_versions {
        let mut cap = Vec::new();
        rlp::put_bytes(b"eth", &mut cap);
        rlp::put_num(*v, &mut cap);
        rlp::put_list(&cap, &mut caps);
    }
    rlp::put_num(5, &mut items);
    rlp::put_bytes(client.as_bytes(), &mut items);
    rlp::put_list(&caps, &mut items);
    rlp::put_num(0, &mut items);
    rlp::put_bytes(node, &mut items);
    rlp::put_list(&items, &mut out);
    out
}

#[derive(Debug, PartialEq, Eq)]
pub struct Hello {
    pub version: u64,
    /// As the peer names itself (cleaned for a line: it is whatever the peer wrote).
    pub client: String,
    pub caps: Vec<(String, u64)>,
    pub node: [u8; 64],
}

pub fn read_hello(data: &[u8]) -> Option<Hello> {
    let (list, _) = rlp::item(data)?;
    if !list.list {
        return None;
    }
    let mut f = list.body;
    let version = rlp::take(&mut f)?.uint()?;
    let client: String = String::from_utf8_lossy(rlp::take(&mut f)?.bytes()?).chars().filter(|c| !c.is_control()).take(120).collect();
    let caps_item = rlp::take(&mut f)?;
    if !caps_item.list {
        return None;
    }
    let (mut caps, mut c) = (Vec::new(), caps_item.body);
    while !c.is_empty() && caps.len() < 64 {
        let cap = rlp::take(&mut c)?;
        let mut g = cap.body;
        let name = rlp::take(&mut g)?.bytes()?;
        let v = rlp::take(&mut g)?.uint()?;
        if name.len() <= 8 && name.iter().all(|x| x.is_ascii_graphic()) {
            caps.push((String::from_utf8_lossy(name).into_owned(), v));
        }
    }
    rlp::take(&mut f)?; // the listening port: not read
    let node: [u8; 64] = rlp::take(&mut f)?.bytes()?.try_into().ok()?;
    Some(Hello { version, client, caps, node })
}

/// The highest version of `eth` both sides speak (`ours`: what this side offered).
pub fn shared_eth(ours: &[u64], theirs: &[(String, u64)]) -> Option<u64> {
    theirs.iter().filter(|(n, v)| n == "eth" && ours.contains(v)).map(|(_, v)| *v).max()
}

pub fn disconnect(reason: u64) -> Vec<u8> {
    let (mut items, mut out) = (Vec::new(), Vec::new());
    rlp::put_num(reason, &mut items);
    rlp::put_list(&items, &mut out);
    out
}

/// The reason of a Disconnect: `[reason]`, or (some clients) the bare number.
pub fn read_disconnect(data: &[u8]) -> Option<u64> {
    let (it, _) = rlp::item(data)?;
    if it.list {
        let mut f = it.body;
        rlp::take(&mut f)?.uint()
    } else {
        it.uint()
    }
}

/// A Status's network id (its second item, in every version).
pub fn status_network(status: &[u8]) -> Option<u64> {
    let (it, _) = rlp::item(status)?;
    let mut f = it.list.then_some(it.body)?;
    rlp::take(&mut f)?;
    rlp::take(&mut f)?.uint()
}

/// A Status's network id and fork id (EIP-2124: its hash and the next fork's block or time) -- whatever version of
/// `eth` it is (68 has the difficulty and the head before the genesis, 69 has neither): the fork id is its first list.
pub fn status_fork(status: &[u8]) -> Option<(u64, [u8; 4], u64)> {
    let (it, _) = rlp::item(status)?;
    if !it.list {
        return None;
    }
    let mut f = it.body;
    rlp::take(&mut f)?; // the version
    let network = rlp::take(&mut f)?.uint()?;
    while !f.is_empty() {
        let x = rlp::take(&mut f)?;
        if x.list {
            let mut g = x.body;
            let (h, n) = (rlp::take(&mut g)?, rlp::take(&mut g)?);
            return Some((network, h.bytes()?.try_into().ok()?, n.uint()?));
        }
    }
    None
}

pub fn reason(r: u64) -> &'static str {
    match r {
        0x00 => "disconnect requested",
        0x01 => "TCP error",
        0x02 => "breach of protocol",
        0x03 => "useless peer",
        0x04 => "too many peers",
        0x05 => "already connected",
        0x06 => "incompatible protocol version",
        0x07 => "null node identity",
        0x08 => "client quitting",
        0x09 => "unexpected identity",
        0x0a => "connected to itself",
        0x0b => "ping timeout",
        0x10 => "a subprotocol's own reason",
        _ => "another reason",
    }
}

/// One announced transaction: its type, the size of its encoding, its hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Announced {
    pub ty: u8,
    pub size: u32,
    pub hash: [u8; 32],
}

/// `NewPooledTransactionHashes`: `[types, [size..], [hash..]]` (and a cell bitmap since eth/72: not read), appended
/// to `out`. False: malformed (nothing is appended).
pub fn read_announce(data: &[u8], out: &mut Vec<Announced>) -> bool {
    let before = out.len();
    let ok = (|| {
        let (list, _) = rlp::item(data)?;
        let mut f = list.body;
        let types = rlp::take(&mut f)?.bytes()?;
        if types.len() > MAX_ANNOUNCED {
            return None;
        }
        let (sizes, hashes) = (rlp::take(&mut f)?, rlp::take(&mut f)?);
        if !list.list || !sizes.list || !hashes.list {
            return None;
        }
        let (mut s, mut h) = (sizes.body, hashes.body);
        for ty in types {
            let size = rlp::take(&mut s)?.uint()?;
            let hash: [u8; 32] = rlp::take(&mut h)?.bytes()?.try_into().ok()?;
            out.push(Announced { ty: *ty, size: size.min(u32::MAX as u64) as u32, hash });
        }
        (s.is_empty() && h.is_empty()).then_some(())
    })();
    if ok.is_none() {
        out.truncate(before);
    }
    ok.is_some()
}

/// `GetPooledTransactions`: `[request-id, [hash..]]`.
pub fn get_pooled(request: u64, hashes: &[[u8; 32]]) -> Vec<u8> {
    let (mut hs, mut items, mut out) = (Vec::with_capacity(33 * hashes.len()), Vec::new(), Vec::new());
    for h in hashes {
        rlp::put_bytes(h, &mut hs);
    }
    rlp::put_num(request, &mut items);
    rlp::put_list(&hs, &mut items);
    rlp::put_list(&items, &mut out);
    out
}

/// The transactions of a `Transactions` message (`[tx..]`) or, `with_request`, of `PooledTransactions`
/// (`[request-id, [tx..]]`): `each` is handed every transaction as it is sent between nodes -- a typed one is an RLP
/// string holding `type || rlp`, a legacy one an RLP list, and in both cases the bytes handed on are the transaction
/// itself (what a transaction decoder reads). Returns the request id (0 without one) and how many.
pub fn read_txs(data: &[u8], with_request: bool, mut each: impl FnMut(&[u8])) -> Option<(u64, usize)> {
    let (outer, _) = rlp::item(data)?;
    if !outer.list {
        return None;
    }
    let mut f = outer.body;
    let (request, list) = if with_request {
        let id = rlp::take(&mut f)?.uint()?;
        let l = rlp::take(&mut f)?;
        (id, l.list.then_some(l.body)?)
    } else {
        (0, f)
    };
    let (mut t, mut n) = (list, 0);
    while !t.is_empty() {
        let it = rlp::take(&mut t)?;
        each(if it.list { it.raw } else { it.body });
        n += 1;
    }
    Some((request, n))
}

/// The id of a request (`[request-id, ..]`), to answer it.
pub fn request_id(data: &[u8]) -> Option<u64> {
    let (list, _) = rlp::item(data)?;
    let mut f = list.body;
    list.list.then_some(())?;
    rlp::take(&mut f)?.uint()
}

/// BSC's `UpgradeStatus`: `[[false]]` -- send this side transactions.
pub fn upgrade_status() -> Vec<u8> {
    vec![0xc2, 0xc1, 0x80]
}

/// `NewBlockHashes`: `[[hash, number]..]`, at most `max` of them. `None`: malformed.
pub fn read_block_hashes(data: &[u8], max: usize) -> Option<Vec<([u8; 32], u64)>> {
    let (list, _) = rlp::item(data)?;
    if !list.list {
        return None;
    }
    let (mut f, mut out) = (list.body, Vec::new());
    while !f.is_empty() && out.len() < max {
        let pair = rlp::take(&mut f)?;
        if !pair.list {
            return None;
        }
        let mut g = pair.body;
        let hash: [u8; 32] = rlp::take(&mut g)?.bytes()?.try_into().ok()?;
        out.push((hash, rlp::take(&mut g)?.uint()?));
    }
    Some(out)
}

/// `GetBlockHeaders` of one block by its hash: `[request-id, [hash, 1, 0, 0]]`.
pub fn get_header(request: u64, hash: &[u8; 32]) -> Vec<u8> {
    let (mut q, mut items, mut out) = (Vec::new(), Vec::new(), Vec::new());
    rlp::put_bytes(hash, &mut q);
    rlp::put_num(1, &mut q);
    rlp::put_num(0, &mut q);
    rlp::put_num(0, &mut q);
    rlp::put_num(request, &mut items);
    rlp::put_list(&q, &mut items);
    rlp::put_list(&items, &mut out);
    out
}

/// `GetBlockBodies`: `[request-id, [hash..]]` (the same form as `GetPooledTransactions`).
pub fn get_bodies(request: u64, hashes: &[[u8; 32]]) -> Vec<u8> {
    get_pooled(request, hashes)
}

/// Where a `GetBlockHeaders` begins: a block's hash, or its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Hash([u8; 32]),
    Number(u64),
}

/// `GetBlockHeaders`: `[request-id, [origin, amount, skip, reverse]]`.
pub fn read_get_headers(data: &[u8]) -> Option<(u64, Origin, u64, u64, bool)> {
    let (outer, _) = rlp::item(data)?;
    let mut f = outer.list.then_some(outer.body)?;
    let request = rlp::take(&mut f)?.uint()?;
    let q = rlp::take(&mut f)?;
    let mut g = q.list.then_some(q.body)?;
    let o = rlp::take(&mut g)?;
    let origin = match o.bytes()? {
        h if h.len() == 32 => Origin::Hash(h.try_into().unwrap()),
        _ => Origin::Number(o.uint()?),
    };
    let (amount, skip, reverse) = (rlp::take(&mut g)?.uint()?, rlp::take(&mut g)?.uint()?, rlp::take(&mut g)?.uint()?);
    Some((request, origin, amount, skip, reverse != 0))
}

/// An answer of items as they are: `[request-id, [item..]]` (`BlockHeaders` with headers as they came).
pub fn reply_items(request: u64, items: &[Vec<u8>]) -> Vec<u8> {
    let (mut all, mut two, mut out) = (Vec::new(), Vec::new(), Vec::new());
    for i in items {
        all.extend_from_slice(i);
    }
    rlp::put_num(request, &mut two);
    rlp::put_list(&all, &mut two);
    rlp::put_list(&two, &mut out);
    out
}

/// `[request-id, []]`: the answer of a peer that has nothing.
pub fn empty_reply(request: u64) -> Vec<u8> {
    let (mut items, mut out) = (Vec::new(), Vec::new());
    rlp::put_num(request, &mut items);
    rlp::put_list(&[], &mut items);
    rlp::put_list(&items, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_says_its_network_and_fork_in_every_version() {
        let fork = |o: &mut Vec<u8>| {
            let mut f = Vec::new();
            rlp::put_bytes(&[0xc3, 0x76, 0xcf, 0x8b], &mut f);
            rlp::put_num(0, &mut f);
            rlp::put_list(&f, o);
        };
        // eth/69: version, network, genesis, fork id, earliest, latest, latest hash
        let mut b = Vec::new();
        rlp::put_num(69, &mut b);
        rlp::put_num(11_155_111, &mut b);
        rlp::put_bytes(&[0x25; 32], &mut b);
        fork(&mut b);
        rlp::put_num(0, &mut b);
        rlp::put_num(9_000_000, &mut b);
        rlp::put_bytes(&[0x33; 32], &mut b);
        let mut st = Vec::new();
        rlp::put_list(&b, &mut st);
        assert_eq!(status_fork(&st), Some((11_155_111, [0xc3, 0x76, 0xcf, 0x8b], 0)));
        // not a list, or no fork id in it
        assert_eq!(status_fork(&[0x80]), None);
        let mut b = Vec::new();
        rlp::put_num(68, &mut b);
        rlp::put_num(1, &mut b);
        let mut st = Vec::new();
        rlp::put_list(&b, &mut st);
        assert_eq!(status_fork(&st), None);
    }

    #[test]
    fn a_message_is_framed_and_taken_apart() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i / 7) as u8).collect();
        for id in [HELLO, PING, STATUS, POOLED, 0x80, 300] {
            for compress in [false, true] {
                let m = message(id, &data, compress);
                assert!(!compress || m.len() < data.len() / 2, "it compresses");
                assert_eq!(parse(&m, compress), Some((id, data.clone())));
            }
        }
        assert_eq!(parse(&message(PING, &[0xc0], true), true), Some((PING, vec![0xc0])));
        assert_eq!(parse(&[], true), None);
        assert_eq!(parse(&[0x02, 0xff, 0xff, 0xff], true), None, "not snappy");
        // a small message that claims to inflate past the bound is refused by its header alone
        let mut bomb = vec![0x10];
        bomb.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0x0f]); // a length of 4 GiB, then nothing
        assert_eq!(parse(&bomb, true), None);
    }

    #[test]
    fn hello_says_who_we_are_and_reads_who_they_are() {
        let h = hello("cochain/0.0.1", &ETH_VERSIONS, &[7u8; 64]);
        let r = read_hello(&h).unwrap();
        assert_eq!((r.version, r.client.as_str(), r.node), (5, "cochain/0.0.1", [7u8; 64]));
        assert_eq!(r.caps, [68u64, 69, 70, 71, 72].map(|v| ("eth".to_string(), v)));
        assert_eq!(shared_eth(&ETH_VERSIONS, &r.caps), Some(72));
        let theirs = vec![("eth".to_string(), 68), ("eth".to_string(), 69), ("snap".to_string(), 1), ("eth".to_string(), 99)];
        assert_eq!(shared_eth(&ETH_VERSIONS, &theirs), Some(69));
        assert_eq!(shared_eth(&[68], &theirs), Some(68), "of what this side offered");
        assert_eq!(shared_eth(&ETH_VERSIONS, &[("snap".to_string(), 1), ("eth".to_string(), 66)]), None);
        // a client's name is whatever it wrote
        let evil = hello("geth\n\x1b[31m/v1", &[68], &[1u8; 64]);
        assert_eq!(read_hello(&evil).unwrap().client, "geth[31m/v1");
        assert!(read_hello(&h[..h.len() - 1]).is_none());
        assert!(read_hello(&[0x80]).is_none());
        assert_eq!(read_disconnect(&disconnect(4)), Some(4));
        assert_eq!(read_disconnect(&[0x04]), Some(4), "the bare number some clients send");
        assert_eq!((reason(4), reason(0x99)), ("too many peers", "another reason"));
    }

    #[test]
    fn the_transaction_gossip() {
        // an announcement of three: types, sizes, hashes -- with and without the cell bitmap of eth/72
        let hashes = [[0xa1u8; 32], [0xb2; 32], [0xc3; 32]];
        for with_cells in [false, true] {
            let (mut sizes, mut hs, mut items, mut ann) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for (s, h) in [120u64, 70_000, 5].iter().zip(&hashes) {
                rlp::put_num(*s, &mut sizes);
                rlp::put_bytes(h, &mut hs);
            }
            rlp::put_bytes(&[2, 3, 0], &mut items);
            rlp::put_list(&sizes, &mut items);
            rlp::put_list(&hs, &mut items);
            if with_cells {
                rlp::put_bytes(&[0xff; 16], &mut items);
            }
            rlp::put_list(&items, &mut ann);
            let mut out = vec![Announced { ty: 9, size: 9, hash: [9; 32] }];
            assert!(read_announce(&ann, &mut out));
            assert_eq!(out[1..], [Announced { ty: 2, size: 120, hash: hashes[0] }, Announced { ty: 3, size: 70_000, hash: hashes[1] }, Announced { ty: 0, size: 5, hash: hashes[2] }]);
            // cut short: nothing is added
            let mut out = Vec::new();
            assert!(!read_announce(&ann[..ann.len() - 20], &mut out) && out.is_empty());
        }
        // more types than hashes
        let (mut items, mut bad, mut out) = (Vec::new(), Vec::new(), Vec::new());
        rlp::put_bytes(&[2, 2], &mut items);
        rlp::put_list(&[0x01], &mut items);
        rlp::put_list(&[], &mut items);
        rlp::put_list(&items, &mut bad);
        assert!(!read_announce(&bad, &mut out) && out.is_empty());

        // the request, and its answer: a typed transaction travels as a string, a legacy one as a list
        let req = get_pooled(77, &hashes);
        assert_eq!(request_id(&req), Some(77));
        let (typed, legacy) = (vec![0x02u8, 0xc3, 0x01, 0x02, 0x03], vec![0xc3u8, 0x01, 0x02, 0x03]);
        let (mut txs, mut items, mut pooled, mut plain) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        rlp::put_bytes(&typed, &mut txs);
        txs.extend_from_slice(&legacy);
        rlp::put_num(77, &mut items);
        rlp::put_list(&txs, &mut items);
        rlp::put_list(&items, &mut pooled);
        rlp::put_list(&txs, &mut plain);
        for (msg, with_request, id) in [(&pooled, true, 77), (&plain, false, 0)] {
            let mut got = Vec::new();
            assert_eq!(read_txs(msg, with_request, |t| got.push(t.to_vec())), Some((id, 2)));
            assert_eq!(got, [typed.clone(), legacy.clone()]);
        }
        assert_eq!(read_txs(&empty_reply(5), true, |_| panic!("none")), Some((5, 0)));
        assert_eq!(read_txs(&pooled[..pooled.len() - 1], true, |_| {}), None);
        assert_eq!(request_id(&[0x80]), None);
    }
}
