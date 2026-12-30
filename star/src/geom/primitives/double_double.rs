//! Clean-room double-double (`~106`-bit) IEEE-754 arithmetic built from non-overlapping pairs
//! of `f64` values (`hi + lo` with `|lo| <= 0.5 * ulp(hi)`).
//!
//! Algorithms follow the published, formally verified building blocks:
//! - Dekker (1971) `fast_two_sum` & Knuth (1969) `two_sum`
//! - Ogita, Rump & Oishi (2005) FMA `two_prod` (`f64::mul_add` — exact across normal and
//!   subnormal ranges without Dekker significand splitting)
//! - Joldeș, Muller & Popescu (2017, ACM TOMS 44(2)): Algorithms 6 (`Add`/`Sub`, `<= 3 u²`),
//!   9 (`Mul<f64>`, `<= 2 u²`), 12 (`Mul`, `<= 4 u²`), and 17 (`Div`, `<= 9.8 u²`)
//! - 1-step Newton square root (`<= 3.33 u²`, `u = 2^-53`)
//!
//! Every arithmetic operation produces a canonical non-overlapping pair and preserves clean
//! IEEE-754 behavior on overflow, signed infinities, and `NaN`.

use core::{
    cmp::Ordering,
    ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Sub, SubAssign},
};

/// Error-free transformation `a + b = hi + lo` assuming `|a| >= |b|` (Dekker `FastTwoSum`).
#[inline]
const fn fast_two_sum(a: f64, b: f64) -> DoubleDouble {
    let s = a + b;
    let z = s - a;
    DoubleDouble { hi: s, lo: b - z }
}

/// Error-free transformation `a + b = hi + lo` for arbitrary finite `a, b` (Knuth `TwoSum`).
#[inline]
const fn two_sum(a: f64, b: f64) -> DoubleDouble {
    let s = a + b;
    let b_virt = s - a;
    let a_virt = s - b_virt;
    let err = (a - a_virt) + (b - b_virt);
    DoubleDouble { hi: s, lo: err }
}

/// Error-free transformation `a * b = hi + lo` using hardware/IEEE FMA (Ogita–Rump–Oishi 2005).
#[inline]
fn two_prod(a: f64, b: f64) -> DoubleDouble {
    let p = a * b;
    DoubleDouble {
        hi: p,
        lo: a.mul_add(b, -p),
    }
}

/// Double-double floating-point number (`hi + lo`, ~106 bits of significand).
#[must_use]
#[derive(Copy, Clone, Debug, Default)]
pub(in crate::geom) struct DoubleDouble {
    hi: f64,
    lo: f64,
}

impl DoubleDouble {
    pub const ZERO: Self = Self { hi: 0.0, lo: 0.0 };
    pub const ONE: Self = Self { hi: 1.0, lo: 0.0 };
    pub const TWO: Self = Self { hi: 2.0, lo: 0.0 };
    /// Conservative effective unit roundoff scale for double-double (`2^-104 = 4·u² ≈ 4.93e-32`).
    pub const EPSILON: Self = Self::from_f64(f64::EPSILON * f64::EPSILON);

    #[inline]
    pub const fn from_f64(x: f64) -> Self {
        Self { hi: x, lo: 0.0 }
    }

    #[inline]
    pub const fn to_f64(self) -> f64 {
        self.hi
    }

    #[inline]
    pub const fn is_finite(self) -> bool {
        self.hi.is_finite() && self.lo.is_finite()
    }

    #[inline]
    pub const fn abs(self) -> Self {
        if self.hi < 0.0 || (self.hi == 0.0 && self.lo < 0.0) {
            Self {
                hi: -self.hi,
                lo: -self.lo,
            }
        } else {
            self
        }
    }

    #[inline]
    pub fn copysign(self, sign: Self) -> Self {
        let neg = sign.hi.is_sign_negative() && (sign.hi != 0.0 || sign.lo <= 0.0);
        let mag = self.abs();
        if neg { -mag } else { mag }
    }

    #[inline]
    pub fn min(self, other: Self) -> Self {
        if other < self { other } else { self }
    }

    #[inline]
    pub fn max(self, other: Self) -> Self {
        if other > self { other } else { self }
    }

    #[inline]
    pub fn clamp(self, lo: Self, hi: Self) -> Self {
        if self < lo {
            lo
        } else if self > hi {
            hi
        } else {
            self
        }
    }

    /// Multiplies `self` by an `f64` scalar (Joldeș–Muller–Popescu 2017 Algorithm 9, `<= 2 u²`).
    #[inline]
    fn mul_f64(self, rhs: f64) -> Self {
        if !self.is_finite() || !rhs.is_finite() {
            return Self::from_f64(self.hi * rhs);
        }
        let p = two_prod(self.hi, rhs);
        if !p.hi.is_finite() {
            return Self::from_f64(p.hi);
        }
        let cl = self.lo.mul_add(rhs, p.lo);
        let res = fast_two_sum(p.hi, cl);
        if res.is_finite() {
            res
        } else {
            Self::from_f64(self.hi * rhs)
        }
    }

