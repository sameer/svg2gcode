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
    ops::{Add, Div, Mul, MulAssign, Neg, Sub},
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
    /// `π` to ~106 bits (`|π - (hi + lo)| ≈ 3e-33 < 0.1·ε_dd`).
    pub const PI: Self = Self {
        hi: core::f64::consts::PI,
        lo: 1.224_646_799_147_353_2e-16,
    };
    /// `2π` to ~106 bits.
    pub const TAU: Self = Self {
        hi: core::f64::consts::TAU,
        lo: 2.449_293_598_294_706_4e-16,
    };
    /// `π/2` to ~106 bits.
    pub const FRAC_PI_2: Self = Self {
        hi: core::f64::consts::FRAC_PI_2,
        lo: 6.123_233_995_736_766e-17,
    };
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

    /// Adds an `f64` scalar to `self` (Joldeș–Muller–Popescu 2017 Algorithm 4, `<= 2 u²`).
    #[inline]
    pub fn add_f64(self, rhs: f64) -> Self {
        let s_hi = self.hi + rhs;
        if !s_hi.is_finite() {
            return Self::from_f64(s_hi);
        }
        debug_assert!(self.lo.is_finite());
        let b_virt = s_hi - self.hi;
        let a_virt = s_hi - b_virt;
        let s_lo = (self.hi - a_virt) + (rhs - b_virt);
        let res = fast_two_sum(s_hi, s_lo + self.lo);
        if res.hi.is_finite() {
            res
        } else {
            Self::from_f64(res.hi)
        }
    }

    /// Multiplies `self` by an `f64` scalar (Joldeș–Muller–Popescu 2017 Algorithm 9, `<= 2 u²`).
    #[inline]
    pub fn mul_f64(self, rhs: f64) -> Self {
        let p_hi = self.hi * rhs;
        if !p_hi.is_finite() {
            return Self::from_f64(p_hi);
        }
        debug_assert!(self.lo.is_finite());
        let p_lo = self.hi.mul_add(rhs, -p_hi);
        let cl = self.lo.mul_add(rhs, p_lo);
        let res = fast_two_sum(p_hi, cl);
        if res.hi.is_finite() {
            res
        } else {
            Self::from_f64(res.hi)
        }
    }

    /// Unchecked JMP17 Algorithm 4 (`self + rhs`) for operands provably bounded far from overflow.
    #[inline]
    const fn add_f64_bounded(self, rhs: f64) -> Self {
        let s = two_sum(self.hi, rhs);
        let res = fast_two_sum(s.hi, s.lo + self.lo);
        debug_assert!(res.hi.is_finite() && res.lo.is_finite());
        res
    }

    /// Unchecked JMP17 Algorithm 12 (`self * rhs`) for operands provably bounded far from overflow.
    #[inline]
    fn mul_bounded(self, rhs: Self) -> Self {
        let p = two_prod(self.hi, rhs.hi);
        let tl0 = self.lo * rhs.lo;
        let tl1 = self.hi.mul_add(rhs.lo, tl0);
        let cl2 = self.lo.mul_add(rhs.hi, tl1);
        let res = fast_two_sum(p.hi, p.lo + cl2);
        debug_assert!(res.hi.is_finite() && res.lo.is_finite());
        res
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
            (-t).add_f64(1.0) * self + t * other
        }
    }

    /// Double-double square root via one Newton step (`<= 3.33 u²`, `u = 2^-53`),
    /// exact-scaled near `f64::MAX` (to prevent `x * x` overflow) and below `2^-968`
    /// (to prevent gradual underflow in `two_prod(x, x).lo`).
    #[inline]
    pub fn sqrt(self) -> Self {
        const QUARTER_MAX: f64 = f64::MAX * 0.25;
        const TINY_THRESHOLD: f64 = f64::from_bits((1023 - 968) << 52); // 2^-968
        const LIFT_SQRT: f64 = f64::from_bits((1023 + 128) << 52); // 2^128
        const UNLIFT_SQRT: f64 = f64::from_bits((1023 - 64) << 52); // 2^-64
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
        if self.hi < TINY_THRESHOLD {
            return self.mul_pow2(LIFT_SQRT).sqrt().mul_pow2(UNLIFT_SQRT);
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
        if small.hi == 0.0 {
            return big;
        }
        // Exact IEEE-754 power-of-two bounds where `big² + small²` cannot overflow `QUARTER_MAX`
        // (`2^1022`) or underflow `lo` below `TINY_THRESHOLD` (`2^-968`), avoiding a division.
        const SAFE_MIN: f64 = f64::from_bits((1023 - 480) << 52); // 2^-480
        const SAFE_MAX: f64 = f64::from_bits((1023 + 500) << 52); // 2^500
        if big.hi >= SAFE_MIN && big.hi <= SAFE_MAX {
            return (big * big + small * small).sqrt();
        }
        let r = small / big;
        big * (r * r).add_f64(1.0).sqrt()
    }

    /// Divides `self` by a small positive integer `n`, using exact power-of-two scaling or
    /// precomputed 108-bit reciprocals (`<= 5.25 u²`) for binomial denominators `C(d, k)` (`d <= 9`).
    #[inline]
    pub fn div_small_u32(self, n: u32) -> Self {
        let inv = match n {
            1 => return self,
            2 => return self.mul_pow2(0.5),
            4 => return self.mul_pow2(0.25),
            8 => return self.mul_pow2(0.125),
            3 => Self {
                hi: 0.333_333_333_333_333_3,
                lo: 1.850_371_707_708_594e-17,
            },
            5 => Self {
                hi: 0.2,
                lo: -1.110_223_024_625_156_6e-17,
            },
            6 => Self {
                hi: 0.166_666_666_666_666_66,
                lo: 9.251_858_538_542_97e-18,
            },
            7 => Self {
                hi: 0.142_857_142_857_142_85,
                lo: 7.930_164_461_608_26e-18,
            },
            9 => Self {
                hi: 0.111_111_111_111_111_1,
                lo: 6.167_905_692_361_980_4e-18,
            },
            10 => Self {
                hi: 0.1,
                lo: -5.551_115_123_125_783e-18,
            },
            15 => Self {
                hi: 0.066_666_666_666_666_67,
                lo: 9.251_858_538_542_971e-19,
            },
            20 => Self {
                hi: 0.05,
                lo: -2.775_557_561_562_891_5e-18,
            },
            21 => Self {
                hi: 0.047_619_047_619_047_616,
                lo: 2.643_388_153_869_42e-18,
            },
            28 => Self {
                hi: 0.035_714_285_714_285_71,
                lo: 1.982_541_115_402_065e-18,
            },
            35 => Self {
                hi: 0.028_571_428_571_428_57,
                lo: 8.921_435_019_309_293e-19,
            },
            36 => Self {
                hi: 0.027_777_777_777_777_776,
                lo: 1.541_976_423_090_495_1e-18,
            },
            56 => Self {
                hi: 0.017_857_142_857_142_856,
                lo: 9.912_705_577_010_326e-19,
            },
            70 => Self {
                hi: 0.014_285_714_285_714_285,
                lo: 4.460_717_509_654_646e-19,
            },
            84 => Self {
                hi: 0.011_904_761_904_761_904,
                lo: 6.608_470_384_673_55e-19,
            },
            126 => Self {
                hi: 0.007_936_507_936_507_936,
                lo: 4.405_646_923_115_7e-19,
            },
            _ => return self / Self::from_f64(f64::from(n)),
        };
        self * inv
    }

    /// Integer power via binary exponentiation (matching `f64::powi`, including `0^0 == 1`).
    #[cfg(test)]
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

    /// Exact 106-bit reciprocals `1 / ((2n)(2n + 1))` for `n = 1..=13` used in the Horner
    /// Taylor evaluation of `sin(r)` on `|r| <= π/4`.
    const SIN_TAYLOR_INV: [Self; 13] = [
        // 1 / (2 * 3) = 1 / 6
        Self {
            hi: 0.166_666_666_666_666_66,
            lo: 9.251_858_538_542_97e-18,
        },
        // 1 / (4 * 5) = 1 / 20
        Self {
            hi: 0.05,
            lo: -2.775_557_561_562_891_5e-18,
        },
        // 1 / (6 * 7) = 1 / 42
        Self {
            hi: 0.023_809_523_809_523_808,
            lo: 1.321_694_076_934_71e-18,
        },
        // 1 / (8 * 9) = 1 / 72
        Self {
            hi: 0.013_888_888_888_888_888,
            lo: 7.709_882_115_452_476e-19,
        },
        // 1 / (10 * 11) = 1 / 110
        Self {
            hi: 0.009_090_909_090_909_09,
            lo: 4.415_659_757_031_872e-19,
        },
        // 1 / (12 * 13) = 1 / 156
        Self {
            hi: 0.006_410_256_410_256_41,
            lo: 2.224_004_456_380_521_7e-19,
        },
        // 1 / (14 * 15) = 1 / 210
        Self {
            hi: 0.004_761_904_761_904_762,
            lo: -4.295_505_750_037_808e-19,
        },
        // 1 / (16 * 17) = 1 / 272
        Self {
            hi: 0.003_676_470_588_235_294,
            lo: 5.102_127_870_520_021e-20,
        },
        // 1 / (18 * 19) = 1 / 342
        Self {
            hi: 0.002_923_976_608_187_134_3,
            lo: 1.623_133_076_937_363_3e-19,
        },
        // 1 / (20 * 21) = 1 / 420
        Self {
            hi: 0.002_380_952_380_952_381,
            lo: -2.147_752_875_018_904e-19,
        },
        // 1 / (22 * 23) = 1 / 506
        Self {
            hi: 0.001_976_284_584_980_237,
            lo: 1.337_039_833_262_756_4e-19,
        },
        // 1 / (24 * 25) = 1 / 600
        Self {
            hi: 0.001_666_666_666_666_666_8,
            lo: -1.069_746_143_519_031_1e-19,
        },
        // 1 / (26 * 27) = 1 / 702
        Self {
            hi: 0.001_424_501_424_501_424_6,
            lo: -7.104_458_680_104_445e-20,
        },
    ];

    /// Returns `(sin, cos)` to ~106-bit precision for `|self| <= 1e6` via quadrant reduction by
    /// `π/2`, a 13-term Horner Taylor evaluation of `sin(r)` on `|r| <= π/4` (truncation error
    /// `<= (π/4)^29 / 29! ≈ 1e-34 << ε_dd`) using exact 106-bit reciprocals `1 / ((2n)(2n+1))`,
    /// and `cos(r) = sqrt(1 - sin²(r))` (well-conditioned since `cos(r) >= √2/2` on `|r| <= π/4`),
    /// falling back to Payne–Hanek `unit_sin_cos` for huge angles.
    #[inline]
    pub fn sin_cos(self) -> (Self, Self) {
        if !self.is_finite() {
            return (Self::from_f64(f64::NAN), Self::from_f64(f64::NAN));
        }
        if self.hi.abs() > 1e6 {
            return Self::unit_sin_cos(self.to_f64());
        }
        let k_f = (self.hi * core::f64::consts::FRAC_2_PI).round();
        let r = self - Self::FRAC_PI_2.mul_f64(k_f);
        // `|r| <= π/4 + ε`, so all Horner intermediates stay strictly within `[-2, 2]`.
        let neg_r2 = -r.mul_bounded(r);
        let mut sin_acc = Self::ONE;
        for &inv in Self::SIN_TAYLOR_INV.iter().rev() {
            sin_acc = sin_acc
                .mul_bounded(neg_r2)
                .mul_bounded(inv)
                .add_f64_bounded(1.0);
        }
        let s = r.mul_bounded(sin_acc);
        let c = (-s.mul_bounded(s)).add_f64_bounded(1.0).sqrt();
        // `|self.hi| <= 1e6` guarantees `|k_f| <= 636_620` is an exact integer well within `i64`.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "self.hi.abs() <= 1e6 bounds |k_f| <= 636_620 after round(), an exact i64 integer"
        )]
        let quadrant = (k_f as i64).rem_euclid(4);
        match quadrant {
            0 => (s, c),
            1 => (c, -s),
            2 => (-s, -c),
            _ => (-c, s),
        }
    }

    /// Computes the four-quadrant arctangent `atan2(self, x)` to ~106-bit precision via one
    /// exact Newton correction around `f64::atan2`.
    #[inline]
    pub fn atan2(self, x: Self) -> Self {
        let theta0 = self.to_f64().atan2(x.to_f64());
        if !theta0.is_finite() || (self == Self::ZERO && x == Self::ZERO) {
            return Self::from_f64(theta0);
        }
        let scale = self.abs().max(x.abs());
        if !scale.is_finite() || scale == Self::ZERO {
            return Self::from_f64(theta0);
        }
        // `(y·c₀ - x·s₀) / (x·c₀ + y·s₀)` is degree-0 homogeneous; skip the two rescaling
        // divisions whenever `scale` is well away from overflow/underflow (`[1e-100, 1e100]`).
        let (yn, xn) = if (1e-100..=1e100).contains(&scale.hi) {
            (self, x)
        } else {
            (self / scale, x / scale)
        };
        let t0 = Self::from_f64(theta0);
        let (s0, c0) = t0.sin_cos();
        // Exact angular residual: `tan(θ - θ₀) = (yn·c₀ - xn·s₀) / (xn·c₀ + yn·s₀)`.
        // Since `|θ - θ₀| <= ε`, `tan(δ) - δ = O(ε³) ≈ 1e-48 << ε_dd`.
        let denom = xn * c0 + yn * s0;
        if denom == Self::ZERO || !denom.is_finite() {
            return t0;
        }
        t0 + (yn * c0 - xn * s0) / denom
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

    /// Strict IEEE-754 lexicographic total order on `(hi, lo)` pairs via [`f64::total_cmp`].
    #[inline]
    pub(in crate::geom) fn total_cmp(&self, other: &Self) -> Ordering {
        self.hi
            .total_cmp(&other.hi)
            .then_with(|| self.lo.total_cmp(&other.lo))
    }
}

