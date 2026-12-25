//! The random number generator: xoshiro256++, seeded through SplitMix64.
//!
//! Randomness is state. A generator lives in the module state that uses it, is recorded
//! with it, and is never global. TyrSharp gets a copy of this generator for parity runs, so
//! the conversions below are part of the contract, not an implementation detail.

use glam::Vec2;

use crate::math::{self, TAU};
use crate::schema::{FieldDesc, Kind, Record, TypeDesc};

/// xoshiro256++ 1.0 by David Blackman and Sebastiano Vigna (public domain).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct Rng {
    s: [u64; 4],
}

/// The output function of SplitMix64. A bijection: different inputs give different outputs.
const fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

impl Rng {
    /// The state is the first four outputs of SplitMix64 started at `seed`, as the authors
    /// of xoshiro recommend. Every seed is good, zero included.
    pub const fn new(seed: u64) -> Self {
        const GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;
        Self {
            s: [
                mix(seed.wrapping_add(GAMMA)),
                mix(seed.wrapping_add(GAMMA.wrapping_mul(2))),
                mix(seed.wrapping_add(GAMMA.wrapping_mul(3))),
                mix(seed.wrapping_add(GAMMA.wrapping_mul(4))),
            ],
        }
    }

    /// The generator for job number `stream` of a run seeded with `seed`:
    /// `new(mix(mix(seed) + stream))`. It depends on nothing but the two numbers, so a job
    /// draws the same values on any thread and in any order.
    ///
    /// Derived by seeding, not with the generator's jump function: jump `n` costs `256 n`
    /// draws, and the sequences are so short against a period of 2^256 that two random
    /// starting points never overlap in practice. Both numbers are mixed because callers
    /// use consecutive values for each, and a plain sum would make (1, 2) equal (2, 1).
    pub const fn stream(seed: u64, stream: u64) -> Self {
        Self::new(mix(mix(seed).wrapping_add(stream)))
    }

    pub const fn next_u64(&mut self) -> u64 {
        let s = &mut self.s;
        let result = s[0].wrapping_add(s[3]).rotate_left(23).wrapping_add(s[0]);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        result
    }

    /// Uniform in `[0, 1)`: the top 24 bits of one draw, times 2^-24. Exact, no rounding.
    pub const fn f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 * (1.0 / (1u32 << 24) as f32)
    }

    /// Uniform in `[0, 1)`: the top 53 bits of one draw, times 2^-53. Exact, no rounding.
    pub const fn f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// Uniform between `lo` and `hi`: `f32() * (hi - lo) + lo`. The result is rounded, so
    /// `hi` itself can come out, rarely.
    pub const fn range(&mut self, lo: f32, hi: f32) -> f32 {
        self.f32() * (hi - lo) + lo
    }

    /// A whole number in `[0, n)`, every value equally likely. Panics when `n` is zero.
    ///
    /// Lemire's method on the top 32 bits of a draw: `(draw * n) >> 32`, drawing again when
    /// the low 32 bits of the product are below `2^32 mod n`.
    pub const fn below(&mut self, n: u32) -> u32 {
        assert!(n > 0);
        let reject_below = n.wrapping_neg() % n;
        loop {
            let product = (self.next_u64() >> 32) * n as u64;
            if product as u32 >= reject_below {
                return (product >> 32) as u32;
            }
        }
    }

    /// A point in the axis-aligned rectangle between two corners. Draws x, then y.
    pub const fn in_rect(&mut self, min: Vec2, max: Vec2) -> Vec2 {
        let x = self.range(min.x, max.x);
        let y = self.range(min.y, max.y);
        Vec2::new(x, y)
    }

    /// A point in the disc, uniform over its area. Draws the angle, then the radius.
    pub fn in_circle(&mut self, center: Vec2, radius: f32) -> Vec2 {
        let (sin, cos) = math::sin_cos(self.range(0.0, TAU));
        // The area within r grows with r², hence the root.
        center + Vec2::new(cos, sin) * (self.f32().sqrt() * radius)
    }
}