    /// Exact integer-power-of-two scaling (no mantissa rounding unless subnormal/overflow).
    #[inline]
    pub const fn mul_pow2(self, scale: f64) -> Self {
        let hi = self.hi * scale;
        let lo = self.lo * scale;
        if hi.is_finite() && lo.is_finite() {
            Self { hi, lo }
        } else {
            Self::from_f64(hi)
        }
    }

    /// Overflow-safe midpoint `(self + other) / 2`.
    #[inline]
    pub fn midpoint(self, other: Self) -> Self {
        const HALF_MAX: f64 = f64::MAX * 0.5;
        if self.hi.abs() > HALF_MAX || other.hi.abs() > HALF_MAX {
            self.mul_pow2(0.5) + other.mul_pow2(0.5)
        } else {
            (self + other).mul_pow2(0.5)
        }
    }

    /// Monotonic convex interpolation `(1 - t) * self + t * other`, exact at `t ∈ {0, 1}`.
    #[inline]
    pub fn lerp(self, other: Self, t: Self) -> Self {
        if t == Self::ZERO {
            self
        } else if t == Self::ONE {
            other
        } else {
            (Self::ONE - t) * self + t * other
        }
    }

    /// Double-double square root via one Newton step (`<= 3.33 u²`, `u = 2^-53`),
    /// exact-scaled near `f64::MAX` to prevent `x * x` overflow.
    #[inline]
    pub fn sqrt(self) -> Self {
        const QUARTER_MAX: f64 = f64::MAX * 0.25;
        if self.hi < 0.0 || (self.hi == 0.0 && self.lo < 0.0) {
            return Self::from_f64(f64::NAN);
        }
        if self.hi == 0.0 && self.lo == 0.0 {
            return Self::ZERO;
        }
        if !self.is_finite() {
            return Self::from_f64(self.hi.sqrt());
        }
        if self.hi > QUARTER_MAX {
            return self.mul_pow2(0.25).sqrt().mul_pow2(2.0);
        }
        let x = self.hi.sqrt();
        let rem = self - two_prod(x, x);
        let delta = rem.hi / (2.0 * x);
        fast_two_sum(x, delta)
    }

    /// Overflow- and underflow-safe Euclidean norm `sqrt(self² + other²)` in double-double.
    #[inline]
    pub fn hypot(self, other: Self) -> Self {
        let a = self.abs();
        let b = other.abs();
        let (big, small) = if a >= b { (a, b) } else { (b, a) };
        if big.hi == 0.0 || !big.is_finite() {
            return big;
        }
        let r = small / big;
        big * (Self::ONE + r * r).sqrt()
    }

    /// Integer power via binary exponentiation (matching `f64::powi`, including `0^0 == 1`).
    #[inline]
    pub fn powi(self, exp: i32) -> Self {
        if exp == 0 {
            return Self::ONE;
        }
        let mut n = exp.unsigned_abs();
        let mut base = self;
        let mut acc = Self::ONE;
        while n > 0 {
            if (n & 1) != 0 {
                acc *= base;
            }
            n >>= 1;
            if n > 0 {
                base *= base;
            }
        }
        if exp < 0 { Self::ONE / acc } else { acc }
    }

    /// Returns `(sin, cos)` as an orthogonal unit vector in double-double (`sin² + cos² == 1`
    /// to ~106 bits) using `f64::sin_cos` (full Payne–Hanek reduction) re-normalized in
    /// double-double.
    #[inline]
    pub fn unit_sin_cos(radians: f64) -> (Self, Self) {
        let (s, c) = radians.sin_cos();
        let sd = Self::from_f64(s);
        let cd = Self::from_f64(c);
        let norm = cd.hypot(sd);
        if norm.hi == 0.0 || !norm.is_finite() {
            (sd, cd)
        } else {
            (sd / norm, cd / norm)
        }
    }
}

impl From<f64> for DoubleDouble {
    #[inline]
    fn from(x: f64) -> Self {
        Self::from_f64(x)
    }
}

impl PartialEq for DoubleDouble {
    #[inline]
    #[allow(clippy::float_cmp)]
    fn eq(&self, other: &Self) -> bool {
        if self.hi.is_nan() || self.lo.is_nan() || other.hi.is_nan() || other.lo.is_nan() {
            return false;
        }
        if self.hi == other.hi {
            self.hi.is_infinite() || self.lo == other.lo
        } else {
            false
        }
    }
}

impl PartialOrd for DoubleDouble {
    #[inline]
    #[allow(clippy::float_cmp)]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        if self.hi.is_nan() || self.lo.is_nan() || other.hi.is_nan() || other.lo.is_nan() {
            return None;
        }
        if self.hi == other.hi {
            if self.hi.is_infinite() {
                Some(Ordering::Equal)
            } else {
                self.lo.partial_cmp(&other.lo)
            }
        } else {
            self.hi.partial_cmp(&other.hi)
        }
    }
}

impl Neg for DoubleDouble {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self {
            hi: -self.hi,
            lo: -self.lo,
        }
    }
}

