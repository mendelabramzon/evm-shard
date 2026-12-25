//! Keccak-256 of numbers, four side by side: for whoever looks for a number whose hash begins as he wants it, and tries one after
//! the other ([`crate::keccak`] hashes what there is, one thing at a time).
//!
//! It is the same permutation, each step of a round done for four states at once: written so that the compiler makes one vector
//! instruction of each. With AVX2, which every build for the box has, a word is turned in three steps; with the part of AVX-512
//! that works on the same registers in one, and whether the processor has that is found out when the program runs. (Wider
//! registers would do eight at once. But some processors slow down for them, and with them whatever else runs there.)

/// So many are hashed side by side.
pub const LANES: usize = 4;

/// The same word of each of the states.
type Lanes = [u64; LANES];

/// The rounds' constants. ([`crate::keccak`] has them for itself: it is another project's file, and stays as it came.)
const RC: [u64; 24] = [
    0x0000000000000001, 0x0000000000008082, 0x800000000000808a, 0x8000000080008000, 0x000000000000808b, 0x0000000080000001,
    0x8000000080008081, 0x8000000000008009, 0x000000000000008a, 0x0000000000000088, 0x0000000080008009, 0x000000008000000a,
    0x000000008000808b, 0x800000000000008b, 0x8000000000008089, 0x8000000000008003, 0x8000000000008002, 0x8000000000000080,
    0x000000000000800a, 0x800000008000000a, 0x8000000080008081, 0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
];

/// One round, each step written out, from one place to another. (The states are the innermost loop: that is what makes vectors of it.)
#[inline(always)]
fn round(a: &[Lanes; 25], n: &mut [Lanes; 25], rc: u64) {
    for l in 0..LANES {
        let c0 = a[0][l] ^ a[5][l] ^ a[10][l] ^ a[15][l] ^ a[20][l];
        let c1 = a[1][l] ^ a[6][l] ^ a[11][l] ^ a[16][l] ^ a[21][l];
        let c2 = a[2][l] ^ a[7][l] ^ a[12][l] ^ a[17][l] ^ a[22][l];
        let c3 = a[3][l] ^ a[8][l] ^ a[13][l] ^ a[18][l] ^ a[23][l];
        let c4 = a[4][l] ^ a[9][l] ^ a[14][l] ^ a[19][l] ^ a[24][l];
        let d0 = c4 ^ c1.rotate_left(1);
        let d1 = c0 ^ c2.rotate_left(1);
        let d2 = c1 ^ c3.rotate_left(1);
        let d3 = c2 ^ c4.rotate_left(1);
        let d4 = c3 ^ c0.rotate_left(1);

        let b0 = a[0][l] ^ d0;
        let b1 = (a[6][l] ^ d1).rotate_left(44);
        let b2 = (a[12][l] ^ d2).rotate_left(43);
        let b3 = (a[18][l] ^ d3).rotate_left(21);
        let b4 = (a[24][l] ^ d4).rotate_left(14);
        n[0][l] = b0 ^ (!b1 & b2) ^ rc;
        n[1][l] = b1 ^ (!b2 & b3);
        n[2][l] = b2 ^ (!b3 & b4);
        n[3][l] = b3 ^ (!b4 & b0);
        n[4][l] = b4 ^ (!b0 & b1);

        let b0 = (a[3][l] ^ d3).rotate_left(28);
        let b1 = (a[9][l] ^ d4).rotate_left(20);
        let b2 = (a[10][l] ^ d0).rotate_left(3);
        let b3 = (a[16][l] ^ d1).rotate_left(45);
        let b4 = (a[22][l] ^ d2).rotate_left(61);
        n[5][l] = b0 ^ (!b1 & b2);
        n[6][l] = b1 ^ (!b2 & b3);
        n[7][l] = b2 ^ (!b3 & b4);
        n[8][l] = b3 ^ (!b4 & b0);
        n[9][l] = b4 ^ (!b0 & b1);

        let b0 = (a[1][l] ^ d1).rotate_left(1);
        let b1 = (a[7][l] ^ d2).rotate_left(6);
        let b2 = (a[13][l] ^ d3).rotate_left(25);
        let b3 = (a[19][l] ^ d4).rotate_left(8);
        let b4 = (a[20][l] ^ d0).rotate_left(18);
        n[10][l] = b0 ^ (!b1 & b2);
        n[11][l] = b1 ^ (!b2 & b3);
        n[12][l] = b2 ^ (!b3 & b4);
        n[13][l] = b3 ^ (!b4 & b0);
        n[14][l] = b4 ^ (!b0 & b1);

        let b0 = (a[4][l] ^ d4).rotate_left(27);
        let b1 = (a[5][l] ^ d0).rotate_left(36);
        let b2 = (a[11][l] ^ d1).rotate_left(10);
        let b3 = (a[17][l] ^ d2).rotate_left(15);
        let b4 = (a[23][l] ^ d3).rotate_left(56);
        n[15][l] = b0 ^ (!b1 & b2);
        n[16][l] = b1 ^ (!b2 & b3);
        n[17][l] = b2 ^ (!b3 & b4);
        n[18][l] = b3 ^ (!b4 & b0);
        n[19][l] = b4 ^ (!b0 & b1);

        let b0 = (a[2][l] ^ d2).rotate_left(62);
        let b1 = (a[8][l] ^ d3).rotate_left(55);
        let b2 = (a[14][l] ^ d4).rotate_left(39);
        let b3 = (a[15][l] ^ d0).rotate_left(41);
        let b4 = (a[21][l] ^ d1).rotate_left(2);
        n[20][l] = b0 ^ (!b1 & b2);
        n[21][l] = b1 ^ (!b2 & b3);
        n[22][l] = b2 ^ (!b3 & b4);
        n[23][l] = b3 ^ (!b4 & b0);
        n[24][l] = b4 ^ (!b0 & b1);
    }
}

