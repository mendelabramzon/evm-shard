// From cochain at 815eec8 (crates/opp2p/src/wire.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
// Not in cochain's yet (2026-12-24): `endless`, a line of multistream-select whose length never ends, and `FIELDS`, how
// much is made of one message; the topic in a message's id (`op_id`); GRAFT read, IHAVE and PRUNE written.
//! What travels inside libp2p's channel, as much as a gossipsub peer needs that listens and passes on what it checked:
//! unsigned varints, protobuf fields, multistream-select's lines, yamux frames, gossipsub's RPC, and the identity key's
//! protobuf.

// ---- varints and protobuf ----

pub fn put_varint(o: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        o.push(v as u8 | 0x80);
        v >>= 7;
    }
    o.push(v as u8);
}

/// A varint at the head of `b`: (value, its length). None: cut, or longer than ten bytes.
pub fn varint(b: &[u8]) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for (i, &c) in b.iter().enumerate().take(10) {
        v |= ((c & 0x7f) as u64) << (7 * i);
        if c & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

/// Whether `b` begins with a number that no byte more can end: ten bytes, and each says that another follows.
pub fn endless(b: &[u8]) -> bool {
    b.len() >= 10 && b[..10].iter().all(|c| c & 0x80 != 0)
}

/// A protobuf field, length-delimited (wire type 2).
pub fn put_bytes(o: &mut Vec<u8>, field: u32, b: &[u8]) {
    put_varint(o, (field as u64) << 3 | 2);
    put_varint(o, b.len() as u64);
    o.extend_from_slice(b);
}

/// A protobuf field, varint (wire type 0).
pub fn put_uint(o: &mut Vec<u8>, field: u32, v: u64) {
    put_varint(o, (field as u64) << 3);
    put_varint(o, v);
}

/// A protobuf message's fields in order: (field number, the value as bytes for wire type 2, as a number for 0).
pub enum Field<'a> {
    Bytes(u32, &'a [u8]),
    Uint(u32, u64),
}

/// Fields of one message at the most, and ids of one RPC: a field can be two bytes long and takes twelve times that to
/// hold. (gossipsub announces 5,000 ids at a time at the most, and a block is one field.)
const FIELDS: usize = 1 << 16;

/// Every field of a protobuf message. None: it does not read (a fixed32/64 or group field is skipped as it should be), or
/// it has more fields than any honest one.
pub fn fields(mut b: &[u8]) -> Option<Vec<Field<'_>>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        if out.len() >= FIELDS {
            return None;
        }
        let (key, n) = varint(b)?;
        b = &b[n..];
        let (field, wire) = ((key >> 3) as u32, key & 7);
        match wire {
            0 => {
                let (v, n) = varint(b)?;
                b = &b[n..];
                out.push(Field::Uint(field, v));
            }
            2 => {
                let (len, n) = varint(b)?;
                let end = n.checked_add(usize::try_from(len).ok()?)?;
                out.push(Field::Bytes(field, b.get(n..end)?));
                b = &b[end..];
            }
            1 => b = b.get(8..)?,
            5 => b = b.get(4..)?,
            _ => return None,
        }
    }
    Some(out)
}

// ---- identity ----

/// A libp2p public key, as its protobuf (`KeyType` 2 = secp256k1, the compressed key).
pub fn identity_key(pk33: &[u8; 33]) -> Vec<u8> {
    let mut o = Vec::new();
    put_uint(&mut o, 1, 2);
    put_bytes(&mut o, 2, pk33);
    o
}

/// The payload of libp2p's Noise handshake: the identity key and its signature over the Noise static key.
pub fn noise_payload(identity: &[u8], sig: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    put_bytes(&mut o, 1, identity);
    put_bytes(&mut o, 2, sig);
    o
}

/// The identity key a Noise payload carries (its protobuf), if it has one of secp256k1: the compressed key.
pub fn payload_identity(p: &[u8]) -> Option<[u8; 33]> {
    let key = fields(p)?.into_iter().find_map(|f| if let Field::Bytes(1, k) = f { Some(k) } else { None })?;
    let mut ty = None;
    let mut data = None;
    for f in fields(key)? {
        match f {
            Field::Uint(1, t) => ty = Some(t),
            Field::Bytes(2, d) => data = Some(d),
            _ => {}
        }
    }
    (ty == Some(2)).then_some(())?;
    data?.try_into().ok()
}

