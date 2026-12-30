use core::{
    f64::consts::{FRAC_PI_2, TAU},
    ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign},
};

/// Computes `a * b - c * d` without catastrophic cancellation using Kahan's 2-FMA algorithm.
///
/// <https://en.wikipedia.org/wiki/Multiply%E2%80%93accumulate_operation#Fused_multiply%E2%80%93add>
#[inline]
pub(in crate::geom) fn diff_of_products(a: f64, b: f64, c: f64, d: f64) -> f64 {
    let cd = c * d;
    let err = (-c).mul_add(d, cd);
    a.mul_add(b, -cd) + err
}

/// Computes `a * b + c * d` without catastrophic cancellation using Kahan's 2-FMA algorithm.
#[inline]
pub(in crate::geom) fn sum_of_products(a: f64, b: f64, c: f64, d: f64) -> f64 {
    diff_of_products(a, b, -c, d)
}

/// Computes `v.x² + v.y² - 1.0` without catastrophic cancellation near the unit circle.
///
/// Orders `a = max(|v.x|, |v.y|)` and `b = min(|v.x|, |v.y|)` so `a² ∈ [0.5, 1.0]` on the unit
/// circle (making `aa - 1.0` bit-exact by Sterbenz's lemma) and retains both FMA squaring
/// remainders `ea, eb` via `TwoProd`.
#[inline]
pub(in crate::geom) fn unit_circle_residual(v: Vector) -> f64 {
    let (a, b) = if v.x.abs() >= v.y.abs() {
        (v.x, v.y)
    } else {
        (v.y, v.x)
    };
    let aa = a * a;
    if !aa.is_finite() {
        return aa;
    }
    let ea = a.mul_add(a, -aa);
    let bb = b * b;
    let eb = b.mul_add(b, -bb);
    ((aa - 1.0) + bb) + (ea + eb)
}

/// Exact, monotonic linear interpolation (C++20 P0811R3): exact at `t ∈ {0, 1}` and when `a == b`,
/// monotonic in `t`, and NaN-preserving.
#[inline]
pub(in crate::geom) fn lerp_f64(a: f64, b: f64, t: f64) -> f64 {
    #[allow(clippy::float_cmp)]
    if (a <= 0.0 && b >= 0.0) || (a >= 0.0 && b <= 0.0) {
        t * b + (1.0 - t) * a
    } else if t == 1.0 {
        b
    } else {
        let x = t.mul_add(b - a, a);
        if (t > 1.0) == (b > a) {
            if x < b { b } else { x }
        } else if x > b {
            b
        } else {
            x
        }
    }
}

/// A 2D point in Cartesian coordinates.
#[must_use]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    #[inline]
    pub const fn zero() -> Self {
        Self { x: 0.0, y: 0.0 }
    }

    #[inline]
    pub const fn to_vector(self) -> Vector {
        Vector {
            x: self.x,
            y: self.y,
        }
    }

    #[inline]
    pub const fn to_array(self) -> [f64; 2] {
        [self.x, self.y]
    }

    #[inline]
    pub const fn min(self, other: Self) -> Self {
        Self {
            x: self.x.min(other.x),
            y: self.y.min(other.y),
        }
    }

    #[inline]
    pub const fn max(self, other: Self) -> Self {
        Self {
            x: self.x.max(other.x),
            y: self.y.max(other.y),
        }
    }

    /// Linearly interpolates between `self` (`t = 0`) and `other` (`t = 1`).
    #[inline]
    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            x: lerp_f64(self.x, other.x, t),
            y: lerp_f64(self.y, other.y, t),
        }
    }
}

#[inline]
pub const fn point(x: f64, y: f64) -> Point {
    Point { x, y }
}

impl Add<Vector> for Point {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Vector) -> Self {
        Self {
            x: self.x + rhs.x,
            y: self.y + rhs.y,
        }
    }
}

impl Sub<Vector> for Point {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Vector) -> Self {
        Self {
            x: self.x - rhs.x,
            y: self.y - rhs.y,
        }
    }
}

impl Sub<Point> for Point {
    type Output = Vector;
    #[inline]
    fn sub(self, rhs: Self) -> Vector {
        Vector {
            x: self.x - rhs.x,
            y: self.y - rhs.y,
        }
    }
}

/// A 2D displacement vector.
#[must_use]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vector {
    pub x: f64,
    pub y: f64,
}

impl Vector {
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    #[inline]
    pub const fn zero() -> Self {
        Self { x: 0.0, y: 0.0 }
    }

    #[inline]
    pub const fn splat(v: f64) -> Self {
        Self { x: v, y: v }
    }

    #[inline]
    pub const fn square_length(self) -> f64 {
        self.x * self.x + self.y * self.y
    }

    /// Euclidean norm computed via `f64::hypot` to avoid overflow/underflow.
    #[inline]
    pub fn length(self) -> f64 {
        self.x.hypot(self.y)
    }

    /// Unit vector in the direction of `self` (`NaN` if `self` is zero).
    #[inline]
    pub fn normalize(self) -> Self {
        let len = self.length();
        Self {
            x: self.x / len,
            y: self.y / len,
        }
    }

