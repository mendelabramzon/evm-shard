// From cochain at 303ee32 (crates/devp2p/src/frame.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! Framing: after the handshake every message travels in a frame.
//!
//! ```text
//! frame  = header-ciphertext (16) || header-mac (16) || frame-ciphertext (data, zero-filled to 16) || frame-mac (16)
//! header = size of the data (3 bytes, big-endian) || c2 80 80 || zeros
//! ```
//!
//! One AES-256-CTR stream a direction (the key `aes-secret`, a zero IV, never reset) and one running Keccak MAC a
//! direction, updated with every ciphertext sent or received and stirred through AES with `mac-secret`.

use crate::handshake::Secrets;
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockEncrypt, KeyInit, KeyIvInit, StreamCipher};
use shard_base::keccak::Keccak;

type Aes256Ctr = ctr::Ctr128BE<aes::Aes256>;

/// The largest data a frame's 24-bit size can say.
pub const MAX_DATA: usize = (1 << 24) - 1;

pub struct Frames {
    enc: Aes256Ctr,
    dec: Aes256Ctr,
    mac_cipher: aes::Aes256,
    egress: Keccak,
    ingress: Keccak,
}

/// `aes(mac-secret, digest[:16]) ^ seed` into the MAC, and the MAC's new first 16 bytes.
fn stir(mac: &mut Keccak, cipher: &aes::Aes256, seed: &[u8; 16]) -> [u8; 16] {
    let mut block = GenericArray::clone_from_slice(&mac.digest()[..16]);
    cipher.encrypt_block(&mut block);
    for i in 0..16 {
        block[i] ^= seed[i];
    }
    mac.update(&block);
    mac.digest()[..16].try_into().unwrap()
}

/// Equal, in time that does not depend on where two MACs differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

#[inline]
fn padded(size: usize) -> usize {
    size.div_ceil(16) * 16
}

impl Frames {
    pub fn new(s: Secrets) -> Frames {
        let iv = [0u8; 16];
        Frames {
            enc: Aes256Ctr::new(&s.aes.into(), &iv.into()),
            dec: Aes256Ctr::new(&s.aes.into(), &iv.into()),
            mac_cipher: aes::Aes256::new(&s.mac.into()),
            egress: s.egress,
            ingress: s.ingress,
        }
    }

    /// One frame carrying `data` (at most [`MAX_DATA`] bytes), appended to `out`.
    pub fn write(&mut self, data: &[u8], out: &mut Vec<u8>) {
        assert!(data.len() <= MAX_DATA, "a frame's size is 24 bits");
        let mut header = [0u8; 16];
        header[..3].copy_from_slice(&(data.len() as u32).to_be_bytes()[1..]);
        header[3..6].copy_from_slice(&[0xc2, 0x80, 0x80]); // [capability-id 0, context-id 0]
        self.enc.apply_keystream(&mut header);
        let header_mac = stir(&mut self.egress, &self.mac_cipher, &header);
        out.extend_from_slice(&header);
        out.extend_from_slice(&header_mac);
        let at = out.len();
        out.extend_from_slice(data);
        out.resize(at + padded(data.len()), 0);
        self.enc.apply_keystream(&mut out[at..]);
        self.egress.update(&out[at..]);
        let seed: [u8; 16] = self.egress.digest()[..16].try_into().unwrap();
        let frame_mac = stir(&mut self.egress, &self.mac_cipher, &seed);
        out.extend_from_slice(&frame_mac);
    }

    /// The 32 bytes a frame opens with: the size of its data. `None`: the MAC does not hold -- the connection is over
    /// (the stream cannot be read on).
    pub fn read_header(&mut self, head: &[u8; 32]) -> Option<usize> {
        let mut h: [u8; 16] = head[..16].try_into().unwrap();
        if !same(&stir(&mut self.ingress, &self.mac_cipher, &h), &head[16..]) {
            return None;
        }
        self.dec.apply_keystream(&mut h);
        Some((h[0] as usize) << 16 | (h[1] as usize) << 8 | h[2] as usize)
    }

    /// How many bytes follow the header of a frame whose data is `size` bytes: the data filled to 16, and its MAC.
    pub fn body_len(size: usize) -> usize {
        padded(size) + 16
    }

