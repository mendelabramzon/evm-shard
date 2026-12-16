// From cochain at 303ee32 (crates/core/src/keccak.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! Keccak-256 (Ethereum's: the 0x01 padding, not SHA-3's 0x06), whole or in pieces.
//!
//! The permutation is hl-micronode's (each round written out; it hashes every Hyperliquid client block there).

const RC: [u64; 24] = [
    0x0000000000000001, 0x0000000000008082, 0x800000000000808a, 0x8000000080008000, 0x000000000000808b, 0x0000000080000001,
    0x8000000080008081, 0x8000000000008009, 0x000000000000008a, 0x0000000000000088, 0x0000000080008009, 0x000000008000000a,
    0x000000008000808b, 0x800000000000008b, 0x8000000000008089, 0x8000000000008003, 0x8000000000008002, 0x8000000000000080,
    0x000000000000800a, 0x800000008000000a, 0x8000000080008081, 0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
];

const RATE: usize = 136;

/// Keccak-f[1600], each round written out (theta, rho and pi into `b`, chi back).
#[inline]
fn keccak_f(a: &mut [u64; 25]) {
    for rc in RC {
        let c0 = a[0] ^ a[5] ^ a[10] ^ a[15] ^ a[20];
        let c1 = a[1] ^ a[6] ^ a[11] ^ a[16] ^ a[21];
        let c2 = a[2] ^ a[7] ^ a[12] ^ a[17] ^ a[22];
        let c3 = a[3] ^ a[8] ^ a[13] ^ a[18] ^ a[23];
        let c4 = a[4] ^ a[9] ^ a[14] ^ a[19] ^ a[24];
        let d0 = c4 ^ c1.rotate_left(1);
        let d1 = c0 ^ c2.rotate_left(1);
        let d2 = c1 ^ c3.rotate_left(1);
        let d3 = c2 ^ c4.rotate_left(1);
        let d4 = c3 ^ c0.rotate_left(1);

        let b0 = a[0] ^ d0;
        let b1 = (a[6] ^ d1).rotate_left(44);
        let b2 = (a[12] ^ d2).rotate_left(43);
        let b3 = (a[18] ^ d3).rotate_left(21);
        let b4 = (a[24] ^ d4).rotate_left(14);
        let b5 = (a[3] ^ d3).rotate_left(28);
        let b6 = (a[9] ^ d4).rotate_left(20);
        let b7 = (a[10] ^ d0).rotate_left(3);
        let b8 = (a[16] ^ d1).rotate_left(45);
        let b9 = (a[22] ^ d2).rotate_left(61);
        let b10 = (a[1] ^ d1).rotate_left(1);
        let b11 = (a[7] ^ d2).rotate_left(6);
        let b12 = (a[13] ^ d3).rotate_left(25);
        let b13 = (a[19] ^ d4).rotate_left(8);
        let b14 = (a[20] ^ d0).rotate_left(18);
        let b15 = (a[4] ^ d4).rotate_left(27);
        let b16 = (a[5] ^ d0).rotate_left(36);
        let b17 = (a[11] ^ d1).rotate_left(10);
        let b18 = (a[17] ^ d2).rotate_left(15);
        let b19 = (a[23] ^ d3).rotate_left(56);
        let b20 = (a[2] ^ d2).rotate_left(62);
        let b21 = (a[8] ^ d3).rotate_left(55);
        let b22 = (a[14] ^ d4).rotate_left(39);
        let b23 = (a[15] ^ d0).rotate_left(41);
        let b24 = (a[21] ^ d1).rotate_left(2);

        a[0] = b0 ^ (!b1 & b2) ^ rc;
        a[1] = b1 ^ (!b2 & b3);
        a[2] = b2 ^ (!b3 & b4);
        a[3] = b3 ^ (!b4 & b0);
        a[4] = b4 ^ (!b0 & b1);
        a[5] = b5 ^ (!b6 & b7);
        a[6] = b6 ^ (!b7 & b8);
        a[7] = b7 ^ (!b8 & b9);
        a[8] = b8 ^ (!b9 & b5);
        a[9] = b9 ^ (!b5 & b6);
        a[10] = b10 ^ (!b11 & b12);
        a[11] = b11 ^ (!b12 & b13);
        a[12] = b12 ^ (!b13 & b14);
        a[13] = b13 ^ (!b14 & b10);
        a[14] = b14 ^ (!b10 & b11);
        a[15] = b15 ^ (!b16 & b17);
        a[16] = b16 ^ (!b17 & b18);
        a[17] = b17 ^ (!b18 & b19);
        a[18] = b18 ^ (!b19 & b15);
        a[19] = b19 ^ (!b15 & b16);
        a[20] = b20 ^ (!b21 & b22);
        a[21] = b21 ^ (!b22 & b23);
        a[22] = b22 ^ (!b23 & b24);
        a[23] = b23 ^ (!b24 & b20);
        a[24] = b24 ^ (!b20 & b21);
    }
}