impl Add for DoubleDouble {
    type Output = Self;
    /// Accurate double-double addition (Joldeș–Muller–Popescu 2017 Algorithm 6, `<= 3 u²`).
    #[inline]
    fn add(self, rhs: Self) -> Self {
        if !self.is_finite() || !rhs.is_finite() {
            return Self::from_f64(self.hi + rhs.hi);
        }
        let hi_sum = two_sum(self.hi, rhs.hi);
        if !hi_sum.hi.is_finite() {
            return Self::from_f64(hi_sum.hi);
        }
        let lo_sum = two_sum(self.lo, rhs.lo);
        let carry = hi_sum.lo + lo_sum.hi;
        let mid = fast_two_sum(hi_sum.hi, carry);
        let rem = lo_sum.lo + mid.lo;
        let res = fast_two_sum(mid.hi, rem);
        if res.is_finite() {
            res
        } else {
            Self::from_f64(self.hi + rhs.hi)
        }
    }
}

impl AddAssign for DoubleDouble {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

impl Sub for DoubleDouble {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        self + (-rhs)
    }
}

impl SubAssign for DoubleDouble {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        *self = *self - rhs;
    }
}

impl Mul for DoubleDouble {
    type Output = Self;
    /// Accurate double-double multiplication (Joldeș–Muller–Popescu 2017 Algorithm 12, `<= 4 u²`).
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        if !self.is_finite() || !rhs.is_finite() {
            return Self::from_f64(self.hi * rhs.hi);
        }
        let p = two_prod(self.hi, rhs.hi);
        if !p.hi.is_finite() {
            return Self::from_f64(p.hi);
        }
        let tl0 = self.lo * rhs.lo;
        let tl1 = self.hi.mul_add(rhs.lo, tl0);
        let cl2 = self.lo.mul_add(rhs.hi, tl1);
        let res = fast_two_sum(p.hi, p.lo + cl2);
        if res.is_finite() {
            res
        } else {
            Self::from_f64(self.hi * rhs.hi)
        }
    }
}

impl MulAssign for DoubleDouble {
    #[inline]
    fn mul_assign(&mut self, rhs: Self) {
        *self = *self * rhs;
    }
}

impl Div for DoubleDouble {
    type Output = Self;
    /// Accurate double-double division (Joldeș–Muller–Popescu 2017 Algorithm 17, `<= 9.8 u²`),
    /// with exact power-of-two halving near `f64::MAX` to prevent `rhs * q1` overflow.
    #[inline]
    fn div(self, rhs: Self) -> Self {
        if !self.is_finite() || !rhs.is_finite() {
            return Self::from_f64(self.hi / rhs.hi);
        }
        let q1 = self.hi / rhs.hi;
        if !q1.is_finite() {
            return Self::from_f64(q1);
        }
        let prod = rhs.mul_f64(q1);
        let rem = self - prod;
        if !rem.is_finite() {
            if self.hi.abs() > f64::MAX * 0.5 && rhs.hi.abs() > 1.0 {
                return self.mul_pow2(0.5) / rhs.mul_pow2(0.5);
            }
            return Self::from_f64(q1);
        }
        let q2 = rem.hi / rhs.hi;
        if !q2.is_finite() {
            return Self::from_f64(q1);
        }
        let res = two_sum(q1, q2);
        if res.is_finite() {
            res
        } else {
            Self::from_f64(q1)
        }
    }
}

impl DivAssign for DoubleDouble {
    #[inline]
    fn div_assign(&mut self, rhs: Self) {
        *self = *self / rhs;
    }
}

#[cfg(test)]
mod tests {
    use core::cmp::Ordering;

    use hegel::{TestCase, generators as gs};

    use super::{DoubleDouble, fast_two_sum, two_prod, two_sum};

    /// Exact dyadic rational `(-1)^neg * limbs * 2^exp` (little-endian base-`2^32` magnitude)
    /// used as an independent, rounding-free oracle for IEEE-754 `f64` and `DoubleDouble` bounds.
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Dyadic {
        neg: bool,
        limbs: Vec<u32>,
        exp: i32,
    }

    impl Dyadic {
        fn zero() -> Self {
            Self {
                neg: false,
                limbs: Vec::new(),
                exp: 0,
            }
        }

        fn from_u64(v: u64) -> Self {
            if v == 0 {
                return Self::zero();
            }
            let lo = v as u32;
            let hi = (v >> 32) as u32;
            let limbs = if hi == 0 { vec![lo] } else { vec![lo, hi] };
            Self {
                neg: false,
                limbs,
                exp: 0,
            }
            .normalize()
        }

        /// Bit-exact conversion of any finite IEEE-754 `f64` (normal, subnormal, or zero).
        fn from_f64(x: f64) -> Self {
            debug_assert!(x.is_finite());
            let bits = x.to_bits();
            let neg = (bits >> 63) != 0;
            let raw_exp = ((bits >> 52) & 0x7ff) as i32;
            let frac = bits & ((1_u64 << 52) - 1);
            if raw_exp == 0 && frac == 0 {
                return Self::zero();
            }
            let (mant, exp) = if raw_exp == 0 {
                (frac, -1074)
            } else {
                ((1_u64 << 52) | frac, raw_exp - 1075)
            };
            let lo = mant as u32;
            let hi = (mant >> 32) as u32;
            let limbs = if hi == 0 { vec![lo] } else { vec![lo, hi] };
            Self { neg, limbs, exp }.normalize()
        }