    /// 2D dot product `self.x * other.x + self.y * other.y` (via Kahan 2-FMA).
    #[inline]
    pub fn dot(self, other: Self) -> f64 {
        sum_of_products(self.x, other.x, self.y, other.y)
    }

    /// 2D scalar cross product `self.x * other.y - self.y * other.x` (via Kahan 2-FMA).
    #[inline]
    pub fn cross(self, other: Self) -> f64 {
        diff_of_products(self.x, other.y, self.y, other.x)
    }

    /// Returns the vector rotated 90° counter-clockwise: `(-y, x)`.
    #[inline]
    pub const fn perp(self) -> Self {
        Self {
            x: -self.y,
            y: self.x,
        }
    }

    /// Linearly interpolates between `self` (`t = 0`) and `other` (`t = 1`).
    #[inline]
    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            x: lerp_f64(self.x, other.x, t),
            y: lerp_f64(self.y, other.y, t),
        }
    }

    /// Angle from the positive X axis.
    #[inline]
    pub fn angle_from_x_axis(self) -> Angle {
        Angle::radians(self.y.atan2(self.x))
    }
}

#[inline]
pub const fn vector(x: f64, y: f64) -> Vector {
    Vector { x, y }
}

impl From<[f64; 2]> for Vector {
    #[inline]
    fn from([x, y]: [f64; 2]) -> Self {
        Self { x, y }
    }
}

impl Add for Vector {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self {
            x: self.x + rhs.x,
            y: self.y + rhs.y,
        }
    }
}

impl AddAssign for Vector {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        self.x += rhs.x;
        self.y += rhs.y;
    }
}

impl Sub for Vector {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self {
            x: self.x - rhs.x,
            y: self.y - rhs.y,
        }
    }
}

impl SubAssign for Vector {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        self.x -= rhs.x;
        self.y -= rhs.y;
    }
}

impl Neg for Vector {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self {
            x: -self.x,
            y: -self.y,
        }
    }
}

impl Mul<f64> for Vector {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: f64) -> Self {
        Self {
            x: self.x * rhs,
            y: self.y * rhs,
        }
    }
}

impl Div<f64> for Vector {
    type Output = Self;
    #[inline]
    fn div(self, rhs: f64) -> Self {
        Self {
            x: self.x / rhs,
            y: self.y / rhs,
        }
    }
}

/// An angle stored in radians.
#[must_use]
#[derive(Debug, Clone, Copy, Default, PartialEq, PartialOrd)]
pub struct Angle {
    pub radians: f64,
}

impl Angle {
    #[inline]
    pub const fn radians(radians: f64) -> Self {
        Self { radians }
    }

    #[inline]
    pub const fn degrees(degrees: f64) -> Self {
        Self {
            radians: degrees.to_radians(),
        }
    }

    #[inline]
    pub const fn zero() -> Self {
        Self { radians: 0.0 }
    }

    #[inline]
    pub const fn two_pi() -> Self {
        Self { radians: TAU }
    }

    #[inline]
    pub const fn frac_pi_2() -> Self {
        Self { radians: FRAC_PI_2 }
    }

    /// Normalizes the angle to `[0, 2π)`.
    #[inline]
    pub fn positive(self) -> Self {
        let radians = self.radians.rem_euclid(TAU);
        Self {
            radians: if radians >= TAU { 0.0 } else { radians },
        }
    }

    #[inline]
    pub const fn to_degrees(self) -> f64 {
        self.radians.to_degrees()
    }

    #[inline]
    pub fn sin_cos(self) -> (f64, f64) {
        self.radians.sin_cos()
    }
}

impl Add for Angle {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self {
            radians: self.radians + rhs.radians,
        }
    }
}

impl Sub for Angle {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self {
            radians: self.radians - rhs.radians,
        }
    }
}

impl Neg for Angle {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self {
            radians: -self.radians,
        }
    }
}

impl Mul<f64> for Angle {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: f64) -> Self {
        Self {
            radians: self.radians * rhs,
        }
    }
}

impl Div<Angle> for Angle {
    type Output = f64;
    #[inline]
    fn div(self, rhs: Self) -> f64 {
        self.radians / rhs.radians
    }
}

#[cfg(test)]
mod tests {
    use core::f64::consts::TAU;

    use hegel::TestCase;

    use super::{Angle, diff_of_products, point, unit_circle_residual, vector};
    use crate::geom::test_generators::coord;

