// From cochain at 303ee32 (crates/devp2p/src/nodes.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! Where peers come from: a node's address as an `enode://` URL or a node record (ENR), and the public lists of
//! records that are published through DNS (EIP-1459, `discovery/dnsdisc.md` of the specification).
//!
//! A DNS node list is a tree of TXT records: the root at the list's name (`enrtree-root:v1 e=<hash> ...`), branches
//! (`enrtree-branch:<hash>,<hash>,...`) and leaves (`enr:<record>`) at `<hash>.<name>`. Walking it needs nothing but
//! a resolver -- no UDP port of our own, no node table: the lightest way to a few hundred candidates. The root's
//! signature is NOT checked here: a forged list could only waste connections (every peer proves its own key in the
//! handshake, and what is taken from it is checked by its hash).

use secp256k1::PublicKey;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub key: PublicKey,
    /// Where it takes connections (TCP).
    pub addr: SocketAddrV4,
    /// Its port for discovery (UDP): its record's, else the TCP port.
    pub udp: u16,
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let mut b = Vec::new();
    shard_base::put::unhex(s.as_bytes(), &mut b).then_some(b)
}

impl Node {
    /// The node as a URL: `enode://<128 hex digits>@<ipv4>:<port>`.
    pub fn enode(&self) -> String {
        let mut o = b"enode://".to_vec();
        shard_base::put::put_hex_bare(&mut o, &crate::ecies::pub64(&self.key));
        format!("{}@{}", String::from_utf8_lossy(&o), self.addr)
    }
}

/// `enode://<128 hex digits>@<ipv4>:<port>[?discport=N]` (anything else after the port is not read).
pub fn from_enode(url: &str) -> Option<Node> {
    let rest = url.trim().strip_prefix("enode://")?;
    let (id, at) = rest.split_once('@')?;
    let (at, query) = at.split_once('?').map_or((at, ""), |(a, q)| (a, q));
    let addr: SocketAddrV4 = at.split('/').next()?.parse().ok()?;
    let udp = query.split('&').find_map(|kv| kv.strip_prefix("discport=")).and_then(|p| p.parse().ok()).unwrap_or(addr.port());
    Some(Node { key: crate::ecies::from_pub64(&unhex(id)?)?, addr, udp })
}

/// Whether an address READ FROM A LIST is one to dial: a public IPv4 address, and a port no system service sits on.
/// A list is somebody else's words (and DNS can be made to say anything): a listener that dialled whatever it names
/// could be pointed at its own machine, its own network, a cloud's metadata address.
pub fn dialable(a: &SocketAddrV4) -> bool {
    let (ip, o) = (a.ip(), a.ip().octets());
    let special = ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() || ip.is_documentation()
        || o[0] == 0 // "this network"
        || (o[0] == 100 && o[1] & 0xc0 == 64) // carrier-grade NAT, 100.64/10
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // protocol assignments, 192.0.0/24
        || (o[0] == 198 && o[1] & 0xfe == 18) // benchmarking, 198.18/15
        || o[0] >= 240; // reserved
    a.port() >= 1024 && !special
}

