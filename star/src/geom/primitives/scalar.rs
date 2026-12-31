//! Internal floating-point scalar abstraction ([`Scalar`]) and generic 2D vector ([`Vec2`])
//! allowing polynomial root solvers, Bernstein arithmetic, and power-basis curve routines to
//! share one implementation across `f64` and ~106-bit [`DoubleDouble`].

use core::{
    cmp::Ordering,
    fmt::Debug,
    ops::{Add, Div, Mul, Neg, Sub},
};

use super::{DoubleDouble, Point, Vector, diff_of_products, lerp_f64, sum_of_products};
use crate::geom::{EPS_POW_2_3, EPS_POW_3_4, SQRT_EPSILON};

/// Relative leading-coefficient threshold below which a normalized `O(1)` `f64` polynomial
/// drops degree (`18·ε`, covering `f64` distance-extrema `q4` and cubic power-basis roundoff).
const DEGENERATE_COEFF_TOL: f64 = 18.0 * f64::EPSILON;

/// Internal floating-point scalar trait implemented for [`f64`] and [`DoubleDouble`].
pub(in crate::geom) trait Scalar:
    Copy
    + Debug
    + Default
    + PartialOrd
    + Add<Output = Self>
    + Sub<Output = Self>
    + Mul<Output = Self>
    + Div<Output = Self>
    + Neg<Output = Self>
{
    const ZERO: Self;
    const ONE: Self;
    const TWO: Self;
    const INFINITY: Self;
    const NAN: Self;
    /// Machine epsilon (`2^-52` for `f64`, `2^-104` for `DoubleDouble`).
    const EPSILON: Self;
    const MANTISSA_BITS: u32;
    /// Leading-coefficient degree-drop threshold for normalized `O(1)` polynomials.
    const DEGENERATE_COEFF_TOL: Self;
    /// Residual floor for accepting tangential (zero-derivative) or boundary roots.
    const NORMALIZED_ZERO_TOL: Self;
    /// Worst-case degree-9 de Casteljau evaluation roundoff on normalized `[-1, 1]` coefficients.
    const BERNSTEIN_EVAL_TOL: Self;
    /// Relative deduplication distance between distinct roots.
    const ROOT_DEDUP_TOL: Self;
    /// Bracket convergence tolerance for `solve_bracket`.
    const BRACKET_REL_TOL: Self;
    /// Double-root parameter resolution scale (`ε^(1/2)`).
    const UNIT_DEDUP_TOL: Self;
    /// Tight tolerance for boundary clamping and quadratic discriminant roundoff (`ε^(3/4)`).
    const TIGHT_TOL: Self;

    fn from_f64(x: f64) -> Self;
    fn to_f64(self) -> f64;
    fn abs(self) -> Self;
    fn sqrt(self) -> Self;
    fn hypot(self, other: Self) -> Self;
    fn is_finite(self) -> bool;
    fn min(self, other: Self) -> Self;
    fn max(self, other: Self) -> Self;
    fn clamp_unit(self) -> Self;
    fn copysign(self, sign: Self) -> Self;
    fn midpoint(self, other: Self) -> Self;
    fn lerp(self, other: Self, t: Self) -> Self;
    fn lerp_with_complement(self, other: Self, t: Self, one_minus_t: Self) -> Self;
    fn mul_pow2(self, scale: f64) -> Self;
    fn mul_f64(self, rhs: f64) -> Self;
    fn div_small_u32(self, n: u32) -> Self;
    fn mul_add(self, a: Self, b: Self) -> Self;
    fn sum_of_products(a: Self, b: Self, c: Self, d: Self) -> Self;
    fn diff_of_products(a: Self, b: Self, c: Self, d: Self) -> Self;
    fn total_cmp(&self, other: &Self) -> Ordering;
    /// Exact unbiased IEEE-754 binary exponent of a strictly positive finite scalar
    /// (normal or subnormal) such that `self.abs().scale_pow2(-self.pow2_exp()) ∈ [1, 2)`.
    fn pow2_exp(self) -> i32;
    /// Multiplies `self` by `2^exp` via bit-exact IEEE-754 exponent shifts (0 ULP rounding
    /// whenever the result remains in normal range).
    fn scale_pow2(self, exp: i32) -> Self;
}