    #[hegel::test]
    fn diff_of_products_identities(tc: TestCase) {
        let a = tc.draw(coord(-1e6, 1e6));
        let b = tc.draw(coord(-1e6, 1e6));
        let c = tc.draw(coord(-1e6, 1e6));
        let d = tc.draw(coord(-1e6, 1e6));

        // Exact cancellation when a*b == c*d
        assert_eq!(diff_of_products(a, b, a, b), 0.0);
        assert_eq!(diff_of_products(a, b, b, a), 0.0);

        // Exact antisymmetry: (a*b - c*d) == -(c*d - a*b)
        let fwd = diff_of_products(a, b, c, d);
        let rev = diff_of_products(c, d, a, b);
        assert!(
            (fwd + rev).abs() <= 4.0 * f64::EPSILON * fwd.abs().max(1.0),
            "antisymmetry failed: fwd={fwd}, rev={rev}"
        );

        // unit_circle_residual: exact axis/symmetry/sign invariance, near-circle accuracy, overflow-safe
        let theta = tc.draw(coord(0.0, TAU));
        let delta = tc.draw(coord(-1e-6, 1e-6));
        let (s, c) = theta.sin_cos();
        let r = 1.0 + delta;
        let v = vector(r * c, r * s);
        let res = unit_circle_residual(v);
        assert_eq!(res, unit_circle_residual(vector(v.y, v.x)));
        assert_eq!(res, unit_circle_residual(vector(-v.x, v.y)));
        assert_eq!(res, unit_circle_residual(vector(v.x, -v.y)));
        let expected = delta * (2.0 + delta);
        assert!(
            (res - expected).abs() <= 8.0 * f64::EPSILON,
            "unit_circle_residual drift: res={res:e}, expected={expected:e}, v={v:?}"
        );
        // Even below `√ε` where naive `square_length() - 1.0` cancels completely to `0.0`,
        // `unit_circle_residual` recovers the exact `b²` term.
        let tiny = 2.0_f64.powi(-30);
        assert_eq!(unit_circle_residual(vector(1.0, tiny)), tiny * tiny);
        assert!(unit_circle_residual(vector(1e200, 1.0)).is_infinite());
    }

    #[hegel::test]
    fn vector_perp_dot_cross_and_angle_laws(tc: TestCase) {
        let vx = tc.draw(coord(-1e3, 1e3));
        let vy = tc.draw(coord(-1e3, 1e3));
        let v = vector(vx, vy);
        let p = v.perp();

        // perp is orthogonal and preserves length
        assert!(v.dot(p).abs() <= 1e-12 * v.square_length().max(1.0));
        assert!(
            (v.square_length() - p.square_length()).abs() <= 1e-12 * v.square_length().max(1.0)
        );
        // v × perp(v) == |v|^2
        assert!((v.cross(p) - v.square_length()).abs() <= 1e-12 * v.square_length().max(1.0));
        // v × v == 0
        assert_eq!(v.cross(v), 0.0);

        // Angle normalization keeps value in [0, 2π) and preserves sin/cos
        let raw_rad = tc.draw(coord(-10.0 * TAU, 10.0 * TAU));
        let raw = Angle::radians(raw_rad);
        let pos = raw.positive();
        assert!((0.0..TAU).contains(&pos.radians), "pos={}", pos.radians);
        let (s1, c1) = raw.sin_cos();
        let (s2, c2) = pos.sin_cos();
        assert!((s1 - s2).abs() <= 1e-12 && (c1 - c2).abs() <= 1e-12);

        // Point & Vector lerp endpoints, symmetry, and distance proportionality
        let p0 = point(tc.draw(coord(-1e3, 1e3)), tc.draw(coord(-1e3, 1e3)));
        let p1 = point(tc.draw(coord(-1e3, 1e3)), tc.draw(coord(-1e3, 1e3)));
        let t = tc.draw(coord(0.0, 1.0));
        assert_eq!(p0.lerp(p1, 0.0), p0);
        assert_eq!(p0.lerp(p1, 1.0), p1);
        assert_eq!(
            p0.to_vector().lerp(p1.to_vector(), t),
            p0.lerp(p1, t).to_vector()
        );
        let seg_len = (p1 - p0).length().max(1.0);
        let p_t = p0.lerp(p1, t);
        assert!((p_t - p1.lerp(p0, 1.0 - t)).length() <= 1e-11 * seg_len);
        assert!(((p_t - p0).length() - t * (p1 - p0).length()).abs() <= 1e-11 * seg_len);

        // Vector normalize & angle_from_x_axis roundtrip for non-zero vectors
        if v.length() >= 1e-3 {
            let n = v.normalize();
            assert!((n.length() - 1.0).abs() <= 1e-12);
            assert!((n * v.length() - v).length() <= 1e-11 * v.length());
            let (s, c) = v.angle_from_x_axis().sin_cos();
            assert!((vector(c, s) * v.length() - v).length() <= 1e-11 * v.length());
        }

        // Angle degrees <-> radians roundtrip & constants
        let deg = tc.draw(coord(-720.0, 720.0));
        assert!((Angle::degrees(deg).to_degrees() - deg).abs() <= 1e-11);
        assert!((Angle::frac_pi_2().to_degrees() - 90.0).abs() <= 1e-12);

        // Point/Vector array conversions and AddAssign/SubAssign laws
        assert_eq!(p0.to_array(), [p0.x, p0.y]);
        assert_eq!(super::Vector::from([vx, vy]), v);
        let mut acc = super::Vector::zero();
        acc += v;
        assert_eq!(acc, v);
        acc -= v;
        assert_eq!(acc, super::Vector::zero());
    }
}
