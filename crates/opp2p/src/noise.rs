// From cochain at 815eec8 (crates/opp2p/src/noise.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! libp2p's secure channel: Noise, pattern XX (`Noise_XX_25519_ChaChaPoly_SHA256`), with libp2p's handshake payload --
//! the node's identity key and its signature over the Noise static key (the `noise` spec of libp2p).
//!
//! ```text
//!   -> e
//!   <- e, ee, s, es        (the responder's payload: its identity)
//!   -> s, se               (ours)
//! ```
//! Every Noise message travels with two bytes of length (big-endian) before it; after the handshake each direction
//! has its own key and counter, and a message carries at most 65,535 bytes.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as XPub, StaticSecret};

const NAME: &[u8; 32] = b"Noise_XX_25519_ChaChaPoly_SHA256";
/// What a Noise message may carry: 65,535 bytes less the tag.
pub const MAX_PLAIN: usize = 65_535 - 16;

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC takes any key");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

fn hkdf2(ck: &[u8; 32], ikm: &[u8]) -> ([u8; 32], [u8; 32]) {
    let tk = hmac(ck, &[ikm]);
    let o1 = hmac(&tk, &[&[1]]);
    let o2 = hmac(&tk, &[&o1, &[2]]);
    (o1, o2)
}

/// One direction's key and counter.
pub struct Cipher {
    k: Option<[u8; 32]>,
    n: u64,
}

impl Cipher {
    fn nonce(&self) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&self.n.to_le_bytes());
        n
    }

    pub fn encrypt(&mut self, ad: &[u8], pt: &[u8]) -> Vec<u8> {
        let Some(k) = self.k else { return pt.to_vec() };
        let c = ChaCha20Poly1305::new(Key::from_slice(&k)).encrypt(Nonce::from_slice(&self.nonce()), Payload { msg: pt, aad: ad }).expect("a message under 2^32 bytes");
        self.n += 1;
        c
    }

    pub fn decrypt(&mut self, ad: &[u8], ct: &[u8]) -> Option<Vec<u8>> {
        let Some(k) = self.k else { return Some(ct.to_vec()) };
        let p = ChaCha20Poly1305::new(Key::from_slice(&k)).decrypt(Nonce::from_slice(&self.nonce()), Payload { msg: ct, aad: ad }).ok()?;
        self.n += 1;
        Some(p)
    }
}

struct Symmetric {
    ck: [u8; 32],
    h: [u8; 32],
    c: Cipher,
}

impl Symmetric {
    fn new() -> Symmetric {
        let mut s = Symmetric { ck: *NAME, h: *NAME, c: Cipher { k: None, n: 0 } };
        s.mix_hash(&[]); // the prologue: empty
        s
    }

    fn mix_hash(&mut self, data: &[u8]) {
        self.h = Sha256::new().chain_update(self.h).chain_update(data).finalize().into();
    }

    fn mix_key(&mut self, ikm: &[u8]) {
        let (ck, k) = hkdf2(&self.ck, ikm);
        self.ck = ck;
        self.c = Cipher { k: Some(k), n: 0 };
    }

    fn encrypt_and_hash(&mut self, pt: &[u8]) -> Vec<u8> {
        let c = self.c.encrypt(&self.h, pt);
        self.mix_hash(&c);
        c
    }

    fn decrypt_and_hash(&mut self, ct: &[u8]) -> Option<Vec<u8>> {
        let p = self.c.decrypt(&self.h, ct)?;
        self.mix_hash(ct);
        Some(p)
    }

    /// The two transport keys: (the initiator's sending one, the responder's sending one).
    fn split(&self) -> (Cipher, Cipher) {
        let (a, b) = hkdf2(&self.ck, &[]);
        (Cipher { k: Some(a), n: 0 }, Cipher { k: Some(b), n: 0 })
    }
}

fn random32() -> [u8; 32] {
    let mut b = [0u8; 32];
    use std::io::Read;
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).expect("/dev/urandom");
    b
}

/// A handshake in progress, either side.
pub struct Handshake {
    sym: Symmetric,
    s: StaticSecret,
    e: StaticSecret,
    re: Option<XPub>,
    rs: Option<XPub>,
}

/// After the handshake: the keys to send and to receive with, and the other side's Noise static key.
pub struct Done {
    pub send: Cipher,
    pub recv: Cipher,
    pub remote_static: [u8; 32],
}

fn dh(a: &StaticSecret, b: &XPub) -> [u8; 32] {
    *a.diffie_hellman(b).as_bytes()
}

impl Handshake {
    /// A handshake with a fresh static key (this side's Noise key lives as long as the connection; the libp2p identity
    /// is another key, signed over it in the payload).
    pub fn new() -> Handshake {
        Handshake { sym: Symmetric::new(), s: StaticSecret::from(random32()), e: StaticSecret::from(random32()), re: None, rs: None }
    }

    pub fn static_public(&self) -> [u8; 32] {
        *XPub::from(&self.s).as_bytes()
    }

    // ---- the initiator ----

    /// `-> e` (and an empty payload).
    pub fn write_1(&mut self) -> Vec<u8> {
        let e = *XPub::from(&self.e).as_bytes();
        self.sym.mix_hash(&e);
        let mut m = e.to_vec();
        m.extend(self.sym.encrypt_and_hash(&[]));
        m
    }