/// URL-safe base64 without padding, as a record is written.
fn base64url(s: &str) -> Option<Vec<u8>> {
    let (mut out, mut acc, mut bits) = (Vec::with_capacity(s.len() * 3 / 4), 0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            b'=' => continue,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// A node record's text (`enr:<base64>`): the key and the IPv4 address with its TCP port, if it has all three.
/// The record is `[signature, seq, key, value, key, value ..]`; its signature is not checked (see the module's words).
pub fn from_enr(text: &str) -> Option<Node> {
    use shard_base::rlp;
    let raw = base64url(text.trim().strip_prefix("enr:")?)?;
    let (list, _) = rlp::item(&raw)?;
    if !list.list {
        return None;
    }
    let mut f = list.body;
    rlp::take(&mut f)?; // the signature
    rlp::take(&mut f)?; // the sequence number
    let (mut key, mut ip, mut tcp, mut udp) = (None, None, None, None);
    while !f.is_empty() {
        let k = rlp::take(&mut f)?.bytes()?;
        let v = rlp::take(&mut f)?;
        match k {
            b"secp256k1" => key = PublicKey::from_slice(v.bytes()?).ok(),
            b"ip" => ip = v.bytes().and_then(|b| <[u8; 4]>::try_from(b).ok()).map(Ipv4Addr::from),
            b"tcp" => tcp = v.uint().and_then(|p| u16::try_from(p).ok()),
            b"udp" => udp = v.uint().and_then(|p| u16::try_from(p).ok()),
            _ => {}
        }
    }
    let addr = SocketAddrV4::new(ip?, tcp.filter(|p| *p != 0)?);
    Some(Node { key: key?, addr, udp: udp.filter(|p| *p != 0).unwrap_or(addr.port()) })
}

/// The resolvers this machine uses (the `nameserver`s of /etc/resolv.conf), or a public one.
pub fn resolvers() -> Vec<SocketAddr> {
    let mut v: Vec<SocketAddr> = std::fs::read_to_string("/etc/resolv.conf")
        .map(|t| t.lines().filter_map(|l| l.trim().strip_prefix("nameserver")).filter_map(|x| x.trim().parse::<std::net::IpAddr>().ok()).map(|ip| SocketAddr::new(ip, 53)).collect())
        .unwrap_or_default();
    if v.is_empty() {
        v.push("1.1.1.1:53".parse().unwrap());
    }
    v
}

fn query(name: &str, id: u16) -> Option<Vec<u8>> {
    // header: id, "recursion desired", one question. A plain question, no EDNS: a record of a node list is made to
    // fit the 512 bytes of a plain answer (a cut one is asked again over TCP)
    let mut q = vec![(id >> 8) as u8, id as u8, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 16, 0, 1]); // the root, TXT, IN
    Some(q)
}

#[derive(Debug, PartialEq, Eq)]
enum Answer {
    /// The first TXT record, its strings joined.
    Text(String),
    /// Cut to fit a datagram: to be asked over TCP.
    Cut,
    /// The name is not there, or has no TXT record: asking again changes nothing.
    NoName,
    /// The resolver failed (its code): worth asking again, or asking another.
    Failed(u8),
}

/// None: these bytes are no answer to the question `id`.
fn read_answer(m: &[u8], id: u16) -> Option<Answer> {
    if m.len() < 12 || m[0] != (id >> 8) as u8 || m[1] != id as u8 || m[2] & 0x80 == 0 {
        return None;
    }
    if m[2] & 0x02 != 0 {
        return Some(Answer::Cut);
    }
    match m[3] & 0x0f {
        0 => {}
        3 => return Some(Answer::NoName),
        code => return Some(Answer::Failed(code)),
    }
    let (questions, answers) = (u16::from_be_bytes([m[4], m[5]]), u16::from_be_bytes([m[6], m[7]]));
    // a name: labels to a zero, or a pointer (two bytes) that ends it
    let skip_name = |mut i: usize| -> Option<usize> {
        loop {
            let l = *m.get(i)? as usize;
            if l == 0 {
                return Some(i + 1);
            }
            if l & 0xc0 == 0xc0 {
                return Some(i + 2);
            }
            i += 1 + l;
        }
    };
    let mut i = 12;
    for _ in 0..questions {
        i = skip_name(i)? + 4;
    }
    for _ in 0..answers {
        i = skip_name(i)?;
        let h = m.get(i..i + 10)?;
        let (ty, len) = (u16::from_be_bytes([h[0], h[1]]), u16::from_be_bytes([h[8], h[9]]) as usize);
        let data = m.get(i + 10..i + 10 + len)?;
        i += 10 + len;
        if ty != 16 {
            continue;
        }
        let (mut text, mut j) = (Vec::new(), 0);
        while j < data.len() {
            let l = data[j] as usize;
            text.extend_from_slice(data.get(j + 1..j + 1 + l)?);
            j += 1 + l;
        }
        return Some(Answer::Text(String::from_utf8_lossy(&text).into_owned()));
    }
    Some(Answer::NoName)
}

/// One question to one resolver: UDP, and TCP if the answer is cut.
fn ask(q: &[u8], id: u16, resolver: SocketAddr) -> std::io::Result<Answer> {
    let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "not a DNS answer");
    let wait = Duration::from_secs(2);
    let s = UdpSocket::bind(if resolver.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
    s.set_read_timeout(Some(wait))?;
    s.connect(resolver)?;
    s.send(q)?;
    let mut buf = [0u8; 4096];
    let n = s.recv(&mut buf)?;
    match read_answer(&buf[..n], id).ok_or_else(bad)? {
        Answer::Cut => {}
        a => return Ok(a),
    }
    let mut t = TcpStream::connect_timeout(&resolver, wait)?;
    t.set_read_timeout(Some(wait))?;
    t.set_write_timeout(Some(wait))?;
    t.write_all(&(q.len() as u16).to_be_bytes())?;
    t.write_all(q)?;
    let mut len = [0u8; 2];
    t.read_exact(&mut len)?;
    let mut m = vec![0u8; u16::from_be_bytes(len) as usize];
    t.read_exact(&mut m)?;
    read_answer(&m, id).ok_or_else(bad)
}

/// How often a name is asked for before it is given up, and the pauses between (ms).
const PAUSES: [u64; 5] = [20, 100, 200, 400, 400];

/// The TXT record of `name`, asked of `resolvers`: each one twice in turn, until one answers.
///
/// Asked again because a resolver met in the field (a cloud provider's own) answers "server failure" to the first
/// question about a name it has not cached, and answers the second: without the second question a walk of a node
/// list ends at its root.
pub fn txt(name: &str, resolvers: &[SocketAddr]) -> std::io::Result<String> {
    let mut idb = [0u8; 2];
    crate::ecies::random(&mut idb);
    let id = u16::from_be_bytes(idb);
    let q = query(name, id).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a name"))?;
    let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, "no resolver");
    for attempt in 0..=PAUSES.len() {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(PAUSES[attempt - 1]));
        }
        let Some(resolver) = resolvers.get(attempt / 2 % resolvers.len().max(1)) else { break };
        last = match ask(&q, id, *resolver) {
            Ok(Answer::Text(t)) => return Ok(t),
            Ok(Answer::NoName) => return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no such name")),
            Ok(Answer::Failed(code)) => std::io::Error::other(format!("the resolver answered with error {code}")),
            Ok(Answer::Cut) => std::io::Error::new(std::io::ErrorKind::InvalidData, "an answer cut over TCP too"),
            Err(e) => e,
        };
    }
    Err(last)
}