#[inline(always)]
fn all(first: u64) -> Lanes {
    let mut a = [[0u64; LANES]; 25];
    // a word of 32 bytes: the number is its last eight, the rest is zero; then the padding's first byte and its last bit
    a[3] = std::array::from_fn(|l| first.wrapping_add(l as u64).swap_bytes());
    a[4] = [1; LANES];
    a[16] = [1 << 63; LANES];
    let mut n = a;
    for rc in RC.chunks_exact(2) {
        round(&a, &mut n, rc[0]);
        round(&n, &mut a, rc[1]);
    }
    a[0].map(u64::swap_bytes)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn by_avx2(first: u64) -> Lanes {
    all(first)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,avx512f,avx512vl")]
fn by_avx512(first: u64) -> Lanes {
    all(first)
}

/// Of the numbers from `first` on, each written as a word of 32 bytes (as a slot's number is), the first eight bytes of the
/// Keccak-256: as a number, the first byte the highest.
pub fn begins(first: u64) -> [u64; LANES] {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::is_x86_feature_detected as has;
        // SAFETY: each is run only where the processor has what it is compiled for
        if has!("avx512vl") && has!("avx512f") && has!("avx2") {
            return unsafe { by_avx512(first) };
        }
        if has!("avx2") {
            return unsafe { by_avx2(first) };
        }
    }
    all(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keccak::keccak256;

    fn one(n: u64) -> u64 {
        let mut word = [0u8; 32];
        word[24..].copy_from_slice(&n.to_be_bytes());
        u64::from_be_bytes(keccak256(&word)[..8].try_into().unwrap())
    }

    #[test]
    fn numbers_hashed_side_by_side_have_the_hashes_they_have_alone() {
        for first in [0, 1, 77, 0xffff_fffe, u64::MAX - 1] {
            let want: Lanes = std::array::from_fn(|l| one(first.wrapping_add(l as u64)));
            assert_eq!((begins(first), all(first)), (want, want), "from {first}");
        }
    }

    /// `cargo test --release -p shard-base -- --ignored --nocapture hashes_a_second`
    #[test]
    #[ignore = "a measurement"]
    fn how_many_hashes_a_second() {
        const N: u64 = 4 << 20;
        let time = |what: &str, f: &dyn Fn(u64) -> u64, step: usize| {
            let (t, mut x) = (std::time::Instant::now(), 0);
            for n in (0..N).step_by(step) {
                x ^= f(n);
            }
            println!("{what}: {:.2} million hashes a second ({x:x})", N as f64 / t.elapsed().as_secs_f64() / 1e6);
        };
        for _ in 0..2 {
            time("one at a time", &one, 1);
            time("side by side, as compiled", &|n| all(n)[0], LANES);
            time("side by side, as the processor can", &|n| begins(n)[0], LANES);
        }
    }
}