/// By hand because `read` refuses the all-zero state, from which xoshiro never leaves.
impl Record for Rng {
    const SIZE: usize = <[u64; 4]>::SIZE;
    const DESC: &'static TypeDesc = &TypeDesc {
        name: "Rng",
        size: Self::SIZE,
        kind: Kind::Struct(&[FieldDesc { name: "s", offset: 0, ty: <[u64; 4]>::DESC }]),
    };
    fn write(&self, out: &mut [u8]) {
        self.s.write(out);
    }
    fn read(bytes: &[u8]) -> Option<Self> {
        let s = Record::read(bytes)?;
        (s != [0; 4]).then_some(Self { s })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_reference_xoshiro256plusplus() {
        // The first outputs of the authors' xoshiro256plusplus.c from the state 1, 2, 3, 4.
        let mut rng = Rng { s: [1, 2, 3, 4] };
        for expected in [
            41943041,
            58720359,
            3588806011781223,
            3591011842654386,
            9228616714210784205,
            9973669472204895162,
            14011001112246962877,
            12406186145184390807,
            15849039046786891736,
            10450023813501588000,
        ] {
            assert_eq!(rng.next_u64(), expected);
        }
    }

    #[test]
    fn seeds_with_the_reference_splitmix64() {
        // The first outputs of the authors' splitmix64.c from 1234567.
        assert_eq!(
            Rng::new(1234567).s,
            [6457827717110365317, 3203168211198807973, 9817491932198370423, 4593380528125082431]
        );
    }

    #[test]
    fn floats_use_the_documented_bits() {
        let mut raw = Rng::new(5);
        let mut single = raw;
        let mut double = raw;
        for _ in 0..10_000 {
            let bits = raw.next_u64();
            let (a, b) = (single.f32(), double.f64());
            assert_eq!(a as f64 * 16_777_216.0, (bits >> 40) as f64);
            assert_eq!(b * 9_007_199_254_740_992.0, (bits >> 11) as f64);
            assert!((0.0..1.0).contains(&a) && (0.0..1.0).contains(&b));
        }
    }

    #[test]
    fn below_is_unbiased() {
        let mut rng = Rng::new(11);
        // 2^32 is 4/3 of this n. Reducing a draw with `%` would favour the lowest third of the
        // values, and a multiply without the rejection every third value.
        let n = 3 << 30;
        let mut thirds = [0u32; 3];
        let mut residues = [0u32; 3];
        for _ in 0..300_000 {
            let v = rng.below(n);
            thirds[(v >> 30) as usize] += 1;
            residues[(v % 3) as usize] += 1;
        }
        // Five standard deviations of the count are 1291.
        for count in thirds.into_iter().chain(residues) {
            assert!(count.abs_diff(100_000) < 1300, "{thirds:?} {residues:?}");
        }
        assert_eq!(rng.below(1), 0);
        for _ in 0..1000 {
            assert!(rng.below(u32::MAX) < u32::MAX);
        }
    }

    #[test]
    fn shapes_are_filled_evenly() {
        let mut rng = Rng::new(3);
        let (min, max) = (Vec2::new(-10.0, 5.0), Vec2::new(30.0, 6.0));
        let center = Vec2::new(100.0, -50.0);
        let (mut sum, mut inner) = (Vec2::ZERO, 0);
        const DRAWS: i32 = 20_000;
        for _ in 0..DRAWS {
            let p = rng.in_rect(min, max);
            assert!(p.cmpge(min).all() && p.cmple(max).all());
            sum += p;
            let q = rng.in_circle(center, 20.0);
            assert!(q.distance(center) <= 20.001);
            inner += (q.distance(center) < 10.0) as i32;
        }
        let mean = sum / DRAWS as f32;
        assert!((mean - Vec2::new(10.0, 5.5)).abs().cmplt(Vec2::new(0.5, 0.02)).all(), "{mean}");
        // A quarter of the area lies within half the radius.
        assert!((inner - DRAWS / 4).abs() < 320, "{inner}");
    }

    #[test]
    fn streams_differ_between_neighbouring_seeds_and_jobs() {
        let mut firsts = Vec::new();
        for seed in 0..100 {
            for stream in 0..100 {
                firsts.push(Rng::stream(seed, stream).next_u64());
            }
        }
        firsts.sort_unstable();
        firsts.dedup();
        assert_eq!(firsts.len(), 100 * 100);

        // Draws of neighbouring streams must not be correlated.
        let (mut a, mut b) = (Rng::stream(1, 0), Rng::stream(1, 1));
        const DRAWS: usize = 100_000;
        let product: f64 = (0..DRAWS).map(|_| (a.f64() - 0.5) * (b.f64() - 0.5)).sum();
        assert!((product / DRAWS as f64 * 12.0).abs() < 0.016);
    }

    #[test]
    fn recorded_state_continues_the_sequence() {
        let mut rng = Rng::new(77);
        rng.next_u64();
        let mut bytes = [0; Rng::SIZE];
        rng.write(&mut bytes);
        let mut copy = Rng::read(&bytes).unwrap();
        assert_eq!(copy, rng);
        assert_eq!(copy.next_u64(), rng.next_u64());
        assert_eq!(Rng::read(&[0; Rng::SIZE]), None);
        assert_eq!(Rng::read(&bytes[1..]), None);
    }
}