impl Scalar for f64 {
    const ZERO: Self = 0.0;
    const ONE: Self = 1.0;
    const TWO: Self = 2.0;
    const INFINITY: Self = Self::INFINITY;
    const NAN: Self = Self::NAN;
    const EPSILON: Self = Self::EPSILON;
    const MANTISSA_BITS: u32 = Self::MANTISSA_DIGITS;
    const DEGENERATE_COEFF_TOL: Self = DEGENERATE_COEFF_TOL;
    const NORMALIZED_ZERO_TOL: Self = EPS_POW_2_3;
    const BERNSTEIN_EVAL_TOL: Self = 14.0 * Self::EPSILON;
    const ROOT_DEDUP_TOL: Self = EPS_POW_2_3;
    const BRACKET_REL_TOL: Self = 4.0 * Self::EPSILON;
    const UNIT_DEDUP_TOL: Self = SQRT_EPSILON;
    const TIGHT_TOL: Self = EPS_POW_3_4;

    #[inline]
    fn from_f64(x: f64) -> Self {
        x
    }
    #[inline]
    fn to_f64(self) -> f64 {
        self
    }
    #[inline]
    fn abs(self) -> Self {
        Self::abs(self)
    }
    #[inline]
    fn sqrt(self) -> Self {
        Self::sqrt(self)
    }
    #[inline]
    fn hypot(self, other: Self) -> Self {
        Self::hypot(self, other)
    }
    #[inline]
    fn is_finite(self) -> bool {
        Self::is_finite(self)
    }
    #[inline]
    fn min(self, other: Self) -> Self {
        Self::min(self, other)
    }
    #[inline]
    fn max(self, other: Self) -> Self {
        Self::max(self, other)
    }
    #[inline]
    fn clamp_unit(self) -> Self {
        Self::clamp(self, 0.0, 1.0)
    }
    #[inline]
    fn copysign(self, sign: Self) -> Self {
        Self::copysign(self, sign)
    }
    #[inline]
    fn midpoint(self, other: Self) -> Self {
        Self::midpoint(self, other)
    }
    #[inline]
    fn lerp(self, other: Self, t: Self) -> Self {
        lerp_f64(self, other, t)
    }
    #[inline]
    fn lerp_with_complement(self, other: Self, t: Self, _one_minus_t: Self) -> Self {
        lerp_f64(self, other, t)
    }
    #[inline]
    fn mul_pow2(self, scale: f64) -> Self {
        self * scale
    }
    #[inline]
    fn mul_f64(self, rhs: f64) -> Self {
        self * rhs
    }
    #[inline]
    fn div_small_u32(self, n: u32) -> Self {
        self / Self::from(n)
    }
    #[inline]
    fn mul_add(self, a: Self, b: Self) -> Self {
        Self::mul_add(self, a, b)
    }
    #[inline]
    fn sum_of_products(a: Self, b: Self, c: Self, d: Self) -> Self {
        sum_of_products(a, b, c, d)
    }
    #[inline]
    fn diff_of_products(a: Self, b: Self, c: Self, d: Self) -> Self {
        diff_of_products(a, b, c, d)
    }
    #[inline]
    fn total_cmp(&self, other: &Self) -> Ordering {
        Self::total_cmp(self, other)
    }
    #[inline]
    fn pow2_exp(self) -> i32 {
        const SUBNORMAL_SCALE: f64 = f64::from_bits((1023 + 54) << 52); // 2^54
        let v = self.abs();
        let (norm, bias) = if v < Self::MIN_POSITIVE {
            (v * SUBNORMAL_SCALE, 1023 + 54)
        } else {
            (v, 1023)
        };
        (((norm.to_bits() >> 52) & 0x7ff) as i32) - bias
    }
    #[inline]
    fn scale_pow2(mut self, mut exp: i32) -> Self {
        if self == 0.0 || !self.is_finite() || exp == 0 {
            return self;
        }
        let pow2 = |e: i32| Self::from_bits(u64::from((e + 1023).cast_unsigned()) << 52);
        while exp > 1022 {
            self *= pow2(1022);
            exp -= 1022;
            if !self.is_finite() {
                return self;
            }
        }
        while exp < -1022 {
            self *= pow2(-1022);
            exp += 1022;
            if self == 0.0 {
                return self;
            }
        }
        self * pow2(exp)
    }
}