/// The answer to `/ipfs/id/1.0.0`: who this is, what it speaks.
pub fn identify(identity: &[u8], agent: &str, protocols: &[&str]) -> Vec<u8> {
    let mut o = Vec::new();
    put_bytes(&mut o, 1, identity);
    for p in protocols {
        put_bytes(&mut o, 3, p.as_bytes());
    }
    put_bytes(&mut o, 5, b"ipfs/0.1.0");
    put_bytes(&mut o, 6, agent.as_bytes());
    o
}

// ---- multistream-select 1.0 ----

pub const MSS: &str = "/multistream/1.0.0";

/// One line of multistream-select: its length (a varint, the newline counted), the text, a newline.
pub fn mss_line(o: &mut Vec<u8>, text: &str) {
    put_varint(o, text.len() as u64 + 1);
    o.extend_from_slice(text.as_bytes());
    o.push(b'\n');
}

/// The line at the head of `b`: (its text, bytes used). None: not whole yet; Some(Err): not a line.
pub fn mss_take(b: &[u8]) -> Option<Result<(String, usize), ()>> {
    let Some((len, n)) = varint(b) else { return endless(b).then_some(Err(())) };
    if len == 0 || len > 1024 {
        return Some(Err(()));
    }
    let end = n + len as usize;
    let line = b.get(n..end)?;
    if line.last() != Some(&b'\n') {
        return Some(Err(()));
    }
    Some(String::from_utf8(line[..line.len() - 1].to_vec()).map(|s| (s, end)).map_err(|_| ()))
}

// ---- yamux ----

pub const Y_DATA: u8 = 0;
pub const Y_WINDOW: u8 = 1;
pub const Y_PING: u8 = 2;
pub const Y_GOAWAY: u8 = 3;
pub const SYN: u16 = 1;
pub const ACK: u16 = 2;
pub const FIN: u16 = 4;
pub const RST: u16 = 8;
/// A stream's window when it opens.
pub const WINDOW: u32 = 256 << 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YHead {
    pub ty: u8,
    pub flags: u16,
    pub stream: u32,
    pub len: u32,
}

pub fn y_frame(o: &mut Vec<u8>, ty: u8, flags: u16, stream: u32, len: u32, data: &[u8]) {
    o.push(0);
    o.push(ty);
    o.extend_from_slice(&flags.to_be_bytes());
    o.extend_from_slice(&stream.to_be_bytes());
    o.extend_from_slice(&len.to_be_bytes());
    o.extend_from_slice(data);
}

/// A yamux header (12 bytes). None: not version 0, or a type there is not.
pub fn y_head(b: &[u8; 12]) -> Option<YHead> {
    if b[0] != 0 || b[1] > Y_GOAWAY {
        return None;
    }
    Some(YHead { ty: b[1], flags: u16::from_be_bytes([b[2], b[3]]), stream: u32::from_be_bytes(b[4..8].try_into().unwrap()), len: u32::from_be_bytes(b[8..12].try_into().unwrap()) })
}

// ---- gossipsub ----

/// An RPC that subscribes to `topics` and asks to be in each one's mesh.
pub fn rpc_subscribe(topics: &[String]) -> Vec<u8> {
    rpc_subscribe_lazy(topics, &[])
}

/// An RPC that subscribes to `topics` and asks to be in each one's mesh, and subscribes to `lazy` without asking:
/// their messages come when asked for (IHAVE -> IWANT), with no duty to pass them on.
pub fn rpc_subscribe_lazy(topics: &[String], lazy: &[String]) -> Vec<u8> {
    let mut o = Vec::new();
    for t in topics.iter().chain(lazy) {
        let mut sub = Vec::new();
        put_uint(&mut sub, 1, 1);
        put_bytes(&mut sub, 2, t.as_bytes());
        put_bytes(&mut o, 1, &sub);
    }
    let mut control = Vec::new();
    for t in topics {
        let mut g = Vec::new();
        put_bytes(&mut g, 1, t.as_bytes());
        put_bytes(&mut control, 3, &g);
    }
    put_bytes(&mut o, 3, &control);
    o
}

/// An RPC that asks again to be in each topic's mesh (after a peer took us out of it and its backoff ran out).
pub fn rpc_graft(topics: &[String]) -> Vec<u8> {
    let mut control = Vec::new();
    for t in topics {
        let mut g = Vec::new();
        put_bytes(&mut g, 1, t.as_bytes());
        put_bytes(&mut control, 3, &g);
    }
    let mut o = Vec::new();
    put_bytes(&mut o, 3, &control);
    o
}

