//! SHA-256 of many pairs of hashes, which is nearly all that hashing a tree is.
//!
//! A block of mainnet's is some ten thousand such hashes, and it is not followed before it is known whose it is. A processor without
//! instructions for SHA-256 takes a microsecond for one, so ten milliseconds for all of them one after the other. Eight side by side
//! take it little longer than one, if it has registers of eight numbers (AVX2, which every one of the last ten years has): every step is
//! done to eight hashes at once. It is the plain algorithm (FIPS 180-4), and held to the other one by the test.

use crate::ssz::{pair, Root};

/// The hash of each pair of these, which are an even number.
pub fn pairs(level: &[Root]) -> Vec<Root> {
    let mut made = Vec::with_capacity(level.len() / 2);
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") && !is_x86_feature_detected!("sha") {
        // SAFETY: the processor has these instructions
        unsafe { avx2::eights(level, &mut made) };
    }
    let rest = &level[2 * made.len()..];
    made.extend(rest.chunks_exact(2).map(|p| pair(&p[0], &p[1])));
    made
}

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use crate::ssz::Root;
    use std::arch::x86_64::*;

    /// One word of each of eight hashes.
    type Words = __m256i;

    const START: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];

    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, //
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, //
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, //
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    macro_rules! turned {
        ($x:expr, $by:literal) => {
            _mm256_or_si256(_mm256_srli_epi32::<$by>($x), _mm256_slli_epi32::<{ 32 - $by }>($x))
        };
    }

    macro_rules! xor {
        ($a:expr, $b:expr, $c:expr) => {
            _mm256_xor_si256(_mm256_xor_si256($a, $b), $c)
        };
    }

    macro_rules! sum {
        ($a:expr $(, $b:expr)*) => {{
            let all = $a;
            $(let all = _mm256_add_epi32(all, $b);)*
            all
        }};
    }

    /// What each round adds, by the first sixteen words of the messages.
    #[target_feature(enable = "avx2")]
    fn words(first: [Words; 16]) -> [Words; 64] {
        let mut w = [_mm256_setzero_si256(); 64];
        w[..16].copy_from_slice(&first);
        for t in 16..64 {
            let (x, y) = (w[t - 15], w[t - 2]);
            let low = xor!(turned!(x, 7), turned!(x, 18), _mm256_srli_epi32::<3>(x));
            let high = xor!(turned!(y, 17), turned!(y, 19), _mm256_srli_epi32::<10>(y));
            w[t] = sum!(w[t - 16], low, w[t - 7], high);
        }
        for (w, k) in w.iter_mut().zip(K) {
            *w = sum!(*w, _mm256_set1_epi32(k as i32));
        }
        w
    }

    #[target_feature(enable = "avx2")]
    fn rounds(s: [Words; 8], w: &[Words; 64]) -> [Words; 8] {
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = s;
        for w in w {
            let choice = _mm256_xor_si256(g, _mm256_and_si256(e, _mm256_xor_si256(f, g)));
            let one = sum!(h, *w, choice, xor!(turned!(e, 6), turned!(e, 11), turned!(e, 25)));
            let most = _mm256_or_si256(_mm256_and_si256(a, b), _mm256_and_si256(c, _mm256_or_si256(a, b)));
            let two = sum!(most, xor!(turned!(a, 2), turned!(a, 13), turned!(a, 22)));
            (h, g, f, e) = (g, f, e, sum!(d, one));
            (d, c, b, a) = (c, b, a, sum!(one, two));
        }
        let mut after = [a, b, c, d, e, f, g, h];
        for (x, s) in after.iter_mut().zip(s) {
            *x = sum!(*x, s);
        }
        after
    }

    /// The hashes of the pairs in `level`, eight and eight, as far as they go; those that are left over are left.
    #[target_feature(enable = "avx2")]
    pub fn eights(level: &[Root], made: &mut Vec<Root>) {
        // (a message of 64 bytes is followed by a block that is the same for all of them: a one, zeros, how long it was)
        let mut end = [_mm256_setzero_si256(); 16];
        (end[0], end[15]) = (_mm256_set1_epi32(i32::MIN), _mm256_set1_epi32(512));
        let (start, end) = (START.map(|x| _mm256_set1_epi32(x as i32)), words(end));
        for eight in level.chunks_exact(16) {
            let mut first = [_mm256_setzero_si256(); 16];
            for (t, w) in first.iter_mut().enumerate() {
                // word t of each message: of the first of its pair, then of the second
                let of = |i: usize| i32::from_be_bytes(eight[2 * i + t / 8][t % 8 * 4..][..4].try_into().unwrap());
                *w = _mm256_setr_epi32(of(0), of(1), of(2), of(3), of(4), of(5), of(6), of(7));
            }
            let whole = rounds(rounds(start, &words(first)), &end);
            // SAFETY: both are 64 numbers, whatever they are
            let whole: [[u32; 8]; 8] = unsafe { std::mem::transmute(whole) };
            made.extend((0..8).map(|i| {
                let mut r = [0; 32];
                whole.iter().zip(r.chunks_exact_mut(4)).for_each(|(words, at)| at.copy_from_slice(&words[i].to_be_bytes()));
                r
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_side_by_side_are_the_same_as_one_after_the_other() {
        // (hashes of hashes, the first of zeros and the second of ones: every bit is met both ways)
        let mut level = vec![[0; 32], [0xff; 32]];
        while level.len() < 2 * 53 {
            level.push(pair(&level[level.len() - 1], &level[level.len() - 2]));
        }
        for n in [0, 1, 7, 8, 9, 16, 53] {
            let one: Vec<Root> = level[..2 * n].chunks(2).map(|p| pair(&p[0], &p[1])).collect();
            assert_eq!(pairs(&level[..2 * n]), one, "{n}");
        }
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx2") {
            // (also where `pairs` would not take them)
            let mut made = Vec::new();
            // SAFETY: the processor has these instructions
            unsafe { avx2::eights(&level, &mut made) };
            assert!(made.len() == 48 && made == pairs(&level)[..48]);
        }
    }
}
