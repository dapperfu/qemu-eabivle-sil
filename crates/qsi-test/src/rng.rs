// e200 fork only. Not an upstream QEMU file.

//! Seeded, deterministic random numbers for scenario parameters.
//!
//! SplitMix64 (Steele, Lea and Flood, "Fast splittable pseudorandom
//! number generators", OOPSLA 2014). The same seed gives the same
//! sequence on every host and every Rust version, which a scenario needs
//! to be repeated; no external crate decides the stream.

/// A SplitMix64 stream.
#[derive(Clone, Debug)]
pub struct Rng {
    state: u64,
}

impl Rng {
    /// A stream that starts from `seed`.
    ///
    /// # Examples
    ///
    /// ```
    /// use qsi_test::Rng;
    /// let mut a = Rng::new(7);
    /// let mut b = Rng::new(7);
    /// assert_eq!(a.next_u64(), b.next_u64());
    /// ```
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// The stream of one repetition of a scenario: a function of the
    /// scenario seed and the repetition number only.
    pub fn for_repetition(seed: u64, repetition: u32) -> Self {
        let mut mix = Self::new(seed ^ u64::from(repetition).wrapping_mul(0xA076_1D64_78BD_642F));
        Self::new(mix.next_u64())
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A uniformly distributed integer in `lo..=hi`. `lo > hi` swaps them.
    pub fn range_i64(&mut self, lo: i64, hi: i64) -> i64 {
        let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        let span = (hi as i128 - lo as i128 + 1) as u128;
        if span > u128::from(u64::MAX) {
            return self.next_u64() as i64;
        }
        let span = span as u64;
        // Rejection sampling: no modulo bias.
        let zone = u64::MAX - (u64::MAX % span);
        loop {
            let r = self.next_u64();
            if r < zone {
                return (lo as i128 + (r % span) as i128) as i64;
            }
        }
    }

    /// An index in `0..len`. `len` must not be zero.
    pub fn index(&mut self, len: usize) -> usize {
        self.range_i64(0, len as i64 - 1) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_sequence() {
        // Reference values of SplitMix64 for seed 1234567.
        let mut r = Rng::new(1_234_567);
        assert_eq!(r.next_u64(), 6_457_827_717_110_365_317);
        assert_eq!(r.next_u64(), 3_203_168_211_198_807_973);
    }

    #[test]
    fn range_is_inclusive_and_bounded() {
        let mut r = Rng::new(1);
        let mut seen = [false; 3];
        for _ in 0..200 {
            let v = r.range_i64(-1, 1);
            assert!((-1..=1).contains(&v));
            seen[(v + 1) as usize] = true;
        }
        assert!(seen.iter().all(|s| *s));
        assert_eq!(r.range_i64(5, 5), 5);
    }

    #[test]
    fn repetitions_differ_but_repeat() {
        let a = Rng::for_repetition(42, 0).next_u64();
        let b = Rng::for_repetition(42, 1).next_u64();
        assert_ne!(a, b);
        assert_eq!(a, Rng::for_repetition(42, 0).next_u64());
    }
}