#[inline]
fn absorb(st: &mut [u64; 25], block: &[u8]) {
    for (i, w) in block.chunks_exact(8).enumerate() {
        st[i] ^= u64::from_le_bytes(w.try_into().unwrap());
    }
    keccak_f(st);
}

/// Keccak-256 over data handed in pieces: what a signer signs is often a header that is not in the message, then a
/// slice of the message, then a tail -- hashed here without a copy.
#[derive(Clone)]
pub struct Keccak {
    st: [u64; 25],
    buf: [u8; RATE],
    n: usize,
}

impl Default for Keccak {
    fn default() -> Self {
        Self::new()
    }
}

impl Keccak {
    pub fn new() -> Self {
        Keccak { st: [0; 25], buf: [0; RATE], n: 0 }
    }

    pub fn update(&mut self, mut d: &[u8]) -> &mut Self {
        if self.n > 0 {
            let take = (RATE - self.n).min(d.len());
            self.buf[self.n..self.n + take].copy_from_slice(&d[..take]);
            self.n += take;
            d = &d[take..];
            if self.n < RATE {
                return self;
            }
            let b = self.buf;
            absorb(&mut self.st, &b);
            self.n = 0;
        }
        let mut chunks = d.chunks_exact(RATE);
        for c in &mut chunks {
            absorb(&mut self.st, c);
        }
        let rem = chunks.remainder();
        self.buf[..rem.len()].copy_from_slice(rem);
        self.n = rem.len();
        self
    }

    /// The hash of everything handed in so far; the state goes on (a running MAC reads its digest again and again).
    pub fn digest(&self) -> [u8; 32] {
        self.clone().finish()
    }

    pub fn finish(mut self) -> [u8; 32] {
        let mut last = [0u8; RATE];
        last[..self.n].copy_from_slice(&self.buf[..self.n]);
        last[self.n] ^= 0x01;
        last[RATE - 1] ^= 0x80;
        absorb(&mut self.st, &last);
        let mut out = [0u8; 32];
        for i in 0..4 {
            out[8 * i..8 * i + 8].copy_from_slice(&self.st[i].to_le_bytes());
        }
        out
    }
}

/// Keccak-256 of one slice.
pub fn keccak256(data: &[u8]) -> [u8; 32] {
    let mut k = Keccak::new();
    k.update(data);
    k.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn keccak256_is_ethereums() {
        assert_eq!(hex(&keccak256(b"")), "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470");
        assert_eq!(hex(&keccak256(b"abc")), "4e03657aea45a94fc7d47ba826c8d667c0d1e6e33a64a036ec44f58fa12d6c45");
        // across the rate's edge (135, 136, 137 bytes): against values from eth_utils.keccak
        assert_eq!(hex(&keccak256(&[0x61; 135])), "34367dc248bbd832f4e3e69dfaac2f92638bd0bbd18f2912ba4ef454919cf446");
        assert_eq!(hex(&keccak256(&[0x61; 136])), "a6c4d403279fe3e0af03729caada8374b5ca54d8065329a3ebcaeb4b60aa386e");
        assert_eq!(hex(&keccak256(&[0x61; 137])), "d869f639c7046b4929fc92a4d988a8b22c55fbadb802c0c66ebcd484f1915f39");
        // the selector everybody knows
        assert_eq!(hex(&keccak256(b"transfer(address,uint256)")[..4]), "a9059cbb");
    }

    #[test]
    fn pieces_hash_as_the_whole() {
        let d: Vec<u8> = (0..1000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
        let whole = keccak256(&d);
        for cuts in [&[0usize][..], &[1], &[135], &[136], &[137], &[1, 2, 3], &[100, 136, 272, 999], &[500, 500, 501]] {
            let mut k = Keccak::new();
            let mut at = 0;
            for &c in cuts {
                k.update(&d[at..c.max(at)]);
                at = c.max(at);
            }
            k.update(&d[at..]);
            assert_eq!(k.finish(), whole, "cut at {cuts:?}");
        }
        let mut k = Keccak::new();
        for b in &d {
            k.update(std::slice::from_ref(b));
        }
        // a digest read on the way does not disturb what follows
        assert_eq!(k.digest(), whole);
        assert_eq!(k.digest(), whole);
        k.update(b"more");
        let mut both = d.clone();
        both.extend_from_slice(b"more");
        assert_eq!(k.finish(), keccak256(&both));
    }
}
