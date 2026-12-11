//! The exact sum of `real` values, rounded once (ADR 0062).
//!
//! Every finite `f64` is an integer multiple of `2^-1074`, the least
//! subnormal, below `2^1024`.  So a sum of up to `2^64` of them is an
//! integer below `2^2162` in those units, which a two's-complement integer
//! of [`LIMBS`] 64-bit limbs holds exactly.  Adding is exact and order-free,
//! and so is removing an added value; the result is rounded to the nearest
//! `f64`, ties to even, only when it is read.  This is a Kulisch-style
//! accumulator; it trades a few hundred bytes per sum for a result that no
//! order, split, or parallel plan can change.

/// 36 limbs, 2304 bits: the 2162 the sum can need, and a sign.
const LIMBS: usize = 36;

/// The exact sum of the values added so far.
#[derive(Clone)]
pub(super) struct ExactSum {
    limbs: [u64; LIMBS],
}

impl ExactSum {
    pub(super) fn new() -> ExactSum {
        ExactSum { limbs: [0; LIMBS] }
    }

    /// Add a finite value exactly.
    pub(super) fn add(&mut self, x: f64) {
        debug_assert!(x.is_finite(), "a `real` is always finite");
        let bits = x.to_bits();
        let exponent = (bits >> 52) & 0x7ff;
        let fraction = bits & ((1 << 52) - 1);
        // `x = m * 2^shift` in units of `2^-1074`.
        let (m, shift) = if exponent == 0 {
            (fraction, 0)
        } else {
            (fraction | (1 << 52), exponent - 1)
        };
        if m == 0 {
            return;
        }
        let limb = (shift / 64) as usize;
        let wide = u128::from(m) << (shift % 64);
        let parts = [wide as u64, (wide >> 64) as u64];
        if bits >> 63 == 0 {
            self.add_at(limb, parts);
        } else {
            self.sub_at(limb, parts);
        }
    }

    fn add_at(&mut self, limb: usize, parts: [u64; 2]) {
        let mut carry = 0u64;
        for (i, slot) in self.limbs.iter_mut().enumerate().skip(limb) {
            let part = parts.get(i - limb).copied().unwrap_or(0);
            if part == 0 && carry == 0 {
                if i > limb + 1 {
                    return;
                }
                continue;
            }
            let (s1, c1) = slot.overflowing_add(part);
            let (s2, c2) = s1.overflowing_add(carry);
            *slot = s2;
            carry = u64::from(c1 || c2);
        }
    }

    fn sub_at(&mut self, limb: usize, parts: [u64; 2]) {
        let mut borrow = 0u64;
        for (i, slot) in self.limbs.iter_mut().enumerate().skip(limb) {
            let part = parts.get(i - limb).copied().unwrap_or(0);
            if part == 0 && borrow == 0 {
                if i > limb + 1 {
                    return;
                }
                continue;
            }
            let (s1, b1) = slot.overflowing_sub(part);
            let (s2, b2) = s1.overflowing_sub(borrow);
            *slot = s2;
            borrow = u64::from(b1 || b2);
        }
    }

    /// The sum rounded to the nearest `f64`, ties to even; `None` when it
    /// is beyond the `real` range.
    pub(super) fn round(&self) -> Option<f64> {
        let negative = self.limbs[LIMBS - 1] >> 63 == 1;
        let mut mag = self.limbs;
        if negative {
            // Two's complement: invert and add one.
            let mut carry = true;
            for slot in &mut mag {
                let (s, c) = (!*slot).overflowing_add(u64::from(carry));
                *slot = s;
                carry = c;
            }
        }
        let Some(top) = mag.iter().rposition(|&l| l != 0) else {
            return Some(0.0);
        };
        // The position of the leading bit, in units of `2^-1074`.
        let p = top * 64 + 63 - mag[top].leading_zeros() as usize;
        let value = if p < 53 {
            // Below `2^-1021`: exact, a subnormal or the least normals.
            mag[0] as f64 * f64::from_bits(1)
        } else {
            let mut m = bits_at(&mag, p - 52, 53);
            let round = bit_at(&mag, p - 53);
            let sticky = any_below(&mag, p - 53);
            let mut lead = p;
            if round && (sticky || m & 1 == 1) {
                m += 1;
                if m == 1 << 53 {
                    m >>= 1;
                    lead += 1;
                }
            }
            // The leading bit's weight is `2^(lead - 1074)`, so its biased
            // exponent is `lead - 1074 + 1023`; `lead >= 53` keeps it positive.
            let biased = (lead - 51) as u64;
            if biased > 2046 {
                return None;
            }
            f64::from_bits((biased << 52) | (m & ((1 << 52) - 1)))
        };
        Some(if negative { -value } else { value })
    }
}