impl Scalar for DoubleDouble {
    const ZERO: Self = Self::ZERO;
    const ONE: Self = Self::ONE;
    const TWO: Self = Self::TWO;
    const INFINITY: Self = Self::from_f64(f64::INFINITY);
    const NAN: Self = Self::from_f64(f64::NAN);
    const EPSILON: Self = Self::EPSILON;
    const MANTISSA_BITS: u32 = 106;
    /// Leading-coefficient drop threshold for ~106-bit normalized polynomials (`256·ε_dd ≈ 1.26e-29`).
    const DEGENERATE_COEFF_TOL: Self = Self::EPSILON.mul_pow2(256.0);
    /// Residual floor for accepting tangential (non-sign-changing extremum) roots on polynomials
    /// built from `f64`-quantized curve inputs (`ε_64^(3/4) ≈ 1.82e-12`).
    const NORMALIZED_ZERO_TOL: Self = Self::from_f64(EPS_POW_3_4);
    /// Worst-case degree-9 de Casteljau evaluation roundoff in `DoubleDouble` (`64·ε_dd ≈ 3.16e-30`).
    const BERNSTEIN_EVAL_TOL: Self = Self::EPSILON.mul_pow2(64.0);
    /// Relative root deduplication tolerance (`2^-69 ≈ 1.69e-21`).
    const ROOT_DEDUP_TOL: Self = Self::from_f64(f64::from_bits((1023 - 69) << 52));
    /// Bracket convergence tolerance (`4·ε_dd = 2^-102 ≈ 1.97e-31`, mirroring `f64::BRACKET_REL_TOL`).
    const BRACKET_REL_TOL: Self = Self::EPSILON.mul_pow2(4.0);
    /// Double-root resolution scale in `DoubleDouble` (`ε_dd^(1/2) = 2^-52 = f64::EPSILON`).
    const UNIT_DEDUP_TOL: Self = Self::from_f64(f64::EPSILON);
    /// `ε_dd^(3/4) = 2^-78 ≈ 3.31e-24`.
    const TIGHT_TOL: Self = Self::from_f64(f64::from_bits((1023 - 78) << 52));

    #[inline]
    fn from_f64(x: f64) -> Self {
        Self::from_f64(x)
    }
    #[inline]
    fn to_f64(self) -> f64 {
        Self::to_f64(self)
    }
    #[inline]
    fn abs(self) -> Self {
        Self::abs(self)
    }
    #[inline]
    fn sqrt(self) -> Self {
        Self::sqrt(self)
    }
    #[inline]
    fn hypot(self, other: Self) -> Self {
        Self::hypot(self, other)
    }
    #[inline]
    fn is_finite(self) -> bool {
        Self::is_finite(self)
    }
    #[inline]
    fn min(self, other: Self) -> Self {
        Self::min(self, other)
    }
    #[inline]
    fn max(self, other: Self) -> Self {
        Self::max(self, other)
    }
    #[inline]
    fn clamp_unit(self) -> Self {
        Self::clamp(self, Self::ZERO, Self::ONE)
    }
    #[inline]
    fn copysign(self, sign: Self) -> Self {
        Self::copysign(self, sign)
    }
    #[inline]
    fn midpoint(self, other: Self) -> Self {
        Self::midpoint(self, other)
    }
    #[inline]
    fn lerp(self, other: Self, t: Self) -> Self {
        Self::lerp(self, other, t)
    }
    #[inline]
    fn lerp_with_complement(self, other: Self, t: Self, one_minus_t: Self) -> Self {
        one_minus_t * self + t * other
    }
    #[inline]
    fn mul_pow2(self, scale: f64) -> Self {
        Self::mul_pow2(self, scale)
    }
    #[inline]
    fn mul_f64(self, rhs: f64) -> Self {
        Self::mul_f64(self, rhs)
    }
    #[inline]
    fn div_small_u32(self, n: u32) -> Self {
        Self::div_small_u32(self, n)
    }
    #[inline]
    fn mul_add(self, a: Self, b: Self) -> Self {
        self * a + b
    }
    #[inline]
    fn sum_of_products(a: Self, b: Self, c: Self, d: Self) -> Self {
        a * b + c * d
    }
    #[inline]
    fn diff_of_products(a: Self, b: Self, c: Self, d: Self) -> Self {
        a * b - c * d
    }
    #[inline]
    fn total_cmp(&self, other: &Self) -> Ordering {
        Self::total_cmp(self, other)
    }
    #[inline]
    fn pow2_exp(self) -> i32 {
        self.to_f64().pow2_exp()
    }
    #[inline]
    fn scale_pow2(mut self, mut exp: i32) -> Self {
        if self == Self::ZERO || !self.is_finite() || exp == 0 {
            return self;
        }
        let pow2 = |e: i32| f64::from_bits(u64::from((e + 1023).cast_unsigned()) << 52);
        while exp > 1022 {
            self = self.mul_pow2(pow2(1022));
            exp -= 1022;
            if !self.is_finite() {
                return self;
            }
        }
        while exp < -1022 {
            self = self.mul_pow2(pow2(-1022));
            exp += 1022;
            if self == Self::ZERO {
                return self;
            }
        }
        self.mul_pow2(pow2(exp))
    }
}

