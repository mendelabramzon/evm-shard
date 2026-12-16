// From cochain at 303ee32 (crates/devp2p/src/ecies.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! The asymmetric encryption of the RLPx handshake (ECIES over secp256k1, as the transport's specification has it):
//! `R || iv || c || d`, with `kE || kM = KDF(S, 32)`, `c = AES-128-CTR(kE, iv, m)`, `d = HMAC-SHA256(sha256(kM),
//! iv || c || shared)` and `S` the x coordinate of the shared point.

use aes::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, Mac};
use secp256k1::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

type Aes128Ctr = ctr::Ctr128BE<aes::Aes128>;
type HmacSha256 = Hmac<Sha256>;

/// What an encrypted message is longer than its plaintext by: the ephemeral key, the iv, the tag.
pub const OVERHEAD: usize = 65 + 16 + 32;

pub fn secp() -> &'static secp256k1::Secp256k1<secp256k1::All> {
    static CTX: OnceLock<secp256k1::Secp256k1<secp256k1::All>> = OnceLock::new();
    CTX.get_or_init(secp256k1::Secp256k1::new)
}

/// Bytes nobody can guess, from the system. (evm-shard's change to cochain's file: by getrandom(2), which needs no
/// file descriptor -- opening /dev/urandom could fail with every descriptor in use, and that ended the process.)
pub fn random(buf: &mut [u8]) {
    let mut at = 0;
    while at < buf.len() {
        // SAFETY: the kernel writes at most `buf.len() - at` bytes into the slice's remaining part
        let n = unsafe { libc::getrandom(buf[at..].as_mut_ptr() as *mut libc::c_void, buf.len() - at, 0) };
        if n > 0 {
            at += n as usize;
        } else if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            panic!("the system gives no random bytes: {}", std::io::Error::last_os_error());
        }
    }
}

/// A fresh private key.
pub fn new_key() -> SecretKey {
    loop {
        let mut b = [0u8; 32];
        random(&mut b);
        if let Ok(k) = SecretKey::from_slice(&b) {
            return k;
        }
    }
}

/// `ecdh.agree`: the x coordinate of `sk * pk`.
pub fn agree(sk: &SecretKey, pk: &PublicKey) -> [u8; 32] {
    secp256k1::ecdh::shared_secret_point(pk, sk)[..32].try_into().unwrap()
}

/// A public key as the handshake writes one: 64 bytes, x then y.
pub fn pub64(pk: &PublicKey) -> [u8; 64] {
    pk.serialize_uncompressed()[1..].try_into().unwrap()
}

/// The public key those 64 bytes are, if they are a point of the curve.
pub fn from_pub64(b: &[u8]) -> Option<PublicKey> {
    if b.len() != 64 {
        return None;
    }
    let mut full = [4u8; 65];
    full[1..].copy_from_slice(b);
    PublicKey::from_slice(&full).ok()
}

/// The encryption key and the key of the tag, from the shared secret (the concatenation KDF of NIST SP 800-56 with
/// SHA-256, one round: 32 bytes are asked for).
fn keys(shared: &[u8; 32]) -> ([u8; 16], [u8; 32]) {
    let mut h = Sha256::new();
    h.update(1u32.to_be_bytes());
    h.update(shared);
    let k = h.finalize();
    (k[..16].try_into().unwrap(), Sha256::digest(&k[16..]).into())
}

/// Encrypts `m` for `to`. `shared`: data the tag covers and the message does not hold (the handshake's size prefix).
/// `eph` and `iv` are the caller's so that a test can fix them; both must be fresh.
pub fn encrypt(to: &PublicKey, m: &[u8], shared: &[u8], eph: &SecretKey, iv: &[u8; 16]) -> Vec<u8> {
    let (ke, km) = keys(&agree(eph, to));
    let mut out = Vec::with_capacity(m.len() + OVERHEAD);
    out.extend_from_slice(&PublicKey::from_secret_key(secp(), eph).serialize_uncompressed());
    out.extend_from_slice(iv);
    out.extend_from_slice(m);
    Aes128Ctr::new(&ke.into(), iv.into()).apply_keystream(&mut out[81..]);
    let mut mac = HmacSha256::new_from_slice(&km).unwrap();
    mac.update(&out[65..]);
    mac.update(shared);
    out.extend_from_slice(&mac.finalize().into_bytes());
    out
}

/// Decrypts a message made for `sk`. `None`: too short, not a point, or the tag does not hold.
pub fn decrypt(sk: &SecretKey, msg: &[u8], shared: &[u8]) -> Option<Vec<u8>> {
    if msg.len() < OVERHEAD {
        return None;
    }
    let r = PublicKey::from_slice(&msg[..65]).ok()?;
    let (ke, km) = keys(&agree(sk, &r));
    let (body, tag) = msg[65..].split_at(msg.len() - 65 - 32);
    let mut mac = HmacSha256::new_from_slice(&km).unwrap();
    mac.update(body);
    mac.update(shared);
    mac.verify_slice(tag).ok()?; // (compared in constant time)
    let mut m = body[16..].to_vec();
    Aes128Ctr::new(&ke.into(), body[..16].into()).apply_keystream(&mut m);
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_encrypted_for_a_key_only_that_key_reads() {
        let (bob, eve) = (new_key(), new_key());
        let bob_pub = PublicKey::from_secret_key(secp(), &bob);
        let mut iv = [0u8; 16];
        random(&mut iv);
        for len in [0usize, 1, 15, 16, 17, 300] {
            let m: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let c = encrypt(&bob_pub, &m, b"\x01\x02", &new_key(), &iv);
            assert_eq!(c.len(), len + OVERHEAD);
            assert_eq!(decrypt(&bob, &c, b"\x01\x02").as_deref(), Some(&m[..]));
            assert_eq!(decrypt(&eve, &c, b"\x01\x02"), None, "another key");
            assert_eq!(decrypt(&bob, &c, b"\x01\x03"), None, "other shared data");
            // any byte changed anywhere: refused
            for at in [0usize, 64, 65, 80, 81.min(c.len() - 1), c.len() - 1] {
                let mut bad = c.clone();
                bad[at] ^= 1;
                assert_eq!(decrypt(&bob, &bad, b"\x01\x02"), None, "byte {at} of {len}");
            }
            assert_eq!(decrypt(&bob, &c[..c.len() - 1], b"\x01\x02"), None);
        }
        assert_eq!(decrypt(&bob, &[4u8; 50], b""), None);
        // the two sides of an agreement agree
        let (a, b) = (new_key(), new_key());
        assert_eq!(agree(&a, &PublicKey::from_secret_key(secp(), &b)), agree(&b, &PublicKey::from_secret_key(secp(), &a)));
        let p = PublicKey::from_secret_key(secp(), &a);
        assert_eq!(from_pub64(&pub64(&p)), Some(p));
        assert_eq!(from_pub64(&[0u8; 64]), None);
    }
}
