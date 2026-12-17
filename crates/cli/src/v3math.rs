//! Uniswap v3's own integer price math -- TickMath.getSqrtRatioAtTick, SqrtPriceMath's amount deltas, FullMath's
//! mulDiv, the periphery's LiquidityAmounts -- in 512-bit words, so that what the keeper asks of a pool is what the
//! pool computes, to the unit (floats of a tick's root err by more than a unit at the ticks' ends).

use std::cmp::Ordering;

/// A 512-bit unsigned number: eight 64-bit limbs, least significant first. (Operands here are under 2^256, so their
/// products fit.)
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct W(pub [u64; 8]);

impl Ord for W {
    fn cmp(&self, o: &W) -> Ordering {
        for i in (0..8).rev() {
            match self.0[i].cmp(&o.0[i]) {
                Ordering::Equal => continue,
                x => return x,
            }
        }
        Ordering::Equal
    }
}

impl PartialOrd for W {
    fn partial_cmp(&self, o: &W) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl W {
    pub const ZERO: W = W([0; 8]);

    pub fn from_u128(v: u128) -> W {
        let mut w = [0u64; 8];
        (w[0], w[1]) = (v as u64, (v >> 64) as u64);
        W(w)
    }

    /// A big-endian number of up to 64 bytes.
    pub fn from_be(b: &[u8]) -> W {
        let mut w = [0u64; 8];
        for (i, byte) in b.iter().rev().take(64).enumerate() {
            w[i / 8] |= (*byte as u64) << (8 * (i % 8));
        }
        W(w)
    }

    pub fn to_u128(self) -> Option<u128> {
        self.0[2..].iter().all(|x| *x == 0).then(|| self.0[0] as u128 | (self.0[1] as u128) << 64)
    }

    pub fn is_zero(self) -> bool {
        self.0.iter().all(|x| *x == 0)
    }

    fn bits(self) -> u32 {
        (0..8).rev().find(|i| self.0[*i] != 0).map_or(0, |i| 64 * i as u32 + 64 - self.0[i].leading_zeros())
    }

    fn bit(self, i: u32) -> bool {
        self.0[(i / 64) as usize] >> (i % 64) & 1 == 1
    }

    pub fn add(self, o: W) -> W {
        let (mut out, mut carry) = ([0u64; 8], 0u128);
        for i in 0..8 {
            let t = self.0[i] as u128 + o.0[i] as u128 + carry;
            out[i] = t as u64;
            carry = t >> 64;
        }
        W(out)
    }

    /// `self - o`, for `self >= o`.
    pub fn sub(self, o: W) -> W {
        let (mut out, mut borrow) = ([0u64; 8], 0u64);
        for i in 0..8 {
            let (d, b1) = self.0[i].overflowing_sub(o.0[i]);
            let (d, b2) = d.overflowing_sub(borrow);
            out[i] = d;
            borrow = (b1 || b2) as u64;
        }
        W(out)
    }

    /// The product, cut to 512 bits (whole for operands under 2^256).
    pub fn mul(self, o: W) -> W {
        let mut out = [0u64; 8];
        for i in 0..8 {
            if self.0[i] == 0 {
                continue;
            }
            let mut carry = 0u128;
            for j in 0..8 - i {
                let t = out[i + j] as u128 + self.0[i] as u128 * o.0[j] as u128 + carry;
                out[i + j] = t as u64;
                carry = t >> 64;
            }
        }
        W(out)
    }

    pub fn shl(self, n: u32) -> W {
        let (limbs, bits) = ((n / 64) as usize, n % 64);
        let mut out = [0u64; 8];
        for i in (limbs..8).rev() {
            out[i] = self.0[i - limbs] << bits;
            if bits > 0 && i > limbs {
                out[i] |= self.0[i - limbs - 1] >> (64 - bits);
            }
        }
        W(out)
    }

    pub fn shr(self, n: u32) -> W {
        let (limbs, bits) = ((n / 64) as usize, n % 64);
        let mut out = [0u64; 8];
        for i in 0..8usize.saturating_sub(limbs) {
            out[i] = self.0[i + limbs] >> bits;
            if bits > 0 && i + limbs + 1 < 8 {
                out[i] |= self.0[i + limbs + 1] << (64 - bits);
            }
        }
        W(out)
    }

    /// Quotient and remainder, by long division (a divisor under 2^256).
    pub fn divrem(self, d: W) -> (W, W) {
        assert!(!d.is_zero(), "a division by zero");
        let (mut q, mut r) = (W::ZERO, W::ZERO);
        for i in (0..self.bits()).rev() {
            r = r.shl(1);
            if self.bit(i) {
                r.0[0] |= 1;
            }
            if r >= d {
                r = r.sub(d);
                q.0[(i / 64) as usize] |= 1 << (i % 64);
            }
        }
        (q, r)
    }
}

fn one() -> W {
    W::from_u128(1)
}

fn q96() -> W {
    one().shl(96)
}

/// FullMath.mulDiv: `a * b / d`, floored, the product whole.
pub fn mul_div(a: W, b: W, d: W) -> W {
    a.mul(b).divrem(d).0
}

/// FullMath.mulDivRoundingUp.
pub fn mul_div_up(a: W, b: W, d: W) -> W {
    let (q, r) = a.mul(b).divrem(d);
    if r.is_zero() {
        q
    } else {
        q.add(one())
    }
}

pub const MIN_TICK: i32 = -887_272;
pub const MAX_TICK: i32 = 887_272;

/// TickMath's factors: 2^128 / sqrt(1.0001)^(2^k), for k = 0..19 (checked against exact arithmetic to half a unit).
const K: [u128; 20] = [
    0xfffcb933bd6fad37aa2d162d1a594001,
    0xfff97272373d413259a46990580e213a,
    0xfff2e50f5f656932ef12357cf3c7fdcc,
    0xffe5caca7e10e4e61c3624eaa0941cd0,
    0xffcb9843d60f6159c9db58835c926644,
    0xff973b41fa98c081472e6896dfb254c0,
    0xff2ea16466c96a3843ec78b326b52861,
    0xfe5dee046a99a2a811c461f1969c3053,
    0xfcbe86c7900a88aedcffc83b479aa3a4,
    0xf987a7253ac413176f2b074cf7815e54,
    0xf3392b0822b70005940c7a398e4b70f3,
    0xe7159475a2c29b7443b29c7fa6e889d9,
    0xd097f3bdfd2022b8845ad8f792aa5825,
    0xa9f746462d870fdf8a65dc1f90e061e5,
    0x70d869a156d2a1b890bb3df62baf32f7,
    0x31be135f97d08fd981231505542fcfa6,
    0x9aa508b5b7a84e1c677de54f3e99bc9,
    0x5d6af8dedb81196699c329225ee604,
    0x2216e584f5fa1ea926041bedfe98,
    0x48a170391f7dc42444e8fa2,
];

/// TickMath.getSqrtRatioAtTick: sqrt(1.0001^tick) in Q64.96, as the pool has it. None past the ticks.
pub fn sqrt_at(tick: i32) -> Option<W> {
    if !(MIN_TICK..=MAX_TICK).contains(&tick) {
        return None;
    }
    let abs = tick.unsigned_abs();
    let mut ratio = if abs & 1 != 0 { W::from_u128(K[0]) } else { one().shl(128) };
    for (k, f) in K.iter().enumerate().skip(1) {
        if abs & (1 << k) != 0 {
            ratio = ratio.mul(W::from_u128(*f)).shr(128);
        }
    }
    if tick > 0 {
        ratio = one().shl(256).sub(one()).divrem(ratio).0;
    }
    // Q128.128 to Q128.96, rounded up
    let up = ratio.0[0] & 0xffff_ffff != 0;
    Some(if up { ratio.shr(32).add(one()) } else { ratio.shr(32) })
}

/// The pool's least and greatest prices (a price at them is no price).
pub fn min_sqrt() -> W {
    W::from_u128(4_295_128_739)
}

pub fn max_sqrt() -> W {
    sqrt_at(MAX_TICK).unwrap()
}

/// SqrtPriceMath.getAmount0Delta: token0 between two roots at a liquidity.
pub fn amount0_delta(a: W, b: W, l: u128, up: bool) -> Option<W> {
    let (a, b) = if a > b { (b, a) } else { (a, b) };
    if a.is_zero() {
        return None;
    }
    let (n1, n2) = (W::from_u128(l).shl(96), b.sub(a));
    Some(if up {
        let (q, r) = mul_div_up(n1, n2, b).divrem(a);
        if r.is_zero() {
            q
        } else {
            q.add(one())
        }
    } else {
        mul_div(n1, n2, b).divrem(a).0
    })
}

/// SqrtPriceMath.getAmount1Delta: token1 between two roots at a liquidity.
pub fn amount1_delta(a: W, b: W, l: u128, up: bool) -> W {
    let (a, b) = if a > b { (b, a) } else { (a, b) };
    if up {
        mul_div_up(W::from_u128(l), b.sub(a), q96())
    } else {
        mul_div(W::from_u128(l), b.sub(a), q96())
    }
}

/// The tokens a liquidity is between roots `a` and `b` at the price's root `p`, as the pool computes them: rounded up
/// for a mint, down for a burn. (The pool's own test is by its tick; below `a` and from `b` up are the same test.)
pub fn amounts_at(p: W, a: W, b: W, l: u128, up: bool) -> Option<(u128, u128)> {
    if p < a {
        Some((amount0_delta(a, b, l, up)?.to_u128()?, 0))
    } else if p < b {
        Some((amount0_delta(p, b, l, up)?.to_u128()?, amount1_delta(a, p, l, up).to_u128()?))
    } else {
        Some((0, amount1_delta(a, b, l, up).to_u128()?))
    }
}

/// LiquidityAmounts.getLiquidityForAmounts, as the position manager computes a mint's liquidity (each side cast to 128
/// bits, which reverts there past them: none here).
pub fn liquidity_for(p: W, a: W, b: W, d0: u128, d1: u128) -> Option<u128> {
    let (a, b) = if a > b { (b, a) } else { (a, b) };
    if a == b || a.is_zero() {
        return None;
    }
    let for0 = |a: W, b: W| mul_div(W::from_u128(d0), mul_div(a, b, q96()), b.sub(a)).to_u128();
    let for1 = |a: W, b: W| mul_div(W::from_u128(d1), q96(), b.sub(a)).to_u128();
    if p <= a {
        for0(a, b)
    } else if p < b {
        // (p strictly between: neither difference is zero)
        Some(for0(p, b)?.min(for1(a, p)?))
    } else {
        for1(a, b)
    }
}

/// A root moved by a factor (`sqrt(1 +- tol)`), kept within the pool's prices.
pub fn scaled(p: W, factor: f64) -> W {
    let f = (factor * 2f64.powi(64)).round() as u128;
    p.mul(W::from_u128(f)).shr(64).max(min_sqrt()).min(max_sqrt().sub(one()))
}

/// A Q64.96 root as a float of the root (raw token1 a raw token0).
pub fn root_f(p: W) -> f64 {
    let mut v = 0f64;
    for i in (0..8).rev() {
        v = v * 2f64.powi(64) + p.0[i] as f64;
    }
    v / 2f64.powi(96)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> W {
        s.bytes().fold(W::ZERO, |w, c| w.mul(W::from_u128(10)).add(W::from_u128((c - b'0') as u128)))
    }

    #[test]
    fn the_pools_roots_at_their_ticks() {
        // the pool's own ends, its middle, and roots computed apart (Python's integers, the same factors, 2026-12-17)
        let known = [
            (0, "79228162514264337593543950336"),
            (1, "79232123823359799118286999568"),
            (-1, "79224201403219477170569942574"),
            (MIN_TICK, "4295128739"),
            (MAX_TICK, "1461446703485210103287273052203988822378723970342"),
            (-886_980, "4358294448"),
            (-886_560, "4450781724"),
            (61_200, "1689484671169146701639038885784"),
            (61_380, "1704757895983847518230427316680"),
            (62_400, "1793951187172699337520841248141"),
            (-59_880, "3968870371145056748086656417"),
            (-60_060, "3933312565792338283642477369"),
            (300_000, "258804076732718222382218977114942914"),
            (300_420, "264296152720536209075788115634734408"),
            (-660_180, "366412063920242"),
            (-659_760, "374187686790285"),
        ];
        for (t, v) in known {
            assert_eq!(sqrt_at(t), Some(n(v)), "tick {t}");
        }
        assert_eq!((sqrt_at(MAX_TICK + 1), sqrt_at(MIN_TICK - 1)), (None, None));
        // and close to the float of the root everywhere
        for t in (-880_000..880_000).step_by(37_123) {
            let f = crate::uni::root_at(t);
            assert!((root_f(sqrt_at(t).unwrap()) / f - 1.0).abs() < 1e-9, "tick {t}");
        }
    }

    #[test]
    fn amounts_and_liquidity_as_the_pool_computes_them() {
        // Codex's case: above the range [-886980, -886560), this liquidity is 999,999,999 of token1 when burnt
        let l = 856_638_512_245_342_133_263_217_205_532u128;
        let (a, b) = (sqrt_at(-886_980).unwrap(), sqrt_at(-886_560).unwrap());
        assert_eq!(amounts_at(sqrt_at(-886_460).unwrap(), a, b, l, false), Some((0, 999_999_999)));
        assert_eq!(amounts_at(sqrt_at(-886_460).unwrap(), a, b, l, true), Some((0, 1_000_000_000)));
        // a mint's liquidity never asks for more than it was given
        let (a, b, p) = (sqrt_at(61_200).unwrap(), sqrt_at(61_380).unwrap(), n("1697000000000000000000000000000"));
        let liq = liquidity_for(p, a, b, 1_366_295, 378_211_301).unwrap();
        let (x, y) = amounts_at(p, a, b, liq, true).unwrap();
        assert!(x <= 1_366_295 && y <= 378_211_301 && (x > 1_300_000 || y > 370_000_000), "{x} {y}");
        // division, shifts, products
        let big = one().shl(255).add(W::from_u128(12345));
        assert_eq!(big.mul(W::from_u128(3)).divrem(W::from_u128(3)).0, big);
        assert_eq!(big.shr(255).to_u128(), Some(1));
        assert_eq!(mul_div_up(W::from_u128(7), W::from_u128(3), W::from_u128(2)).to_u128(), Some(11));
        assert_eq!(scaled(q96(), 1.0), q96());
    }
}