/// Internal generic 2D vector over any [`Scalar`] (`f64` or [`DoubleDouble`]).
#[must_use]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub(in crate::geom) struct Vec2<S> {
    pub x: S,
    pub y: S,
}

impl<S: Scalar> Vec2<S> {
    #[inline]
    pub const fn new(x: S, y: S) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn from_point(p: Point) -> Self {
        Self {
            x: S::from_f64(p.x),
            y: S::from_f64(p.y),
        }
    }

    #[inline]
    pub fn to_point(self) -> Point {
        Point::new(self.x.to_f64(), self.y.to_f64())
    }

    #[inline]
    pub fn to_vec(self) -> Vector {
        Vector::new(self.x.to_f64(), self.y.to_f64())
    }

    #[inline]
    pub fn dot(self, other: Self) -> S {
        S::sum_of_products(self.x, other.x, self.y, other.y)
    }

    #[inline]
    pub fn cross(self, other: Self) -> S {
        S::diff_of_products(self.x, other.y, self.y, other.x)
    }

    #[inline]
    pub fn square_length(self) -> S {
        self.dot(self)
    }

    #[inline]
    pub fn length(self) -> S {
        self.x.hypot(self.y)
    }

    #[inline]
    pub fn scale(self, s: S) -> Self {
        Self {
            x: self.x * s,
            y: self.y * s,
        }
    }

    #[inline]
    pub fn mul_pow2(self, scale: f64) -> Self {
        Self {
            x: self.x.mul_pow2(scale),
            y: self.y.mul_pow2(scale),
        }
    }

    #[inline]
    pub fn mul_f64(self, rhs: f64) -> Self {
        Self {
            x: self.x.mul_f64(rhs),
            y: self.y.mul_f64(rhs),
        }
    }

    #[inline]
    pub fn midpoint(self, other: Self) -> Self {
        Self {
            x: self.x.midpoint(other.x),
            y: self.y.midpoint(other.y),
        }
    }

    #[inline]
    pub fn lerp(self, other: Self, t: S) -> Self {
        Self {
            x: self.x.lerp(other.x, t),
            y: self.y.lerp(other.y, t),
        }
    }

    #[inline]
    pub fn lerp_with_complement(self, other: Self, t: S, one_minus_t: S) -> Self {
        Self {
            x: self.x.lerp_with_complement(other.x, t, one_minus_t),
            y: self.y.lerp_with_complement(other.y, t, one_minus_t),
        }
    }
}

impl Vec2<DoubleDouble> {
    /// Computes `x² + y² - 1` without cancellation near the unit circle.
    #[inline]
    pub fn unit_circle_residual(self) -> DoubleDouble {
        let ax = self.x.abs();
        let ay = self.y.abs();
        let (big, small) = if ax >= ay { (ax, ay) } else { (ay, ax) };
        big.add_f64(-1.0) * big.add_f64(1.0) + small * small
    }
}

impl<S: Scalar> Add for Vec2<S> {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self {
            x: self.x + rhs.x,
            y: self.y + rhs.y,
        }
    }
}

impl<S: Scalar> Sub for Vec2<S> {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self {
            x: self.x - rhs.x,
            y: self.y - rhs.y,
        }
    }
}
