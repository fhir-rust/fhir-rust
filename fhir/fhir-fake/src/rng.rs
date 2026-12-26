//! The generator's pseudo-random number source.
//!
//! The bits come from `rand_chacha`'s ChaCha8 — a vetted dependency, as
//! `spec/rust-checked-arithmetic` requires of any random generator
//! (`RCA-EXC-3`): it forbids the wrapping arithmetic every PRNG is made of in
//! workspace code. ChaCha's output is fixed by the algorithm, and `rand_chacha`
//! documents its stream as portable and reproducible, so a seed still gives
//! the same output on every platform. A change of `rand_chacha` major version
//! would be a change to this crate's seeded output, and is recorded as such.
//!
//! It is **not** used here for secrecy — the output is test data, and the
//! point is that anyone can reproduce it.

use rand_chacha::ChaCha8Rng;
use rand_chacha::rand_core::{Rng as _, SeedableRng};

/// A seeded, reproducible stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rng {
    inner: ChaCha8Rng,
}

impl Rng {
    /// A stream starting from `seed`. Equal seeds give equal streams.
    pub(crate) fn new(seed: u64) -> Self {
        Self {
            inner: ChaCha8Rng::seed_from_u64(seed),
        }
    }

    /// The next 64 uniformly distributed bits.
    pub(crate) fn next_u64(&mut self) -> u64 {
        self.inner.next_u64()
    }

    /// A value in `0..n`; `0` when `n` is zero.
    ///
    /// Lemire's multiply-shift: the high word of a 64×64-bit product. Its bias
    /// is at most `n / 2^64`, which no test-data consumer can observe.
    pub(crate) fn below(&mut self, n: u64) -> u64 {
        // A product of two 64-bit values always fits in 128 bits, and its high
        // half in 64; the fallback 0 is unreachable but keeps the bound visible.
        u128::from(self.next_u64())
            .checked_mul(u128::from(n))
            .and_then(|wide| u64::try_from(wide >> 64).ok())
            .unwrap_or(0)
    }

    /// A value in `lo..=hi` (or `lo` when `hi < lo`).
    pub(crate) fn between(&mut self, lo: u64, hi: u64) -> u64 {
        if hi <= lo {
            return lo;
        }
        // `hi - lo` cannot underflow (checked above). The span `hi - lo + 1`
        // overflows only for the full 0..=u64::MAX range, where every u64 is
        // in range and a raw draw is the answer.
        let Some(span) = (hi - lo).checked_add(1) else {
            return self.next_u64();
        };
        lo.checked_add(self.below(span)).unwrap_or(hi)
    }

    /// An index into a collection of `len` items.
    pub(crate) fn index(&mut self, len: usize) -> usize {
        // usize is at most 64 bits on every platform Rust supports, and the
        // result is below `len`, so neither conversion can lose anything.
        usize::try_from(self.below(len as u64)).unwrap_or(0)
    }

    /// `true` with probability `p` (clamped to `0.0..=1.0`).
    pub(crate) fn chance(&mut self, p: f64) -> bool {
        if p <= 0.0 {
            return false;
        }
        if p >= 1.0 {
            return true;
        }
        // The top 53 bits as a uniform double in [0, 1).
        #[allow(clippy::cast_precision_loss)] // 53 bits fit a double's mantissa exactly
        let unit = (self.next_u64() >> 11) as f64 / (1_u64 << 53) as f64;
        unit < p
    }

    /// A uniformly chosen element of a non-empty slice.
    pub(crate) fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        if items.is_empty() {
            return None;
        }
        items.get(self.index(items.len()))
    }

    /// Shuffle a slice in place (Fisher–Yates).
    pub(crate) fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = self.index(i + 1);
            items.swap(i, j);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PINNED: [u64; 3] = [
        13_080_132_717_333_068_652,
        8_594_738_769_458_413_623,
        12_896_916_468_484_187_878,
    ];

    #[test]
    fn equal_seeds_give_equal_streams() {
        let mut a = Rng::new(42);
        let mut b = Rng::new(42);
        for _ in 0..100 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
    }

    #[test]
    fn different_seeds_diverge() {
        assert_ne!(Rng::new(1).next_u64(), Rng::new(2).next_u64());
    }

    /// Pins the stream for seed 0, so a refactor or a dependency upgrade
    /// cannot silently change every seed's output.
    #[test]
    fn matches_the_pinned_stream() {
        let mut rng = Rng::new(0);
        let first: Vec<u64> = (0..3).map(|_| rng.next_u64()).collect();
        assert_eq!(first, PINNED);
    }

    #[test]
    fn between_handles_the_full_range() {
        let mut rng = Rng::new(1);
        let _ = rng.between(0, u64::MAX);
        assert_eq!(rng.between(u64::MAX, u64::MAX), u64::MAX);
    }

    #[test]
    fn bounded_helpers_stay_in_bounds() {
        let mut rng = Rng::new(7);
        for _ in 0..1_000 {
            assert!(rng.below(10) < 10);
            let v = rng.between(3, 5);
            assert!((3..=5).contains(&v));
            assert!(rng.index(4) < 4);
        }
        assert_eq!(rng.below(0), 0);
        assert_eq!(rng.between(9, 2), 9);
        assert!(!rng.chance(0.0));
        assert!(rng.chance(1.0));
        assert_eq!(rng.pick::<u8>(&[]), None);
    }

    #[test]
    fn shuffle_is_a_permutation() {
        let mut rng = Rng::new(3);
        let mut items: Vec<u32> = (0..20).collect();
        rng.shuffle(&mut items);
        let mut sorted = items.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..20).collect::<Vec<_>>());
    }
}