/// An RPC that publishes messages, as `StrictNoSign` wants them: a topic and data, no author, number or signature.
pub fn rpc_publish(msgs: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut o = Vec::new();
    for (topic, data) in msgs {
        let mut m = Vec::with_capacity(data.len() + topic.len() + 16);
        put_bytes(&mut m, 2, data);
        put_bytes(&mut m, 4, topic);
        put_bytes(&mut o, 2, &m);
    }
    o
}

/// An RPC that asks for messages by their ids.
pub fn rpc_iwant(ids: &[Vec<u8>]) -> Vec<u8> {
    let mut w = Vec::new();
    for id in ids {
        put_bytes(&mut w, 1, id);
    }
    let mut control = Vec::new();
    put_bytes(&mut control, 2, &w);
    let mut o = Vec::new();
    put_bytes(&mut o, 3, &control);
    o
}

/// An RPC that says which messages are held, by their topics: who has one of them not asks for it (IWANT).
pub fn rpc_ihave(held: &[(Vec<u8>, Vec<[u8; 20]>)]) -> Vec<u8> {
    let mut control = Vec::new();
    for (topic, ids) in held {
        let mut h = Vec::new();
        put_bytes(&mut h, 1, topic);
        ids.iter().for_each(|id| put_bytes(&mut h, 2, id));
        put_bytes(&mut control, 1, &h);
    }
    let mut o = Vec::new();
    put_bytes(&mut o, 3, &control);
    o
}

/// An RPC that says no to a GRAFT, topic by topic: not to be asked again for `backoff` seconds.
pub fn rpc_prune(topics: &[Vec<u8>], backoff: u64) -> Vec<u8> {
    let mut control = Vec::new();
    for t in topics {
        let mut p = Vec::new();
        put_bytes(&mut p, 1, t);
        put_uint(&mut p, 3, backoff);
        put_bytes(&mut control, 4, &p);
    }
    let mut o = Vec::new();
    put_bytes(&mut o, 3, &control);
    o
}

/// What an RPC from a peer holds, as far as a listener cares.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Rpc<'a> {
    /// Messages: (topic, data).
    pub publish: Vec<(&'a [u8], &'a [u8])>,
    /// Ids it has (IHAVE).
    pub ihave: Vec<&'a [u8]>,
    /// Ids it asks us for (IWANT).
    pub iwant: Vec<&'a [u8]>,
    /// Its subscriptions: (subscribed, topic).
    pub subs: Vec<(bool, &'a [u8])>,
    /// Topics it wants to be in our mesh of, and has us in its own (GRAFT).
    pub graft: Vec<&'a [u8]>,
    /// Topics it took us out of the mesh of (PRUNE).
    pub prune: Vec<&'a [u8]>,
    /// The longest a PRUNE asked us to wait before asking again (seconds; 0: none said).
    pub backoff: u64,
}