    /// `<- e, ee, s, es` and the responder's payload.
    pub fn read_2(&mut self, m: &[u8]) -> Option<Vec<u8>> {
        let re: [u8; 32] = m.get(..32)?.try_into().ok()?;
        let re = XPub::from(re);
        self.sym.mix_hash(re.as_bytes());
        self.sym.mix_key(&dh(&self.e, &re));
        let rs: [u8; 32] = self.sym.decrypt_and_hash(m.get(32..80)?)?.try_into().ok()?;
        let rs = XPub::from(rs);
        self.sym.mix_key(&dh(&self.e, &rs));
        let payload = self.sym.decrypt_and_hash(&m[80..])?;
        (self.re, self.rs) = (Some(re), Some(rs));
        Some(payload)
    }

    /// `-> s, se` and our payload; the handshake is done.
    pub fn write_3(mut self, payload: &[u8]) -> Option<(Vec<u8>, Done)> {
        let s = *XPub::from(&self.s).as_bytes();
        let mut m = self.sym.encrypt_and_hash(&s);
        self.sym.mix_key(&dh(&self.s, self.re.as_ref()?));
        m.extend(self.sym.encrypt_and_hash(payload));
        let (send, recv) = self.sym.split();
        Some((m, Done { send, recv, remote_static: *self.rs?.as_bytes() }))
    }

    // ---- the responder (a test's other side) ----

    pub fn read_1(&mut self, m: &[u8]) -> Option<()> {
        let re: [u8; 32] = m.get(..32)?.try_into().ok()?;
        self.sym.mix_hash(&re);
        self.sym.decrypt_and_hash(&m[32..])?;
        self.re = Some(XPub::from(re));
        Some(())
    }

    pub fn write_2(&mut self, payload: &[u8]) -> Option<Vec<u8>> {
        let e = *XPub::from(&self.e).as_bytes();
        self.sym.mix_hash(&e);
        let re = self.re?;
        self.sym.mix_key(&dh(&self.e, &re));
        let mut m = e.to_vec();
        m.extend(self.sym.encrypt_and_hash(&self.static_public()));
        self.sym.mix_key(&dh(&self.s, &re));
        m.extend(self.sym.encrypt_and_hash(payload));
        Some(m)
    }

    pub fn read_3(mut self, m: &[u8]) -> Option<(Vec<u8>, Done)> {
        let rs: [u8; 32] = self.sym.decrypt_and_hash(m.get(..48)?)?.try_into().ok()?;
        let rs = XPub::from(rs);
        self.sym.mix_key(&dh(&self.e, &rs));
        let payload = self.sym.decrypt_and_hash(&m[48..])?;
        let (a, b) = self.sym.split();
        Some((payload, Done { send: b, recv: a, remote_static: *rs.as_bytes() }))
    }
}

impl Default for Handshake {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_ends_shake_hands_and_talk_both_ways() {
        let (mut i, mut r) = (Handshake::new(), Handshake::new());
        let (i_static, r_static) = (i.static_public(), r.static_public());
        let m1 = i.write_1();
        assert_eq!(m1.len(), 32);
        r.read_1(&m1).unwrap();
        let m2 = r.write_2(b"responder's identity").unwrap();
        assert_eq!(i.read_2(&m2).unwrap(), b"responder's identity");
        let (m3, mut a) = i.write_3(b"initiator's identity").unwrap();
        let (p3, mut b) = r.read_3(&m3).unwrap();
        assert_eq!(p3, b"initiator's identity");
        assert_eq!((a.remote_static, b.remote_static), (r_static, i_static));
        for k in 0..5 {
            let msg = vec![k as u8; 1000 * k + 1];
            let c = a.send.encrypt(&[], &msg);
            assert_eq!(b.recv.decrypt(&[], &c).unwrap(), msg);
            let c = b.send.encrypt(&[], &msg);
            assert_eq!(a.recv.decrypt(&[], &c).unwrap(), msg);
        }
        // a byte changed, or a message out of turn, does not open
        let mut c = a.send.encrypt(&[], b"x");
        c[0] ^= 1;
        assert!(b.recv.decrypt(&[], &c).is_none());
    }

    #[test]
    fn a_handshake_tampered_with_fails() {
        let (mut i, mut r) = (Handshake::new(), Handshake::new());
        r.read_1(&i.write_1()).unwrap();
        let mut m2 = r.write_2(b"id").unwrap();
        m2[40] ^= 1;
        assert!(i.read_2(&m2).is_none());
        assert!(Handshake::new().read_2(&[0u8; 10]).is_none());
    }

    #[test]
    fn hkdf_is_the_noise_specs() {
        // HKDF with HMAC-SHA256 as Noise defines it (RFC 5869 with the chaining key as salt, no info): the RFC's own
        // first vector -- salt 0x00..0x0c, ikm 0x0b x22, info empty -- gives PRK 077709362c2e32df0ddc3f0dc47bba63
        // 90b6c73bb50f9c3122ec844ad7c2b3e5, and T(1) = HMAC(PRK, 0x01) when info is empty
        let tk = hmac(&(0u8..13).collect::<Vec<u8>>(), &[&[0x0b; 22]]);
        assert_eq!(tk.iter().map(|b| format!("{b:02x}")).collect::<String>(), "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5");
    }
}