/// The name of a list: `enrtree://<key>@<name>` (the key is not used: see the module's words).
pub fn tree_name(url: &str) -> Option<&str> {
    url.trim().strip_prefix("enrtree://")?.split_once('@').map(|(_, name)| name)
}

/// Walks the node list at `name` in a random order, handing every node found to `each` (those of them that are
/// [`dialable`]), until `want` of them were found or `queries` TXT records were asked for. `lookup` is the resolver (a test hands in a table). Returns how
/// many nodes it found.
pub fn walk(name: &str, want: usize, queries: usize, lookup: &mut dyn FnMut(&str) -> std::io::Result<String>, each: &mut dyn FnMut(Node)) -> std::io::Result<usize> {
    let root = lookup(name)?;
    let e = root
        .strip_prefix("enrtree-root:v1")
        .and_then(|r| r.split_whitespace().find_map(|x| x.strip_prefix("e=")))
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "not the root of a node list"))?;
    let (mut todo, mut seen, mut asked) = (vec![e.to_string()], std::collections::HashSet::new(), 1);
    while let Some(h) = todo.pop() {
        if seen.len() >= want || asked >= queries {
            break;
        }
        // a hash is a DNS label of base32 letters: anything else is not followed
        if h.is_empty() || h.len() > 63 || !h.bytes().all(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        asked += 1;
        let Ok(rec) = lookup(&format!("{h}.{name}")) else { continue };
        if let Some(children) = rec.strip_prefix("enrtree-branch:") {
            let mut kids: Vec<String> = children.split(',').map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect();
            // a random order: every walk sees another part of the list
            let mut r = vec![0u8; kids.len()];
            crate::ecies::random(&mut r);
            for i in (1..kids.len()).rev() {
                kids.swap(i, r[i] as usize % (i + 1));
            }
            todo.extend(kids);
        } else if let Some(n) = from_enr(&rec) {
            if dialable(&n.addr) && seen.insert(n.key.serialize()) {
                each(n);
            }
        }
    }
    Ok(seen.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use shard_base::rlp;
    use std::collections::HashMap;

    /// A record of a node at `ip:port`, as text (its signature and sequence number are whatever: not read).
    fn enr(key: &PublicKey, ip: Option<[u8; 4]>, tcp: Option<u64>) -> String {
        let (mut items, mut out) = (Vec::new(), Vec::new());
        rlp::put_bytes(&[7u8; 64], &mut items);
        rlp::put_num(3, &mut items);
        rlp::put_bytes(b"eth", &mut items);
        rlp::put_list(&[0xc0], &mut items); // (a value that is a list: skipped whole)
        rlp::put_bytes(b"id", &mut items);
        rlp::put_bytes(b"v4", &mut items);
        if let Some(ip) = ip {
            rlp::put_bytes(b"ip", &mut items);
            rlp::put_bytes(&ip, &mut items);
        }
        rlp::put_bytes(b"secp256k1", &mut items);
        rlp::put_bytes(&key.serialize(), &mut items);
        if let Some(p) = tcp {
            rlp::put_bytes(b"tcp", &mut items);
            rlp::put_num(p, &mut items);
        }
        rlp::put_list(&items, &mut out);
        // base64url, no padding
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut s = String::from("enr:");
        for c in out.chunks(3) {
            let v = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for k in 0..=c.len() {
                s.push(A[(v >> (18 - 6 * k) & 63) as usize] as char);
            }
        }
        s
    }

    fn key(n: u8) -> PublicKey {
        PublicKey::from_secret_key(crate::ecies::secp(), &secp256k1::SecretKey::from_slice(&[n; 32]).unwrap())
    }

    #[test]
    fn a_node_is_read_from_its_record_and_from_its_url() {
        let k = key(1);
        let n = from_enr(&enr(&k, Some([10, 1, 2, 3]), Some(30303))).unwrap();
        assert_eq!(n, Node { key: k, addr: "10.1.2.3:30303".parse().unwrap(), udp: 30303 });
        // a URL's discovery port, when it names one
        let url = format!("{}?discport=30301", n.enode());
        assert_eq!(from_enode(&url).unwrap().udp, 30301);
        assert_eq!(from_enode(&n.enode()).unwrap(), n);
        // a record with no address, no port, or port zero is no candidate
        assert!(from_enr(&enr(&k, None, Some(30303))).is_none());
        assert!(from_enr(&enr(&k, Some([10, 1, 2, 3]), None)).is_none());
        assert!(from_enr(&enr(&k, Some([10, 1, 2, 3]), Some(0))).is_none());
        assert!(from_enr("enr:!!!").is_none() && from_enr("enr:").is_none() && from_enr("nothing").is_none());
        // the same node as a URL
        let hex: String = crate::ecies::pub64(&k).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(n.enode(), format!("enode://{hex}@10.1.2.3:30303"));
        assert_eq!(from_enode(&n.enode()), Some(n.clone()));
        assert_eq!(from_enode(&format!(" enode://{hex}@10.1.2.3:30303?discport=30301\n")), Some(Node { udp: 30301, ..n }));
        assert!(from_enode(&format!("enode://{}@10.1.2.3:30303", &hex[2..])).is_none());
        assert!(from_enode(&format!("enode://{hex}@10.1.2.3")).is_none());
        assert_eq!(tree_name("enrtree://AKA3AM6LPBYEUDMVNU3BSVQJ5AD45Y7YPOHJLEF6W26QOE4VTUDPE@all.mainnet.ethdisco.net"), Some("all.mainnet.ethdisco.net"));
        assert_eq!(tree_name("all.mainnet.ethdisco.net"), None);
    }

    #[test]
    fn an_address_from_a_list_is_dialled_only_if_it_is_public() {
        let ok = |s: &str| dialable(&s.parse().unwrap());
        assert!(ok("45.33.0.1:30303") && ok("8.8.8.8:1024") && ok("172.15.0.1:30303") && ok("100.128.0.1:30303"));
        for no in ["127.0.0.1:30303", "10.1.2.3:30303", "172.16.0.1:30303", "172.31.255.1:30303", "192.168.1.1:30303", "169.254.169.254:30303", "100.64.0.1:30303", "100.127.255.1:30303", "0.1.2.3:30303", "224.0.0.1:30303", "255.255.255.255:30303", "240.0.0.1:30303", "192.0.2.1:30303", "198.18.0.1:30303", "192.0.0.1:30303", "45.33.0.1:22", "45.33.0.1:1023", "45.33.0.1:0"] {
            assert!(!ok(no), "{no}");
        }
    }

    #[test]
    fn a_node_list_is_walked_to_its_leaves() {
        // a root, two branches, five leaves (one of them twice, one not a record, one name that does not resolve)
        let mut t: HashMap<String, String> = HashMap::new();
        t.insert("nodes.test".into(), "enrtree-root:v1 e=ROOT l=LINKS seq=7 sig=AAAA".into());
        t.insert("ROOT.nodes.test".into(), "enrtree-branch:BRA,BRB,GONE".into());
        t.insert("BRA.nodes.test".into(), "enrtree-branch:L1,L2,L3".into());
        t.insert("BRB.nodes.test".into(), "enrtree-branch:L4,L1,JUNK,HOME,LAN,SSH".into());
        for (i, l) in ["L1", "L2", "L3", "L4"].iter().enumerate() {
            t.insert(format!("{l}.nodes.test"), enr(&key(i as u8 + 1), Some([45, 33, 0, i as u8 + 1]), Some(30303)));
        }
        // records that name this machine, a private network, a system service: read, and never handed on
        t.insert("HOME.nodes.test".into(), enr(&key(11), Some([127, 0, 0, 1]), Some(30303)));
        t.insert("LAN.nodes.test".into(), enr(&key(12), Some([10, 0, 0, 5]), Some(30303)));
        t.insert("SSH.nodes.test".into(), enr(&key(13), Some([45, 33, 0, 9]), Some(22)));
        t.insert("JUNK.nodes.test".into(), "enrtree://KEY@elsewhere.test".into());
        let asked = std::cell::Cell::new(0);
        let mut lookup = |n: &str| {
            asked.set(asked.get() + 1);
            t.get(n).cloned().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such name"))
        };
        let mut addrs: Vec<String> = Vec::new();
        assert_eq!(walk("nodes.test", 100, 100, &mut lookup, &mut |n| addrs.push(n.addr.to_string())).unwrap(), 4);
        addrs.sort();
        assert_eq!(addrs, ["45.33.0.1:30303", "45.33.0.2:30303", "45.33.0.3:30303", "45.33.0.4:30303"], "each node once");
        // it stops at what was wanted, and at the budget of questions
        assert_eq!(walk("nodes.test", 2, 100, &mut lookup, &mut |_| {}).unwrap(), 2);
        asked.set(0);
        let few = walk("nodes.test", 100, 4, &mut lookup, &mut |_| {}).unwrap();
        assert!(asked.get() <= 4 && few <= 2, "{} questions, {few} nodes", asked.get());
        // what is not a list
        t.insert("plain.test".into(), "v=spf1 -all".into());
        let mut lookup = |n: &str| t.get(n).cloned().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such name"));
        assert!(walk("plain.test", 10, 10, &mut lookup, &mut |_| {}).is_err());
        assert!(walk("nowhere.test", 10, 10, &mut lookup, &mut |_| {}).is_err());
    }

    /// A resolver on this machine: its k-th question is answered by `script(k)` -- a record's text, "" for "no such
    /// name", None for "server failure". The count of questions it was asked comes back with its address.
    fn fake(script: impl Fn(usize) -> Option<&'static str> + Send + 'static) -> (SocketAddr, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::Ordering::SeqCst;
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = s.local_addr().unwrap();
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = asked.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            while let Ok((len, from)) = s.recv_from(&mut buf) {
                let mut m = buf[..len].to_vec();
                m[2] = 0x81;
                match script(n.fetch_add(1, SeqCst)) {
                    None => m[3] = 0x82,
                    Some("") => m[3] = 0x83,
                    Some(t) => {
                        (m[3], m[7]) = (0x80, 1);
                        m.extend_from_slice(&[0xc0, 12, 0, 16, 0, 1, 0, 0, 0, 60, 0, t.len() as u8 + 1, t.len() as u8]);
                        m.extend_from_slice(t.as_bytes());
                    }
                }
                let _ = s.send_to(&m, from);
            }
        });
        (addr, asked)
    }

    #[test]
    fn a_resolver_that_fails_is_asked_again_and_then_another_is() {
        use std::sync::atomic::Ordering::SeqCst;
        // "server failure" to the first question, the record to the second: what a walk met in the field
        let (once, asked) = fake(|k| if k == 0 { None } else { Some("enrtree-branch:A,B") });
        assert_eq!(txt("x.nodes.test", &[once]).unwrap(), "enrtree-branch:A,B");
        assert_eq!(asked.load(SeqCst), 2);
        // one that always fails: two questions, then the next resolver
        let (bad, asked_bad) = fake(|_| None);
        let (good, asked_good) = fake(|_| Some("hello"));
        assert_eq!(txt("x.nodes.test", &[bad, good]).unwrap(), "hello");
        assert_eq!((asked_bad.load(SeqCst), asked_good.load(SeqCst)), (2, 1));
        // a name that is not there is not asked for twice, of anybody
        let (none, asked_none) = fake(|_| Some(""));
        assert_eq!(txt("x.nodes.test", &[none, good]).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        assert_eq!((asked_none.load(SeqCst), asked_good.load(SeqCst)), (1, 1));
        // nobody answers: six questions, and the error is the resolver's own
        let (dead, asked_dead) = fake(|_| None);
        assert!(txt("x.nodes.test", &[dead]).unwrap_err().to_string().contains("error 2"));
        assert_eq!(asked_dead.load(SeqCst), 6);
        assert!(txt("not..a.name", &[good]).is_err() && txt("x.nodes.test", &[]).is_err());
    }

    #[test]
    fn a_dns_answer_is_read_and_a_bad_one_is_not() {
        let q = query("ROOT.nodes.test", 0x1234).unwrap();
        assert_eq!(&q[..2], &[0x12, 0x34]);
        assert!(query("a..b", 1).is_none() && query(&"x".repeat(64), 1).is_none());
        // an answer: the header, the question back, one TXT record of two strings under a pointer to the name
        let mut m = vec![0x12, 0x34, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0];
        m.extend_from_slice(&q[12..]); // the question
        m.extend_from_slice(&[0xc0, 12, 0, 16, 0, 1, 0, 0, 0, 60, 0, 12, 5]);
        m.extend_from_slice(b"hello");
        m.push(5);
        m.extend_from_slice(b"world");
        assert_eq!(read_answer(&m, 0x1234), Some(Answer::Text("helloworld".into())));
        // another id; a cut answer; a name that is not there; a resolver that failed (to be asked again: not the
        // same as a name that is not there); an answer with no TXT record in it
        assert_eq!(read_answer(&m, 0x1235), None);
        let mut other = m.clone();
        other[2] |= 0x02;
        assert_eq!(read_answer(&other, 0x1234), Some(Answer::Cut));
        other[2] &= !0x02;
        other[3] = 0x83;
        assert_eq!(read_answer(&other, 0x1234), Some(Answer::NoName));
        other[3] = 0x82;
        assert_eq!(read_answer(&other, 0x1234), Some(Answer::Failed(2)));
        other[3] = 0x80;
        other[7] = 0;
        assert_eq!(read_answer(&other, 0x1234), Some(Answer::NoName));
        // cut anywhere, it is no answer (or, cut inside the header's counts, never a text)
        for n in 0..m.len() {
            assert!(!matches!(read_answer(&m[..n], 0x1234), Some(Answer::Text(_))), "cut at {n}");
        }
    }
}