    /// The frame's data, decrypted where it lies. `body`: the [`Frames::body_len`] bytes after the header. `None`:
    /// the MAC does not hold.
    pub fn read_body<'a>(&mut self, body: &'a mut [u8], size: usize) -> Option<&'a [u8]> {
        if body.len() != Self::body_len(size) {
            return None;
        }
        let (ct, mac) = body.split_at_mut(padded(size));
        self.ingress.update(ct);
        let seed: [u8; 16] = self.ingress.digest()[..16].try_into().unwrap();
        if !same(&stir(&mut self.ingress, &self.mac_cipher, &seed), mac) {
            return None;
        }
        self.dec.apply_keystream(ct);
        Some(&ct[..size])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ecies::{new_key, random, secp};
    use crate::handshake::{make_ack, make_auth, read_ack, read_auth, secrets};
    use secp256k1::PublicKey;

    /// Two ends after a real handshake of this code.
    fn pair() -> (Frames, Frames) {
        let (a, b, eph_a, eph_b) = (new_key(), new_key(), new_key(), new_key());
        let (mut na, mut nb) = ([0u8; 32], [0u8; 32]);
        random(&mut na);
        random(&mut nb);
        let auth = make_auth(&a, &PublicKey::from_secret_key(secp(), &b), &eph_a, &na);
        let (who, eph, _) = read_auth(&b, &auth).unwrap();
        let ack = make_ack(&who, &eph_b, &nb);
        let (eph2, _) = read_ack(&a, &ack).unwrap();
        (Frames::new(secrets(true, &eph_a, &eph2, &na, &nb, &auth, &ack)), Frames::new(secrets(false, &eph_b, &eph, &na, &nb, &auth, &ack)))
    }

    fn read(f: &mut Frames, wire: &mut [u8]) -> Option<(Vec<u8>, usize)> {
        let size = f.read_header(wire.get(..32)?.try_into().unwrap())?;
        let end = 32 + Frames::body_len(size);
        let data = f.read_body(wire.get_mut(32..end)?, size)?.to_vec();
        Some((data, end))
    }

    #[test]
    fn what_one_end_frames_the_other_reads_both_ways_and_in_order() {
        let (mut a, mut b) = pair();
        // many frames one after another on one stream, of every awkward size, both ways
        for round in 0..3 {
            for size in [0usize, 1, 15, 16, 17, 31, 32, 33, 1000, 70_000] {
                let data: Vec<u8> = (0..size).map(|i| (i * 7 + round) as u8).collect();
                let mut wire = Vec::new();
                a.write(&data, &mut wire);
                assert_eq!(wire.len(), 32 + Frames::body_len(size));
                // (said of 16 bytes or more: a single byte is its own ciphertext once in 256 -- which this test met)
                assert!(size < 16 || wire[32..48] != data[..16], "it is encrypted");
                let (got, used) = read(&mut b, &mut wire).unwrap();
                assert_eq!((got, used), (data.clone(), wire.len()));
                let mut back = Vec::new();
                b.write(&data, &mut back);
                assert_eq!(read(&mut a, &mut back).unwrap().0, data);
            }
        }
        // two frames written together are read one after the other
        let mut wire = Vec::new();
        a.write(b"first", &mut wire);
        a.write(b"second frame", &mut wire);
        let (one, used) = read(&mut b, &mut wire).unwrap();
        let (two, _) = read(&mut b, &mut wire[used..]).unwrap();
        assert_eq!((&one[..], &two[..]), (&b"first"[..], &b"second frame"[..]));
    }

    #[test]
    fn a_frame_changed_on_the_way_is_refused() {
        for at in [0usize, 5, 16, 31, 32, 40, 47, 48, 63] {
            let (mut a, mut b) = pair();
            let mut wire = Vec::new();
            a.write(&[9u8; 20], &mut wire); // 32 + 32 + 16 bytes
            assert_eq!(wire.len(), 80);
            wire[at.min(79)] ^= 1;
            assert!(read(&mut b, &mut wire).is_none(), "byte {at}");
        }
        // a frame of another session, a body of the wrong length
        let ((mut a, _), (_, mut d)) = (pair(), pair());
        let mut wire = Vec::new();
        a.write(b"hello", &mut wire);
        assert!(read(&mut d, &mut wire).is_none());
        let (mut a, mut b) = pair();
        let mut wire = Vec::new();
        a.write(&[1u8; 40], &mut wire);
        let size = b.read_header(wire[..32].try_into().unwrap()).unwrap();
        assert_eq!(size, 40);
        assert!(b.read_body(&mut wire[32..32 + 48], size).is_none(), "the MAC cut off");
    }
}