fn bit_at(mag: &[u64; LIMBS], i: usize) -> bool {
    mag[i / 64] >> (i % 64) & 1 == 1
}

/// `len` (at most 64) bits starting at bit `from`, as an integer.
fn bits_at(mag: &[u64; LIMBS], from: usize, len: usize) -> u64 {
    let limb = from / 64;
    let off = from % 64;
    let lo = u128::from(mag[limb]);
    let hi = mag.get(limb + 1).map_or(0, |&l| u128::from(l));
    let wide = (lo | (hi << 64)) >> off;
    (wide as u64) & ((1u64 << len) - 1)
}

/// Whether any bit strictly below bit `i` is set.
fn any_below(mag: &[u64; LIMBS], i: usize) -> bool {
    let limb = i / 64;
    let partial = mag[limb] & ((1u64 << (i % 64)) - 1);
    partial != 0 || mag[..limb].iter().any(|&l| l != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(xs: &[f64]) -> Option<f64> {
        let mut acc = ExactSum::new();
        for &x in xs {
            acc.add(x);
        }
        acc.round()
    }

    #[test]
    fn the_sum_is_exact_then_rounded_once() {
        // Naive left-to-right summation gives 0.0 and 2.0 here.
        assert_eq!(sum(&[1e100, 1.0, -1e100]), Some(1.0));
        assert_eq!(sum(&[1.0, 1e100, 1.0, -1e100]), Some(2.0));
        // 0.1 + 0.2 rounded once is 0.30000000000000004, as one addition is.
        assert_eq!(sum(&[0.1, 0.2]), Some(0.1 + 0.2));
        // A tie rounds to even: 2^53 + 1 is halfway, and stays 2^53.
        let two53 = 9007199254740992.0;
        assert_eq!(sum(&[two53, 1.0]), Some(two53));
        assert_eq!(sum(&[two53, 1.0, 1e-300]), Some(two53 + 2.0));
        assert_eq!(sum(&[]), Some(0.0));
        assert_eq!(sum(&[-0.0]), Some(0.0));
    }

    #[test]
    fn every_order_gives_the_same_bits() {
        let xs = [1e16, 3.25159, -1e16, 2.5e-8, 7.0, -0.3, 1e-310, 123456.789];
        let reference = sum(&xs);
        let mut perm = xs;
        for i in 0..64 {
            perm.rotate_left(i % xs.len());
            perm.swap(i % 3, (i * 5) % xs.len());
            assert_eq!(sum(&perm), reference);
        }
    }

    #[test]
    fn the_extremes_are_exact_and_overflow_only_at_the_end() {
        let max = f64::MAX;
        let tiny = f64::from_bits(1);
        assert_eq!(sum(&[max, max, -max]), Some(max));
        assert_eq!(sum(&[max, max]), None);
        assert_eq!(sum(&[-max, -max]), None);
        assert_eq!(sum(&[tiny, tiny, tiny]), Some(3.0 * tiny));
        assert_eq!(sum(&[-tiny]), Some(-tiny));
        assert_eq!(
            sum(&[f64::MIN_POSITIVE, -tiny]),
            Some(f64::MIN_POSITIVE - tiny)
        );
        // Adding then removing the same value leaves nothing behind.
        assert_eq!(sum(&[0.1, 0.7, -0.1]), Some(0.7));
    }

    #[test]
    fn it_agrees_with_one_rounded_addition() {
        // A sum of two is one IEEE addition, which is correctly rounded.
        let samples = [
            0.0, 1.0, -1.0, 0.1, -0.7, 1e300, -1e-300, 3.5e-320, 2.2e15, 6.02e23, -9.81, 1.5,
        ];
        for &a in &samples {
            for &b in &samples {
                let ieee = a + b;
                assert_eq!(sum(&[a, b]), Some(ieee + 0.0), "{a} + {b}");
            }
        }
    }
}