pub fn rpc_read(b: &[u8]) -> Option<Rpc<'_>> {
    let mut r = Rpc::default();
    for f in fields(b)? {
        match f {
            Field::Bytes(1, s) => {
                let (mut on, mut topic) = (false, None);
                for x in fields(s)? {
                    match x {
                        Field::Uint(1, v) => on = v != 0,
                        Field::Bytes(2, t) => topic = Some(t),
                        _ => {}
                    }
                }
                if let Some(t) = topic {
                    r.subs.push((on, t));
                }
            }
            Field::Bytes(2, m) => {
                let (mut topic, mut data) = (None, None);
                for x in fields(m)? {
                    match x {
                        Field::Bytes(4, t) => topic = Some(t),
                        Field::Bytes(2, d) => data = Some(d),
                        _ => {}
                    }
                }
                r.publish.push((topic.unwrap_or(b""), data.unwrap_or(b"")));
            }
            Field::Bytes(3, c) => {
                for x in fields(c)? {
                    match x {
                        Field::Bytes(1, ih) => {
                            for y in fields(ih)? {
                                if let Field::Bytes(2, id) = y {
                                    r.ihave.push(id);
                                }
                            }
                        }
                        Field::Bytes(2, iw) => {
                            for y in fields(iw)? {
                                if let Field::Bytes(1, id) = y {
                                    r.iwant.push(id);
                                }
                            }
                        }
                        Field::Bytes(3, gr) => {
                            for y in fields(gr)? {
                                if let Field::Bytes(1, t) = y {
                                    r.graft.push(t);
                                }
                            }
                        }
                        Field::Bytes(4, pr) => {
                            for y in fields(pr)? {
                                match y {
                                    Field::Bytes(1, t) => r.prune.push(t),
                                    Field::Uint(3, b) => r.backoff = r.backoff.max(b),
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                    if r.ihave.len() + r.iwant.len() + r.graft.len() + r.prune.len() > FIELDS {
                        return None;
                    }
                }
            }
            _ => {}
        }
    }
    Some(r)
}

/// An OP Stack gossip message's id: SHA-256 of a domain, the topic (its length before it, eight bytes, the lowest first) and
/// the message's data, snappy undone where it can be; its first 20 bytes. So op-node makes them, and Base's own client since
/// May 2026. (An id without the topic is nobody's: what a peer announces would never be known for what is held, and be
/// asked for again each time.)
pub fn op_id(topic: &[u8], data: &[u8], max: usize) -> [u8; 20] {
    use sha2::{Digest, Sha256};
    let plain = snap::raw::decompress_len(data).ok().filter(|n| *n <= max).and_then(|_| snap::raw::Decoder::new().decompress_vec(data).ok());
    let (domain, body) = plain.as_ref().map_or(([0u8, 0, 0, 0], data), |p| ([1, 0, 0, 0], p));
    let h = Sha256::new().chain_update(domain).chain_update((topic.len() as u64).to_le_bytes()).chain_update(topic).chain_update(body).finalize();
    h[..20].try_into().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_and_fields_both_ways() {
        for v in [0u64, 1, 127, 128, 300, 16_384, u32::MAX as u64, u64::MAX] {
            let mut o = Vec::new();
            put_varint(&mut o, v);
            assert_eq!(varint(&o), Some((v, o.len())));
            assert_eq!(varint(&o[..o.len() - 1]), None, "cut");
        }
        let mut m = Vec::new();
        put_uint(&mut m, 1, 2);
        put_bytes(&mut m, 2, b"abc");
        let f = fields(&m).unwrap();
        assert!(matches!(f[0], Field::Uint(1, 2)) && matches!(f[1], Field::Bytes(2, b"abc")));
        assert!(fields(&m[..m.len() - 1]).is_none());
    }

    #[test]
    fn an_identity_key_is_read_back_from_a_noise_payload() {
        let pk = [2u8; 33];
        let p = noise_payload(&identity_key(&pk), b"sig");
        assert_eq!(payload_identity(&p), Some(pk));
        assert_eq!(&identity_key(&pk)[..4], &[0x08, 0x02, 0x12, 33], "KeyType secp256k1, 33 bytes");
    }

    #[test]
    fn multistream_lines() {
        let mut o = Vec::new();
        mss_line(&mut o, MSS);
        mss_line(&mut o, "/noise");
        assert_eq!(&o[..20], b"\x13/multistream/1.0.0\n");
        let (a, n) = mss_take(&o).unwrap().unwrap();
        let (b, m) = mss_take(&o[n..]).unwrap().unwrap();
        assert_eq!((a.as_str(), b.as_str(), n + m), (MSS, "/noise", o.len()));
        assert!(mss_take(&o[..5]).is_none(), "not whole");
        assert!(mss_take(b"\x03ab!").unwrap().is_err(), "no newline");
    }

    #[test]
    fn yamux_frames() {
        let mut o = Vec::new();
        y_frame(&mut o, Y_WINDOW, SYN, 1, 0, &[]);
        y_frame(&mut o, Y_DATA, 0, 1, 3, b"abc");
        assert_eq!(y_head(o[..12].try_into().unwrap()), Some(YHead { ty: Y_WINDOW, flags: SYN, stream: 1, len: 0 }));
        assert_eq!(y_head(o[12..24].try_into().unwrap()), Some(YHead { ty: Y_DATA, flags: 0, stream: 1, len: 3 }));
        assert_eq!(&o[24..], b"abc");
        let mut bad = [0u8; 12];
        bad[0] = 1;
        assert_eq!(y_head(&bad), None);
    }

    #[test]
    fn gossipsub_rpcs() {
        let topics = vec!["/optimism/8453/3/blocks".to_string()];
        let sub = rpc_subscribe(&topics);
        // read back as a peer would: one subscription, one graft
        let f = fields(&sub).unwrap();
        assert_eq!(f.iter().filter(|x| matches!(x, Field::Bytes(1, _))).count(), 1);
        assert_eq!(f.iter().filter(|x| matches!(x, Field::Bytes(3, _))).count(), 1);
        // a peer's RPC: a message and an IHAVE of two ids, a PRUNE
        let mut msg = Vec::new();
        put_bytes(&mut msg, 2, b"payload");
        put_bytes(&mut msg, 4, topics[0].as_bytes());
        let mut ih = Vec::new();
        put_bytes(&mut ih, 1, topics[0].as_bytes());
        put_bytes(&mut ih, 2, b"id-1");
        put_bytes(&mut ih, 2, b"id-2");
        let mut pr = Vec::new();
        put_bytes(&mut pr, 1, topics[0].as_bytes());
        let mut control = Vec::new();
        put_bytes(&mut control, 1, &ih);
        put_bytes(&mut control, 4, &pr);
        let mut rpc = Vec::new();
        put_bytes(&mut rpc, 2, &msg);
        put_bytes(&mut rpc, 3, &control);
        let r = rpc_read(&rpc).unwrap();
        assert_eq!(r.publish, vec![(topics[0].as_bytes(), &b"payload"[..])]);
        assert_eq!(r.ihave, vec![&b"id-1"[..], b"id-2"]);
        assert_eq!(r.prune, vec![topics[0].as_bytes()]);
        // a graft alone is the subscription's control part; a PRUNE's backoff is read (the longest of them)
        assert!(rpc_subscribe(&topics).ends_with(&rpc_graft(&topics)));
        let mut control = Vec::new();
        for (t, b) in [(&topics[0], 30u64), (&topics[0], 120)] {
            let mut pr = Vec::new();
            put_bytes(&mut pr, 1, t.as_bytes());
            put_uint(&mut pr, 3, b);
            put_bytes(&mut control, 4, &pr);
        }
        let mut rpc = Vec::new();
        put_bytes(&mut rpc, 3, &control);
        let r = rpc_read(&rpc).unwrap();
        assert_eq!((r.prune.len(), r.backoff), (2, 120));
        let w = rpc_iwant(&[b"id-1".to_vec()]);
        assert!(fields(&w).is_some());
        // an announcement of many ids is read; one of millions, all in one or in many, is not
        let ids = |n: usize, empty: bool| {
            let mut ih = Vec::new();
            (0..n).for_each(|_| put_bytes(&mut ih, 2, if empty { b"" } else { b"0123456789abcdefghij" }));
            ih
        };
        let rpc_of = |parts: usize, ih: &[u8]| {
            let (mut control, mut rpc) = (Vec::new(), Vec::new());
            (0..parts).for_each(|_| put_bytes(&mut control, 1, ih));
            put_bytes(&mut rpc, 3, &control);
            rpc
        };
        assert_eq!(rpc_read(&rpc_of(10, &ids(5000, false))).map(|r| r.ihave.len()), Some(50_000));
        assert!(rpc_read(&rpc_of(1, &ids(2_000_000, true))).is_none() && rpc_read(&rpc_of(100, &ids(5000, true))).is_none());
        // what is said of messages held, of a GRAFT of the peer's, and of a no to one, read back
        let held = vec![(topics[0].clone().into_bytes(), vec![[7u8; 20], [8; 20]])];
        assert_eq!(rpc_read(&rpc_ihave(&held)).unwrap().ihave, vec![&[7u8; 20][..], &[8; 20]]);
        assert_eq!(rpc_read(&sub).unwrap().graft, vec![topics[0].as_bytes()]);
        let no = rpc_prune(&[b"a".to_vec(), b"b".to_vec()], 60);
        assert_eq!(rpc_read(&no).map(|r| (r.prune, r.backoff, r.graft.len())), Some((vec![&b"a"[..], b"b"], 60, 0)));
    }

    /// The first value is that of the test of Base's own client (`compute_message_id`, tag v1.7.0).
    #[test]
    fn an_id_is_made_of_the_topic_and_of_what_is_packed() {
        let pack = |b: &[u8]| snap::raw::Encoder::new().compress_vec(b).unwrap();
        let theirs = [0xad, 0xbe, 0x54, 0x7b, 0x27, 0xf4, 0x12, 0x94, 0xa0, 0x8a, 0x09, 0x21, 0x0a, 0x5e, 0x85, 0x31, 0xe8, 0x3c, 0xdc, 0x16];
        assert_eq!(op_id(b"test", &pack(&[1, 2, 3, 4, 5]), 10 << 20), theirs);
        let id = |topic: &[u8], data: &[u8]| op_id(topic, data, 1 << 20);
        assert_ne!(id(b"a", &pack(b"block")), id(b"b", &pack(b"block")), "another topic's");
        // (what is no snappy, or larger than any message undone, goes as it came, and under a domain of its own)
        assert_ne!(id(b"a", b"\xffnot snappy"), id(b"a", &pack(b"\xffnot snappy")));
        assert_ne!(op_id(b"a", &pack(&[0; 100]), 99), op_id(b"a", &pack(&[0; 100]), 100));
    }
}