        fn from_dd(x: DoubleDouble) -> Self {
            Self::from_f64(x.hi).add(&Self::from_f64(x.lo))
        }

        fn is_zero(&self) -> bool {
            self.limbs.is_empty()
        }

        fn normalize(mut self) -> Self {
            while self.limbs.last() == Some(&0) {
                self.limbs.pop();
            }
            if self.limbs.is_empty() {
                self.neg = false;
                self.exp = 0;
                return self;
            }
            // Strip trailing zero words and trailing zero bits into `exp` so representation is unique.
            let zero_words = self.limbs.iter().take_while(|&&w| w == 0).count();
            if zero_words > 0 {
                self.limbs.drain(..zero_words);
                self.exp += (zero_words as i32) * 32;
            }
            let tz = self.limbs.first().copied().unwrap_or(0).trailing_zeros();
            if tz > 0 {
                let mut carry = 0_u32;
                for w in self.limbs.iter_mut().rev() {
                    let next_carry = *w << (32 - tz);
                    *w = (*w >> tz) | carry;
                    carry = next_carry;
                }
                while self.limbs.last() == Some(&0) {
                    self.limbs.pop();
                }
                self.exp += tz as i32;
            }
            self
        }

        fn neg(&self) -> Self {
            if self.is_zero() {
                Self::zero()
            } else {
                Self {
                    neg: !self.neg,
                    limbs: self.limbs.clone(),
                    exp: self.exp,
                }
            }
        }

        fn abs(&self) -> Self {
            Self {
                neg: false,
                limbs: self.limbs.clone(),
                exp: self.exp,
            }
        }

        fn mul_pow2(&self, k: i32) -> Self {
            if self.is_zero() {
                Self::zero()
            } else {
                Self {
                    neg: self.neg,
                    limbs: self.limbs.clone(),
                    exp: self.exp + k,
                }
            }
        }

        fn shl_limbs(limbs: &[u32], bits: usize) -> Vec<u32> {
            let word_shift = bits / 32;
            let bit_shift = (bits % 32) as u32;
            let mut out = vec![0_u32; word_shift + limbs.len() + usize::from(bit_shift > 0)];
            if bit_shift == 0 {
                if let Some(dst) = out.get_mut(word_shift..word_shift + limbs.len()) {
                    dst.copy_from_slice(limbs);
                }
            } else {
                let mut carry = 0_u32;
                for (i, &w) in limbs.iter().enumerate() {
                    if let Some(slot) = out.get_mut(word_shift + i) {
                        *slot = (w << bit_shift) | carry;
                    }
                    carry = w >> (32 - bit_shift);
                }
                if let Some(slot) = out.get_mut(word_shift + limbs.len()) {
                    *slot = carry;
                }
            }
            while out.last() == Some(&0) {
                out.pop();
            }
            out
        }

        fn cmp_mag(a: &[u32], b: &[u32]) -> Ordering {
            a.len().cmp(&b.len()).then_with(|| {
                for (&x, &y) in a.iter().rev().zip(b.iter().rev()) {
                    match x.cmp(&y) {
                        Ordering::Equal => {}
                        ord => return ord,
                    }
                }
                Ordering::Equal
            })
        }

        fn add_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
            let n = a.len().max(b.len());
            let mut out = Vec::with_capacity(n + 1);
            let mut carry = 0_u64;
            for i in 0..n {
                let av = u64::from(a.get(i).copied().unwrap_or(0));
                let bv = u64::from(b.get(i).copied().unwrap_or(0));
                let s = av + bv + carry;
                out.push(s as u32);
                carry = s >> 32;
            }
            if carry != 0 {
                out.push(carry as u32);
            }
            out
        }