impl PartialEq for DoubleDouble {
    #[inline]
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
    #[expect(
        clippy::float_cmp,
        reason = "implements exact lexicographic PartialOrd on canonical (hi, lo) pairs"
    )]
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
        let s_hi = self.hi + rhs.hi;
        if !s_hi.is_finite() {
            return Self::from_f64(s_hi);
        }
        debug_assert!(self.lo.is_finite() && rhs.lo.is_finite());
        let b_virt = s_hi - self.hi;
        let a_virt = s_hi - b_virt;
        let s_lo = (self.hi - a_virt) + (rhs.hi - b_virt);
        let lo_sum = two_sum(self.lo, rhs.lo);
        let carry = s_lo + lo_sum.hi;
        let mid = fast_two_sum(s_hi, carry);
        if !mid.hi.is_finite() {
            return Self::from_f64(mid.hi);
        }
        let rem = lo_sum.lo + mid.lo;
        let res = fast_two_sum(mid.hi, rem);
        if res.hi.is_finite() {
            res
        } else {
            Self::from_f64(res.hi)
        }
    }
}

impl Sub for DoubleDouble {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        self + (-rhs)
    }
}

impl Mul for DoubleDouble {
    type Output = Self;
    /// Accurate double-double multiplication (Joldeș–Muller–Popescu 2017 Algorithm 12, `<= 4 u²`).
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        let p_hi = self.hi * rhs.hi;
        if !p_hi.is_finite() {
            return Self::from_f64(p_hi);
        }
        debug_assert!(self.lo.is_finite() && rhs.lo.is_finite());
        let p_lo = self.hi.mul_add(rhs.hi, -p_hi);
        let tl0 = self.lo * rhs.lo;
        let tl1 = self.hi.mul_add(rhs.lo, tl0);
        let cl2 = self.lo.mul_add(rhs.hi, tl1);
        let res = fast_two_sum(p_hi, p_lo + cl2);
        if res.hi.is_finite() {
            res
        } else {
            Self::from_f64(res.hi)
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
    /// with exact power-of-two scaling near `f64::MAX` (preventing `rhs.mul_f64(q1)` overflow)
    /// and below `2^-968` (preventing gradual underflow in `rhs.mul_f64(q1).lo`).
    #[inline]
    fn div(self, rhs: Self) -> Self {
        const HALF_MAX: f64 = f64::MAX * 0.5;
        const TINY_THRESHOLD: f64 = f64::from_bits((1023 - 968) << 52); // 2^-968
        const LIFT_MAX: f64 = f64::from_bits((1023 + 890) << 52); // 2^890
        const LIFT: f64 = f64::from_bits((1023 + 128) << 52); // 2^128
        if !self.is_finite() || !rhs.is_finite() {
            return Self::from_f64(self.hi / rhs.hi);
        }
        if self.hi.abs() > HALF_MAX && rhs.hi.abs() >= 0.5 {
            return self.mul_pow2(0.5) / rhs.mul_pow2(0.5);
        }
        if self.hi != 0.0
            && rhs.hi != 0.0
            && (self.hi.abs() < TINY_THRESHOLD || rhs.hi.abs() < TINY_THRESHOLD)
            && self.hi.abs() < LIFT_MAX
            && rhs.hi.abs() < LIFT_MAX
        {
            return self.mul_pow2(LIFT) / rhs.mul_pow2(LIFT);
        }
        let q1 = self.hi / rhs.hi;
        if !q1.is_finite() {
            return Self::from_f64(q1);
        }
        let prod = rhs.mul_f64(q1);
        let rem = self - prod;
        let q2 = rem.hi / rhs.hi;
        let res = two_sum(q1, q2);
        if res.is_finite() {
            res
        } else {
            Self::from_f64(res.hi)
        }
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
            let lo = u32::try_from(v & u64::from(u32::MAX)).unwrap();
            let hi = u32::try_from(v >> 32).unwrap();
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
            let lo = u32::try_from(mant & u64::from(u32::MAX)).unwrap();
            let hi = u32::try_from(mant >> 32).unwrap();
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
                self.exp += i32::try_from(zero_words).unwrap() * 32;
            }
            let Some(&first) = self.limbs.first() else {
                return self;
            };
            let tz = first.trailing_zeros();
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
            let bit_shift = u32::try_from(bits % 32).unwrap();
            let mut out = vec![0_u32; word_shift + limbs.len() + usize::from(bit_shift > 0)];
            let tail = out
                .get_mut(word_shift..)
                .expect("out has length >= word_shift + limbs.len()");
            if bit_shift == 0 {
                for (slot, &w) in tail.iter_mut().zip(limbs) {
                    *slot = w;
                }
            } else {
                let mut carry = 0_u32;
                let mut slots = tail.iter_mut();
                for (&w, slot) in limbs.iter().zip(&mut slots) {
                    *slot = (w << bit_shift) | carry;
                    carry = w >> (32 - bit_shift);
                }
                *slots.next().expect("out has extra carry limb") = carry;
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
                out.push(u32::try_from(s & u64::from(u32::MAX)).unwrap());
                carry = s >> 32;
            }
            if carry != 0 {
                out.push(u32::try_from(carry).unwrap());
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
                    out.push(u32::try_from(diff + (1_i64 << 32)).unwrap());
                    borrow = 1;
                } else {
                    out.push(u32::try_from(diff).unwrap());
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
                    Self::shl_limbs(&self.limbs, usize::try_from(self.exp - other.exp).unwrap()),
                    other.limbs.clone(),
                    other.exp,
                )
            } else {
                (
                    self.limbs.clone(),
                    Self::shl_limbs(&other.limbs, usize::try_from(other.exp - self.exp).unwrap()),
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
                let mut slots = out.iter_mut().skip(i);
                for (&bw, slot) in other.limbs.iter().zip(&mut slots) {
                    let prod = u64::from(aw) * u64::from(bw) + u64::from(*slot) + carry;
                    *slot = u32::try_from(prod & u64::from(u32::MAX)).unwrap();
                    carry = prod >> 32;
                }
                *slots.next().expect("product fits in len_a + len_b limbs") =
                    u32::try_from(carry).unwrap();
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

    #[expect(
        clippy::float_cmp,
        reason = "canonical double-double non-overlapping invariant is defined by exact IEEE-754 fl(hi + lo) == hi"
    )]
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
        f64::from_bits(sign | (u64::from((exp + 1023).cast_unsigned()) << 52) | mant)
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
        // Occasionally test the overflow-guarded `f64::MAX` regime (`2^1023`, including mantissas
        // right at the top of the binade where `rhs.mul_f64(q1)` overflows inside `Div`) and the
        // near-subnormal regime (`2^[-1020..-960]`) against the exact dyadic oracle.
        if tc.draw(gs::integers::<u8>().min_value(0).max_value(4)) == 0 {
            let near_max = tc.draw(gs::booleans());
            if near_max {
                tc.event("dd/extreme_near_max");
                // Draw `x` in the top binade (`2^1023`), biasing within the top 8 ULPs of
                // `±f64::MAX` so `rhs.mul_f64(x.hi / rhs.hi)` overflows and exercises `Div`'s
                // power-of-two halving guard against the exact dyadic oracle.
                let sign = u64::from(tc.draw(gs::booleans())) << 63;
                let mant = if tc.draw(gs::booleans()) {
                    let ulp_back = tc.draw(gs::integers::<u64>().min_value(0).max_value(7));
                    ((1_u64 << 52) - 1) - ulp_back
                } else {
                    let low_mant = tc.draw(
                        gs::integers::<u64>()
                            .min_value(0)
                            .max_value((1_u64 << 48) - 1),
                    );
                    ((1_u64 << 52) - 1) - low_mant
                };
                let hi = f64::from_bits(sign | ((1023_u64 + 1023) << 52) | mant);
                let lo = draw_f64_exp(&tc, 1023 - 105, 1023 - 54);
                let x = two_sum(hi, lo);
                let y = draw_dd(&tc, 0, 30);
                let ex = Dyadic::from_dd(x);
                let ey = Dyadic::from_dd(y);
                let q = x / y;
                assert!(is_canonical(q) && q.is_finite());
                assert!(
                    within_u2(&Dyadic::from_dd(q).mul(&ey).sub(&ex), &ex, 10),
                    "near-max div exceeded 10 u² bound for x={x:?}, y={y:?}"
                );
                let s = x.abs().sqrt();
                assert!(is_canonical(s) && s.is_finite());
                let sx = Dyadic::from_dd(s);
                assert!(
                    within_u2(&sx.mul(&sx).sub(&ex.abs()), &ex.abs(), 7),
                    "near-max sqrt exceeded 7 u² bound for x={x:?}"
                );
                let y_peer = draw_dd(&tc, 1020, 1022);
                let ey_peer = Dyadic::from_dd(y_peer);
                let mid = x.midpoint(y_peer);
                assert!(is_canonical(mid) && mid.is_finite());
                let exact_mid = ex.add(&ey_peer).mul_pow2(-1);
                let mid_scale = ex.abs().add(&ey_peer.abs()).mul_pow2(-1);
                assert!(
                    within_u2(&Dyadic::from_dd(mid).sub(&exact_mid), &mid_scale, 3),
                    "near-max midpoint exceeded 3 u² bound"
                );
                let h = x.mul_pow2(0.25).hypot(y_peer.mul_pow2(0.25));
                assert!(is_canonical(h) && h.is_finite());
                let hx = Dyadic::from_dd(h);
                let ex_q = ex.mul_pow2(-2);
                let ey_q = ey_peer.mul_pow2(-2);
                let exact_sq = ex_q.mul(&ex_q).add(&ey_q.mul(&ey_q));
                assert!(
                    within_u2(&hx.mul(&hx).sub(&exact_sq), &exact_sq, 30),
                    "near-max hypot exceeded 30 u² bound"
                );

                // Exercise the secondary overflow boundary right at `±f64::MAX` where `hi` stays
                // finite while the low-word carry overflows `fast_two_sum`/`two_sum` across
                // `Add`, `Mul`, `mul_f64`, and `Div`.
                let check_overflow_or_bound =
                    |got: DoubleDouble,
                     exact: &Dyadic,
                     scale: &Dyadic,
                     factor: u64,
                     label: &str| {
                        if got.is_finite() {
                            assert!(is_canonical(got));
                            assert!(
                                within_u2(&Dyadic::from_dd(got).sub(exact), scale, factor),
                                "near-max {label} exceeded {factor} u² bound"
                            );
                        } else {
                            assert!(
                                got.hi.is_infinite() && got.lo == 0.0,
                                "near-max {label} overflow must produce clean ±∞ (lo=0), got {got:?}"
                            );
                            assert_eq!(got.partial_cmp(&got), Some(Ordering::Equal));
                        }
                    };
                let sgn = if x.hi.is_sign_negative() { -1.0 } else { 1.0 };
                // Add carry overflow: `a.hi + b.hi == ±f64::MAX` (exact) while `a.lo + b.lo`
                // straddles `±0.5 * ULP(f64::MAX)` so `mid` overflows cleanly to `±∞`.
                let a_frac = tc.draw(gs::integers::<u8>().min_value(1).max_value(3));
                let a_hi =
                    sgn * f64::from_bits(((1023_u64 + 1023) << 52) | (u64::from(a_frac) << 49));
                let b_hi = sgn * f64::MAX - a_hi;
                let a_lo_frac = tc.draw(gs::floats::<f64>().min_value(0.32).max_value(0.49));
                let b_lo_frac = tc.draw(gs::floats::<f64>().min_value(0.32).max_value(0.49));
                let a_ulp = (a_hi.abs() - a_hi.abs().next_down()).max(1.0);
                let b_ulp = (b_hi.abs() - b_hi.abs().next_down()).max(1.0);
                let a_split = two_sum(a_hi, sgn * a_lo_frac * a_ulp);
                let b_split = two_sum(b_hi, sgn * b_lo_frac * b_ulp);
                let ea = Dyadic::from_dd(a_split);
                let eb = Dyadic::from_dd(b_split);
                check_overflow_or_bound(
                    a_split + b_split,
                    &ea.add(&eb),
                    &ea.abs().add(&eb.abs()),
                    3,
                    "add",
                );
                // Mul / `mul_f64` carry overflow: `5 * 2^k` satisfies `2^53 - 1 ≡ 1 (mod 5)`,
                // giving exact `p.hi == ±f64::MAX` with `|p.lo| = 0.25 * ULP(f64::MAX)` so
                // `self.lo * rhs + p.lo` straddles `0.5 * ULP(f64::MAX)`.
                let pow2 = tc.draw(gs::integers::<i32>().min_value(-4).max_value(4));
                let rhs_f = 5.0 * 2.0_f64.powi(pow2);
                let mut m_hi = (f64::MAX / rhs_f).next_up();
                while !(m_hi * rhs_f).is_finite() {
                    m_hi = m_hi.next_down();
                }
                let m_ulp = m_hi - m_hi.next_down();
                let m_lo_frac = tc.draw(gs::floats::<f64>().min_value(0.32).max_value(0.49));
                let m_dd = two_sum(sgn * m_hi, sgn * m_lo_frac * m_ulp);
                let em = Dyadic::from_dd(m_dd);
                let mul_f_edge = m_dd.mul_f64(rhs_f);
                let exact_mf = em.mul(&Dyadic::from_f64(rhs_f));
                check_overflow_or_bound(mul_f_edge, &exact_mf, &exact_mf, 2, "mul_f64");
                let r_ulp = rhs_f.next_up() - rhs_f;
                let r_lo_frac = tc.draw(gs::floats::<f64>().min_value(0.0).max_value(0.48));
                let rhs_dd = two_sum(rhs_f, r_lo_frac * r_ulp);
                let mul_edge = m_dd * rhs_dd;
                let exact_m = em.mul(&Dyadic::from_dd(rhs_dd));
                check_overflow_or_bound(mul_edge, &exact_m, &exact_m, 4, "mul");
                // Div carry overflow: `±HALF_MAX / (0.5, y_lo)` gives finite `q1 = ±f64::MAX`
                // while `q2` carries `two_sum(q1, q2)` across `±f64::MAX`.
                let half_max = f64::MAX * 0.5;
                let hm_ulp = half_max - half_max.next_down();
                let x_div_lo = tc.draw(gs::floats::<f64>().min_value(0.2).max_value(0.48));
                let x_div = two_sum(sgn * half_max, sgn * x_div_lo * hm_ulp);
                let y_div_lo = tc.draw(gs::floats::<f64>().min_value(0.1).max_value(0.24));
                let y_div = two_sum(0.5, -y_div_lo * (0.5_f64.next_up() - 0.5));
                let div_edge = x_div / y_div;
                if div_edge.is_finite() {
                    assert!(is_canonical(div_edge));
                    let res = Dyadic::from_dd(div_edge)
                        .mul(&Dyadic::from_dd(y_div))
                        .sub(&Dyadic::from_dd(x_div));
                    assert!(within_u2(&res, &Dyadic::from_dd(x_div), 10));
                } else {
                    assert!(div_edge.hi.is_infinite() && div_edge.lo == 0.0);
                    assert_eq!(div_edge.partial_cmp(&div_edge), Some(Ordering::Equal));
                }
            } else {
                tc.event("dd/extreme_near_subnormal");
                let exp = tc.draw(gs::integers::<i32>().min_value(-1015).max_value(-960));
                let a_f = draw_f64_exp(&tc, exp, exp);
                let b_f = draw_f64_exp(&tc, 500, 560);
                let tp = two_prod(a_f, b_f);
                assert!(is_canonical(tp));
                assert_eq!(
                    Dyadic::from_dd(tp),
                    Dyadic::from_f64(a_f).mul(&Dyadic::from_f64(b_f)),
                    "FMA two_prod not exact near subnormal band"
                );
                let x = DoubleDouble::from_f64(a_f);
                let y = DoubleDouble::from_f64(draw_f64_exp(&tc, exp, exp));
                let ex = Dyadic::from_dd(x);
                let ey = Dyadic::from_dd(y);
                // Quotient `x / y` and `sqrt(|x|)` produce fully normal ~106-bit outputs even
                // when inputs sit in `[2^-1015, 2^-960]`, thanks to exact `2^128` lifting.
                let q = x / y;
                assert!(is_canonical(q) && q.is_finite());
                assert!(
                    within_u2(&Dyadic::from_dd(q).mul(&ey).sub(&ex), &ex, 10),
                    "near-subnormal div exceeded 10 u² bound for x={x:?}, y={y:?}"
                );
                let s = x.abs().sqrt();
                assert!(is_canonical(s) && s.is_finite());
                let sx = Dyadic::from_dd(s);
                assert!(
                    within_u2(&sx.mul(&sx).sub(&ex.abs()), &ex.abs(), 7),
                    "near-subnormal sqrt exceeded 7 u² bound for x={x:?}"
                );
                // `hypot` output `h` itself has exponent `exp`: below `2^-969`, `h.lo` sits in
                // the IEEE-754 subnormal band where any `(f64, f64)` pair has quantization step
                // `2^-1074`, so `|h² - (x²+y²)| <= 30 u² (x²+y²) + 4 |h| · 2^-1074`.
                let h = x.hypot(y);
                assert!(is_canonical(h) && h.is_finite());
                let hx = Dyadic::from_dd(h);
                let exact_sq = ex.mul(&ex).add(&ey.mul(&ey));
                let err = hx.mul(&hx).sub(&exact_sq).abs();
                let u2_part = exact_sq.mul(&Dyadic::from_u64(30)).mul_pow2(-106);
                let subnormal_floor = hx.abs().mul_pow2(-1072);
                assert!(
                    err.cmp_exact(&u2_part.add(&subnormal_floor)) != Ordering::Greater,
                    "near-subnormal hypot exceeded representable bound for x={x:?}, y={y:?}"
                );
            }
            return;
        }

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
        let sum_f = x.add_f64(b_f);
        assert!(is_canonical(sum_f));
        let eb_f = Dyadic::from_f64(b_f);
        let exact_sum_f = ex.add(&eb_f);
        let sum_f_scale = ex.abs().add(&eb_f.abs());
        assert!(
            within_u2(&Dyadic::from_dd(sum_f).sub(&exact_sum_f), &sum_f_scale, 2),
            "add_f64 exceeded JMP17 Alg. 4 2 u² bound"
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

        // 9. `unit_sin_cos`, `sin_cos`, and `atan2`: exact ~106-bit unit norm, angle-addition
        //    identities, and `atan2(sin(θ), cos(θ)) == θ` roundtrip.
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

        let a_rad = draw_dd(&tc, -10, 2);
        let b_rad = draw_dd(&tc, -10, 2);
        let (sa, ca) = a_rad.sin_cos();
        let (sb, cb) = b_rad.sin_cos();
        let (sab, cab) = (a_rad + b_rad).sin_cos();
        assert!(is_canonical(sa) && is_canonical(ca));
        let pyth = Dyadic::from_dd(sa)
            .mul(&Dyadic::from_dd(sa))
            .add(&Dyadic::from_dd(ca).mul(&Dyadic::from_dd(ca)))
            .sub(&one);
        assert!(
            within_u2(&pyth, &one, 64),
            "sin_cos Pythagorean residual exceeded 64 u² for a={a_rad:?}"
        );
        let add_sin_rhs = sa * cb + ca * sb;
        let add_cos_rhs = ca * cb - sa * sb;
        assert!(
            within_u2(
                &Dyadic::from_dd(sab).sub(&Dyadic::from_dd(add_sin_rhs)),
                &one,
                128
            ),
            "sin(a + b) addition law exceeded 128 u² for a={a_rad:?}, b={b_rad:?}"
        );
        assert!(
            within_u2(
                &Dyadic::from_dd(cab).sub(&Dyadic::from_dd(add_cos_rhs)),
                &one,
                128
            ),
            "cos(a + b) addition law exceeded 128 u² for a={a_rad:?}, b={b_rad:?}"
        );
        let theta_in_pi = a_rad
            - DoubleDouble::TAU
                * DoubleDouble::from_f64((a_rad / DoubleDouble::TAU).to_f64().round());
        let (st, ct) = theta_in_pi.sin_cos();
        let recovered = st.atan2(ct);
        assert!(is_canonical(recovered));
        let rec_diff = (recovered - theta_in_pi).abs();
        let wrap_diff = (rec_diff - DoubleDouble::TAU).abs().min(rec_diff);
        assert!(
            within_u2(&Dyadic::from_dd(wrap_diff), &one, 128),
            "atan2(sin(θ), cos(θ)) roundtrip exceeded 128 u² for θ={theta_in_pi:?}"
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

        // IEEE-clean ordering, overflow to `±∞`, `NaN` propagation, and `0^0 == 1`
        let pos_inf = DoubleDouble::from_f64(f64::INFINITY);
        let neg_inf = DoubleDouble::from_f64(f64::NEG_INFINITY);
        let nan = DoubleDouble::from_f64(f64::NAN);
        assert!(neg_inf < DoubleDouble::ZERO && DoubleDouble::ZERO < pos_inf && neg_inf < pos_inf);
        assert_ne!(pos_inf, neg_inf);
        assert_eq!(pos_inf, pos_inf);
        assert_eq!(neg_inf, neg_inf);
        assert_eq!(
            DoubleDouble::ZERO.partial_cmp(&DoubleDouble::ZERO),
            Some(Ordering::Equal)
        );
        assert!(nan != nan && nan.partial_cmp(&DoubleDouble::ZERO).is_none());
        assert_eq!(
            crate::geom::primitives::Scalar::total_cmp(&nan, &DoubleDouble::ZERO),
            f64::NAN.total_cmp(&0.0)
        );
        // Overflow to signed `±∞` with `lo == 0.0` across `Add`, `Sub`, `Mul`, `mul_f64`, and `Div`.
        let max_with_lo = two_sum(f64::MAX, 2.0_f64.powi(960));
        let half = DoubleDouble::from_f64(0.25);
        assert_eq!(max_with_lo + max_with_lo, pos_inf);
        assert_eq!((-max_with_lo) - max_with_lo, neg_inf);
        assert_eq!(max_with_lo * DoubleDouble::TWO, pos_inf);
        assert_eq!((-max_with_lo) * DoubleDouble::TWO, neg_inf);
        assert_eq!(max_with_lo.mul_f64(2.0), pos_inf);
        assert_eq!((-max_with_lo).mul_f64(2.0), neg_inf);
        assert_eq!(max_with_lo / half, pos_inf);
        assert_eq!((-max_with_lo) / half, neg_inf);
        assert_eq!(DoubleDouble::ONE / DoubleDouble::ZERO, pos_inf);
        assert_eq!((-DoubleDouble::ONE) / DoubleDouble::ZERO, neg_inf);
        // `NaN` propagation across every arithmetic op
        assert!((nan + DoubleDouble::ONE).to_f64().is_nan());
        assert!((nan * DoubleDouble::TWO).to_f64().is_nan());
        assert!(nan.mul_f64(2.0).to_f64().is_nan());
        assert!((nan / DoubleDouble::TWO).to_f64().is_nan());
        assert!((DoubleDouble::ONE / nan).to_f64().is_nan());
        assert!((DoubleDouble::ZERO / DoubleDouble::ZERO).to_f64().is_nan());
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

        // Exactness of every precomputed 106-bit reciprocal `1 / ((2n)(2n + 1))` in `SIN_TAYLOR_INV`
        for (idx, &inv) in DoubleDouble::SIN_TAYLOR_INV.iter().enumerate() {
            let n = (idx + 1) as u64;
            let denom = (2 * n) * (2 * n + 1);
            assert!(is_canonical(inv));
            let err = Dyadic::from_dd(inv).mul(&Dyadic::from_u64(denom)).sub(&one);
            assert!(within_u2(&err, &one, 2));
        }

        // Exactness of every binomial reciprocal path in `div_small_u32` (plus generic fallback)
        for denom in [
            1_u32, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 15, 20, 21, 28, 35, 36, 56, 70, 84, 126,
        ] {
            let inv = DoubleDouble::ONE.div_small_u32(denom);
            assert!(is_canonical(inv));
            let err = Dyadic::from_dd(inv)
                .mul(&Dyadic::from_u64(u64::from(denom)))
                .sub(&one);
            assert!(within_u2(&err, &one, 10));
        }
    }
}