        /// Computes `a - b` assuming `a >= b`.
        fn sub_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
            let mut out = Vec::with_capacity(a.len());
            let mut borrow = 0_i64;
            for (i, &aw) in a.iter().enumerate() {
                let bw = i64::from(b.get(i).copied().unwrap_or(0));
                let diff = i64::from(aw) - bw - borrow;
                if diff < 0 {
                    out.push((diff + (1_i64 << 32)) as u32);
                    borrow = 1;
                } else {
                    out.push(diff as u32);
                    borrow = 0;
                }
            }
            while out.last() == Some(&0) {
                out.pop();
            }
            out
        }

        fn align(&self, other: &Self) -> (Vec<u32>, Vec<u32>, i32) {
            if self.exp >= other.exp {
                (
                    Self::shl_limbs(&self.limbs, (self.exp - other.exp) as usize),
                    other.limbs.clone(),
                    other.exp,
                )
            } else {
                (
                    self.limbs.clone(),
                    Self::shl_limbs(&other.limbs, (other.exp - self.exp) as usize),
                    self.exp,
                )
            }
        }

        fn add(&self, other: &Self) -> Self {
            if self.is_zero() {
                return other.clone();
            }
            if other.is_zero() {
                return self.clone();
            }
            let (a, b, exp) = self.align(other);
            if self.neg == other.neg {
                Self {
                    neg: self.neg,
                    limbs: Self::add_mag(&a, &b),
                    exp,
                }
                .normalize()
            } else {
                match Self::cmp_mag(&a, &b) {
                    Ordering::Equal => Self::zero(),
                    Ordering::Greater => Self {
                        neg: self.neg,
                        limbs: Self::sub_mag(&a, &b),
                        exp,
                    }
                    .normalize(),
                    Ordering::Less => Self {
                        neg: other.neg,
                        limbs: Self::sub_mag(&b, &a),
                        exp,
                    }
                    .normalize(),
                }
            }
        }

        fn sub(&self, other: &Self) -> Self {
            self.add(&other.neg())
        }

        fn mul(&self, other: &Self) -> Self {
            if self.is_zero() || other.is_zero() {
                return Self::zero();
            }
            let mut out = vec![0_u32; self.limbs.len() + other.limbs.len()];
            for (i, &aw) in self.limbs.iter().enumerate() {
                let mut carry = 0_u64;
                for (j, &bw) in other.limbs.iter().enumerate() {
                    let cur = u64::from(out.get(i + j).copied().unwrap_or(0));
                    let prod = u64::from(aw) * u64::from(bw) + cur + carry;
                    if let Some(slot) = out.get_mut(i + j) {
                        *slot = prod as u32;
                    }
                    carry = prod >> 32;
                }
                if let Some(slot) = out.get_mut(i + other.limbs.len()) {
                    *slot = carry as u32;
                }
            }
            Self {
                neg: self.neg != other.neg,
                limbs: out,
                exp: self.exp + other.exp,
            }
            .normalize()
        }

        fn cmp_exact(&self, other: &Self) -> Ordering {
            match (self.is_zero(), other.is_zero()) {
                (true, true) => Ordering::Equal,
                (true, false) => {
                    if other.neg {
                        Ordering::Greater
                    } else {
                        Ordering::Less
                    }
                }
                (false, true) => {
                    if self.neg {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    }
                }
                (false, false) => match (self.neg, other.neg) {
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (neg, _) => {
                        let (a, b, _) = self.align(other);
                        let mag = Self::cmp_mag(&a, &b);
                        if neg { mag.reverse() } else { mag }
                    }
                },
            }
        }
    }

    /// Checks `|err| <= max_u2 * 2^-106 * scale` in exact dyadic rational arithmetic (`u = 2^-53`).
    fn within_u2(err: &Dyadic, scale: &Dyadic, max_u2: u64) -> bool {
        let lhs = err.abs().mul_pow2(106);
        let rhs = scale.abs().mul(&Dyadic::from_u64(max_u2));
        lhs.cmp_exact(&rhs) != Ordering::Greater
    }

    #[allow(clippy::float_cmp)]
    fn is_canonical(x: DoubleDouble) -> bool {
        !x.is_finite() || (x.hi + x.lo) == x.hi
    }

    /// Draws a finite normal `f64` with uniform mantissa bits and exponent in `[min_exp, max_exp]`.
    fn draw_f64_exp(tc: &TestCase, min_exp: i32, max_exp: i32) -> f64 {
        let sign = u64::from(tc.draw(gs::booleans())) << 63;
        let exp = tc.draw(gs::integers::<i32>().min_value(min_exp).max_value(max_exp));
        let mant = tc.draw(
            gs::integers::<u64>()
                .min_value(0)
                .max_value((1_u64 << 52) - 1),
        );
        f64::from_bits(sign | (((exp + 1023) as u64) << 52) | mant)
    }

    /// Draws a full-precision canonical `DoubleDouble` exercising all 106 significand bits
    /// (both `hi` and a non-overlapping `lo` spanning up to `±0.5 * ulp(hi)`).
    fn draw_dd(tc: &TestCase, min_exp: i32, max_exp: i32) -> DoubleDouble {
        let hi = draw_f64_exp(tc, min_exp, max_exp);
        let hi_exp = (((hi.to_bits() >> 52) & 0x7ff) as i32) - 1023;
        // Draw `lo` in the 53 bits immediately below `hi` (`2^(hi_exp - 105) .. 0.5 * ulp(hi)`).
        let lo = if tc.draw(gs::integers::<u8>().min_value(0).max_value(4)) == 0 {
            0.0
        } else {
            draw_f64_exp(tc, (hi_exp - 105).max(-1022), hi_exp - 54)
        };
        two_sum(hi, lo)
    }

    /// Exact-oracle property test verifying every `DoubleDouble` kernel against its published
    /// IEEE-754 / Joldeș–Muller–Popescu (2017) / Karp–Markstein (1997) `u² = 2^-106` error bound
    /// using rounding-free dyadic rational arithmetic.
    #[hegel::test]
    fn double_double_arithmetic_satisfies_exact_error_bounds(tc: TestCase) {
        // Draw operands across a wide exponent span (`2^-300 .. 2^300`) while keeping relative
        // exponent spread bounded so exact dyadic alignment stays compact and fast, and
        // explicitly mix near-cancellation pairs (`y ≈ -x`).
        let base_exp = tc.draw(gs::integers::<i32>().min_value(-300).max_value(300));
        let delta_exp = tc.draw(gs::integers::<i32>().min_value(-60).max_value(60));
        let a_f = draw_f64_exp(&tc, base_exp, base_exp);
        let b_f = draw_f64_exp(&tc, base_exp + delta_exp, base_exp + delta_exp);

        // 1. Error-free transformations (`fast_two_sum`, `two_sum`, `two_prod`) must be bit-exact.
        let (big_f, small_f) = if a_f.abs() >= b_f.abs() {
            (a_f, b_f)
        } else {
            (b_f, a_f)
        };
        let fts = fast_two_sum(big_f, small_f);
        assert!(is_canonical(fts));
        assert_eq!(
            Dyadic::from_dd(fts),
            Dyadic::from_f64(big_f).add(&Dyadic::from_f64(small_f)),
            "fast_two_sum not exact for ({big_f:e}, {small_f:e})"
        );

        let ts = two_sum(a_f, b_f);
        assert!(is_canonical(ts));
        assert_eq!(
            Dyadic::from_dd(ts),
            Dyadic::from_f64(a_f).add(&Dyadic::from_f64(b_f)),
            "two_sum not exact for ({a_f:e}, {b_f:e})"
        );

        let tp = two_prod(a_f, b_f);
        assert!(is_canonical(tp));
        assert_eq!(
            Dyadic::from_dd(tp),
            Dyadic::from_f64(a_f).mul(&Dyadic::from_f64(b_f)),
            "two_prod not exact for ({a_f:e}, {b_f:e})"
        );

        // Full 106-bit operands `x, y`, including forced high-cancellation (`y = -x + tiny`).
        let x = draw_dd(&tc, base_exp, base_exp);
        let y = if tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) == 0 {
            tc.event("dd/cancellation_pair");
            let perturb = draw_dd(&tc, base_exp - 80, base_exp - 1);
            -x + perturb
        } else {
            draw_dd(&tc, base_exp + delta_exp, base_exp + delta_exp)
        };
        assert!(is_canonical(x) && is_canonical(y));
        let ex = Dyadic::from_dd(x);
        let ey = Dyadic::from_dd(y);

        // 2. Ordering & equality must agree identically with exact dyadic comparison.
        assert_eq!(x.partial_cmp(&y), Some(ex.cmp_exact(&ey)));
        assert_eq!(x == y, ex.cmp_exact(&ey) == Ordering::Equal);

        // 3. `Add` / `Sub` (JMP17 Alg. 6): exact error <= 3 u² * (|x| + |y|) and <= 3 u² * |x + y|
        //    when same sign.
        let sum = x + y;
        assert!(is_canonical(sum));
        assert_eq!(sum, y + x);
        assert_eq!(x - x, DoubleDouble::ZERO);
        let exact_sum = ex.add(&ey);
        let sum_scale = ex.abs().add(&ey.abs());
        assert!(
            within_u2(&Dyadic::from_dd(sum).sub(&exact_sum), &sum_scale, 3),
            "add exceeded JMP17 3 u² bound for x={x:?}, y={y:?}"
        );
        let diff = x - y;
        assert!(is_canonical(diff));
        let exact_diff = ex.sub(&ey);
        assert!(
            within_u2(&Dyadic::from_dd(diff).sub(&exact_diff), &sum_scale, 3),
            "sub exceeded JMP17 3 u² bound for x={x:?}, y={y:?}"
        );

        // 4. `Mul` (JMP17 Alg. 12): relative error <= 4 u² (and `mul_f64` Alg. 9 <= 2 u²).
        let prod = x * y;
        assert!(is_canonical(prod));
        let exact_prod = ex.mul(&ey);
        assert!(
            within_u2(&Dyadic::from_dd(prod).sub(&exact_prod), &exact_prod, 4),
            "mul exceeded JMP17 Alg. 12 4 u² bound for x={x:?}, y={y:?}"
        );
        let prod_f = x.mul_f64(b_f);
        assert!(is_canonical(prod_f));
        let exact_prod_f = ex.mul(&Dyadic::from_f64(b_f));
        assert!(
            within_u2(
                &Dyadic::from_dd(prod_f).sub(&exact_prod_f),
                &exact_prod_f,
                2
            ),
            "mul_f64 exceeded JMP17 Alg. 9 2 u² bound"
        );

        // 5. `Div` (JMP17 Alg. 17): `|q * y - x| <= 10 u² * |x|` (proved `<= 9.8 u²`).
        if !ey.is_zero() {
            let q = x / y;
            assert!(is_canonical(q));
            let residual = Dyadic::from_dd(q).mul(&ey).sub(&ex);
            assert!(
                within_u2(&residual, &ex, 10),
                "div exceeded JMP17 Alg. 17 10 u² bound for x={x:?}, y={y:?}"
            );
        }

        // 6. `sqrt` (1-step Newton): `|s - √|x|| / √|x| <= 3.33 u²`, checked exactly via
        //    `|s² - |x|| <= 7 u² * |x|` (`2 * 3.33 = 6.66 < 7`).
        let ax = x.abs();
        let s = ax.sqrt();
        assert!(is_canonical(s));
        let s_exact = Dyadic::from_dd(s);
        let sqrt_res = s_exact.mul(&s_exact).sub(&ex.abs());
        assert!(
            within_u2(&sqrt_res, &ex.abs(), 7),
            "sqrt exceeded 7 u² (squared) bound for x={ax:?}"
        );

        // 7. `hypot`: exact bound from Alg. 17 (`9.8 u²`) + Alg. 12 (`4 u²`) + Alg. 6 (`3 u²`)
        //    + `sqrt` (`3.33 u²`) yields `|h² - (x² + y²)| <= 30 u² * (x² + y²)`.
        let h = x.hypot(y);
        assert!(is_canonical(h));
        let h_exact = Dyadic::from_dd(h);
        let exact_sq_sum = ex.mul(&ex).add(&ey.mul(&ey));
        let hypot_res = h_exact.mul(&h_exact).sub(&exact_sq_sum);
        assert!(
            within_u2(&hypot_res, &exact_sq_sum, 30),
            "hypot exceeded 30 u² (squared) bound for x={x:?}, y={y:?}"
        );

        // 8. `midpoint`, `lerp`, and `powi` exact dyadic checks.
        let mid = x.midpoint(y);
        assert!(is_canonical(mid));
        let exact_mid = exact_sum.mul_pow2(-1);
        assert!(
            within_u2(
                &Dyadic::from_dd(mid).sub(&exact_mid),
                &sum_scale.mul_pow2(-1),
                3
            ),
            "midpoint exceeded 3 u² bound for x={x:?}, y={y:?}"
        );
        assert_eq!(x.lerp(y, DoubleDouble::ZERO), x);
        assert_eq!(x.lerp(y, DoubleDouble::ONE), y);
        let t_unit = draw_dd(&tc, -20, -1).abs();
        let lerped = x.lerp(y, t_unit);
        assert!(is_canonical(lerped));
        let et = Dyadic::from_dd(t_unit);
        let one = Dyadic::from_u64(1);
        let exact_lerp = one.sub(&et).mul(&ex).add(&et.mul(&ey));
        // `(1 - t)` (3 u²), two muls (4 u² each), one add (3 u²) -> `<= 14 u² * (|x| + |y|)`.
        assert!(
            within_u2(&Dyadic::from_dd(lerped).sub(&exact_lerp), &sum_scale, 14),
            "lerp exceeded 14 u² bound for x={x:?}, y={y:?}, t={t_unit:?}"
        );
        let x_cubed = x.powi(3);
        assert!(is_canonical(x_cubed));
        let ex3 = ex.mul(&ex).mul(&ex);
        // Two Alg. 12 multiplies (`x * x` then `* x`) -> relative error `<= 9 u²`.
        assert!(
            within_u2(&Dyadic::from_dd(x_cubed).sub(&ex3), &ex3, 9),
            "powi(3) exceeded 9 u² bound for x={x:?}"
        );

        // 9. `unit_sin_cos`: exact unit norm `|sin² + cos² - 1| <= 50 u²` (from `hypot` + `div`).
        let ang = draw_f64_exp(&tc, -20, 20);
        let (sn, cs) = DoubleDouble::unit_sin_cos(ang);
        assert!(is_canonical(sn) && is_canonical(cs));
        let sn_ex = Dyadic::from_dd(sn);
        let cs_ex = Dyadic::from_dd(cs);
        let norm_err = sn_ex.mul(&sn_ex).add(&cs_ex.mul(&cs_ex)).sub(&one);
        assert!(
            within_u2(&norm_err, &one, 50),
            "unit_sin_cos norm residual exceeded 50 u² for ang={ang:e}"
        );
    }

    /// Deterministic IEEE-754 boundary and extreme-exponent contracts (`f64::MAX`, subnormals,
    /// `±∞`, `NaN`, `0^0`, and `two_prod` exactness inside the `[2^-1022, 2^-969]` band where
    /// Dekker–Veltkamp splitting underflows).
    #[test]
    fn double_double_ieee_and_extreme_contracts() {
        // Exact FMA `two_prod` in the Dekker-underflow band `[2^-1022, 2^-969]` and on subnormals
        // whose product stays above underflow (`a ≈ 2^-1000`, `b ≈ 2^500`, `a * b ≈ 2^-500`).
        let a_near_sub = f64::from_bits(((1023 - 1000) << 52) | 0x000a_bcde_f012_3456);
        let b_normal = f64::from_bits(((1023 + 500) << 52) | 0x0005_4321_fedc_ba98);
        let tp = two_prod(a_near_sub, b_normal);
        assert!(is_canonical(tp));
        assert_eq!(
            Dyadic::from_dd(tp),
            Dyadic::from_f64(a_near_sub).mul(&Dyadic::from_f64(b_normal)),
            "FMA two_prod must be exact inside [2^-1022, 2^-969]"
        );

        // True IEEE subnormal factor (`2^-1040 * (1 + 2^-15)`) times normal `2^600`
        let true_sub = f64::from_bits((1_u64 << 34) | (1_u64 << 19) | 7);
        assert!(true_sub.is_subnormal());
        let b_lift = f64::from_bits(((1023 + 600) << 52) | 0x000d_eadb_eef0_0123);
        let tp_sub = two_prod(true_sub, b_lift);
        assert!(is_canonical(tp_sub));
        assert_eq!(
            Dyadic::from_dd(tp_sub),
            Dyadic::from_f64(true_sub).mul(&Dyadic::from_f64(b_lift)),
            "FMA two_prod must be exact for subnormal inputs"
        );

        // `sqrt` near `f64::MAX` (scaled by 0.25 / 2.0) and on subnormal `2^-1050`: check value!
        let max_dd = DoubleDouble::from_f64(f64::MAX);
        let s_max = max_dd.sqrt();
        assert!(is_canonical(s_max) && s_max.is_finite());
        let s_max_ex = Dyadic::from_dd(s_max);
        let max_ex = Dyadic::from_f64(f64::MAX);
        assert!(within_u2(&s_max_ex.mul(&s_max_ex).sub(&max_ex), &max_ex, 7));

        // Overflow-safe `midpoint` near `f64::MAX`
        let max_mid = max_dd.midpoint(max_dd);
        assert_eq!(max_mid, max_dd);

        let sub_pos = DoubleDouble::from_f64(f64::from_bits(1_u64 << 24)); // 2^-1050 (subnormal)
        assert!(sub_pos.to_f64().is_subnormal());
        let s_sub = sub_pos.sqrt();
        assert_eq!(s_sub, DoubleDouble::from_f64(2.0_f64.powi(-525)));

        // Overflow-safe `hypot` at `2^900` and underflow-safe `hypot` at `2^-900`: check value!
        for exp in [900_i32, -900_i32] {
            let x = DoubleDouble::from_f64(3.0 * 2.0_f64.powi(exp));
            let y = DoubleDouble::from_f64(4.0 * 2.0_f64.powi(exp));
            let h = x.hypot(y);
            assert!(is_canonical(h) && h.is_finite());
            let exact = Dyadic::from_f64(5.0 * 2.0_f64.powi(exp));
            assert!(within_u2(&Dyadic::from_dd(h).sub(&exact), &exact, 14));
        }

        // `Div` near `f64::MAX` with non-zero low word on denominator (`rhs * q1` overflow guard)
        let denom = DoubleDouble::ONE + DoubleDouble::from_f64(2.0_f64.powi(-54));
        let q_max = max_dd / denom;
        assert!(is_canonical(q_max) && q_max.is_finite());
        let div_res = Dyadic::from_dd(q_max)
            .mul(&Dyadic::from_dd(denom))
            .sub(&max_ex);
        assert!(within_u2(&div_res, &max_ex, 10));

        // IEEE-clean ordering, overflow to `±∞`, `NaN`, and `0^0 == 1`
        let pos_inf = DoubleDouble::from_f64(f64::INFINITY);
        let neg_inf = DoubleDouble::from_f64(f64::NEG_INFINITY);
        let nan = DoubleDouble::from_f64(f64::NAN);
        assert!(neg_inf < DoubleDouble::ZERO && DoubleDouble::ZERO < pos_inf && neg_inf < pos_inf);
        assert_ne!(pos_inf, neg_inf);
        assert_eq!(pos_inf, pos_inf);
        assert_eq!(neg_inf, neg_inf);
        assert!(nan != nan && nan.partial_cmp(&DoubleDouble::ZERO).is_none());
        assert_eq!(max_dd + max_dd, pos_inf);
        assert_eq!((-max_dd) - max_dd, neg_inf);
        assert_eq!(pos_inf.sqrt(), pos_inf);
        assert!((-DoubleDouble::ONE).sqrt().to_f64().is_nan());
        assert_eq!(DoubleDouble::ZERO.powi(0), DoubleDouble::ONE);
        assert_eq!(
            DoubleDouble::from_f64(2.0).powi(-3),
            DoubleDouble::from_f64(0.125)
        );
        // Huge angle uses Payne–Hanek `f64::sin_cos` + DD unit normalization
        let (sn_big, cs_big) = DoubleDouble::unit_sin_cos(1e20);
        let one = Dyadic::from_u64(1);
        let norm_err = Dyadic::from_dd(sn_big)
            .mul(&Dyadic::from_dd(sn_big))
            .add(&Dyadic::from_dd(cs_big).mul(&Dyadic::from_dd(cs_big)))
            .sub(&one);
        assert!(within_u2(&norm_err, &one, 50));
    }
}
