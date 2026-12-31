use super::{
    box2d::Box2D,
    vec::{Angle, Point, Vector, diff_of_products, sum_of_products},
};
use crate::geom::traits::Transformable;

/// A 2D affine transform using row-vector convention:
/// `x' = x * m11 + y * m21 + m31`
/// `y' = x * m12 + y * m22 + m32`
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub m11: f64,
    pub m12: f64,
    pub m21: f64,
    pub m22: f64,
    pub m31: f64,
    pub m32: f64,
}

impl Default for Transform {
    #[inline]
    fn default() -> Self {
        Self::identity()
    }
}

impl Transform {
    #[inline]
    pub const fn new(m11: f64, m12: f64, m21: f64, m22: f64, m31: f64, m32: f64) -> Self {
        Self {
            m11,
            m12,
            m21,
            m22,
            m31,
            m32,
        }
    }

    #[inline]
    pub const fn identity() -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0)
    }

    #[inline]
    pub const fn translation(x: f64, y: f64) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, x, y)
    }

    #[inline]
    pub const fn scale(x: f64, y: f64) -> Self {
        Self::new(x, 0.0, 0.0, y, 0.0, 0.0)
    }

    /// Counter-clockwise rotation by `angle` about the origin.
    #[inline]
    pub fn rotation(angle: Angle) -> Self {
        let (sin, cos) = angle.sin_cos();
        Self::new(cos, sin, -sin, cos, 0.0, 0.0)
    }

    /// Horizontal shear (`x' = x + y * tan(angle)`).
    #[inline]
    pub fn skew_x(angle: Angle) -> Self {
        Self::new(1.0, 0.0, angle.radians.tan(), 1.0, 0.0, 0.0)
    }

    /// Vertical shear (`y' = y + x * tan(angle)`).
    #[inline]
    pub fn skew_y(angle: Angle) -> Self {
        Self::new(1.0, angle.radians.tan(), 0.0, 1.0, 0.0, 0.0)
    }

    /// Returns the transform applying `self` followed by `other`.
    #[inline]
    pub fn then(&self, other: &Self) -> Self {
        Self {
            m11: sum_of_products(self.m11, other.m11, self.m12, other.m21),
            m12: sum_of_products(self.m11, other.m12, self.m12, other.m22),
            m21: sum_of_products(self.m21, other.m11, self.m22, other.m21),
            m22: sum_of_products(self.m21, other.m12, self.m22, other.m22),
            m31: sum_of_products(self.m31, other.m11, self.m32, other.m21) + other.m31,
            m32: sum_of_products(self.m31, other.m12, self.m32, other.m22) + other.m32,
        }
    }

    /// Translates by `offset` *before* applying `self`.
    #[inline]
    pub fn pre_translate(&self, offset: Vector) -> Self {
        Self::translation(offset.x, offset.y).then(self)
    }

    /// Translates by `offset` *after* applying `self`.
    #[inline]
    pub fn then_translate(&self, offset: Vector) -> Self {
        self.then(&Self::translation(offset.x, offset.y))
    }

    #[inline]
    pub fn then_rotate(&self, angle: Angle) -> Self {
        self.then(&Self::rotation(angle))
    }

    #[inline]
    pub fn then_scale(&self, sx: f64, sy: f64) -> Self {
        self.then(&Self::scale(sx, sy))
    }

    /// Determinant `m11 * m22 - m12 * m21` of the 2×2 linear part (via Kahan 2-FMA).
    #[inline]
    pub fn determinant(&self) -> f64 {
        diff_of_products(self.m11, self.m22, self.m12, self.m21)
    }

    /// Returns the inverse transform, or `None` if `self` is singular or non-finite.
    /// Falls back to exact power-of-two exponent rescaling when the linear determinant or
    /// translation products would overflow or underflow outside `[1e-154, 1e154]`.
    pub fn inverse(&self) -> Option<Self> {
        if !self.m11.is_finite()
            || !self.m12.is_finite()
            || !self.m21.is_finite()
            || !self.m22.is_finite()
            || !self.m31.is_finite()
            || !self.m32.is_finite()
        {
            return None;
        }
        let lin_max = self
            .m11
            .abs()
            .max(self.m12.abs())
            .max(self.m21.abs())
            .max(self.m22.abs());
        if lin_max == 0.0 {
            return None;
        }

        // Fast path for normal-range linear entries (zero overhead on typical transforms).
        let det = self.determinant();
        if det != 0.0 && det.is_finite() {
            let inv_det = 1.0 / det;
            let inv = Self {
                m11: self.m22 * inv_det,
                m12: -self.m12 * inv_det,
                m21: -self.m21 * inv_det,
                m22: self.m11 * inv_det,
                m31: diff_of_products(self.m21, self.m32, self.m22, self.m31) * inv_det,
                m32: diff_of_products(self.m12, self.m31, self.m11, self.m32) * inv_det,
            };
            if inv.m11.is_finite()
                && inv.m12.is_finite()
                && inv.m21.is_finite()
                && inv.m22.is_finite()
                && inv.m31.is_finite()
                && inv.m32.is_finite()
            {
                return Some(inv);
            }
        }

        // Fallback: exact power-of-two exponent rescaling (0 ULP mantissa change) so extreme
        // linear scales (`1e-300..1e300`) and translations invert without intermediate overflow.
        let e_lin = extract_pow2_exp(lin_max);
        let a11 = scale_pow2(self.m11, -e_lin);
        let a12 = scale_pow2(self.m12, -e_lin);
        let a21 = scale_pow2(self.m21, -e_lin);
        let a22 = scale_pow2(self.m22, -e_lin);
        let det_s = diff_of_products(a11, a22, a12, a21);
        if det_s == 0.0 || !det_s.is_finite() {
            return None;
        }
        let m11 = scale_pow2(a22 / det_s, -e_lin);
        let m12 = scale_pow2(-a12 / det_s, -e_lin);
        let m21 = scale_pow2(-a21 / det_s, -e_lin);
        let m22 = scale_pow2(a11 / det_s, -e_lin);

        let t_max = self.m31.abs().max(self.m32.abs());
        let (m31, m32) = if t_max == 0.0 {
            (0.0, 0.0)
        } else {
            let e_t = extract_pow2_exp(t_max);
            let tx = scale_pow2(self.m31, -e_t);
            let ty = scale_pow2(self.m32, -e_t);
            let shift = e_t - e_lin;
            (
                scale_pow2(diff_of_products(a21, ty, a22, tx) / det_s, shift),
                scale_pow2(diff_of_products(a12, tx, a11, ty) / det_s, shift),
            )
        };
        let inv = Self {
            m11,
            m12,
            m21,
            m22,
            m31,
            m32,
        };
        if inv.m11.is_finite()
            && inv.m12.is_finite()
            && inv.m21.is_finite()
            && inv.m22.is_finite()
            && inv.m31.is_finite()
            && inv.m32.is_finite()
        {
            Some(inv)
        } else {
            None
        }
    }

    #[inline]
    pub fn transform_point(&self, pt: Point) -> Point {
        Point {
            x: sum_of_products(pt.x, self.m11, pt.y, self.m21) + self.m31,
            y: sum_of_products(pt.x, self.m12, pt.y, self.m22) + self.m32,
        }
    }

    /// Applies only the 2×2 linear part (ignoring translation).
    #[inline]
    pub fn transform_vector(&self, v: Vector) -> Vector {
        Vector {
            x: sum_of_products(v.x, self.m11, v.y, self.m21),
            y: sum_of_products(v.x, self.m12, v.y, self.m22),
        }
    }

    /// Returns the axis-aligned bounding box enclosing the four transformed corners of `bbox`.
    #[inline]
    pub fn outer_transformed_box(&self, bbox: &Box2D) -> Box2D {
        let p0 = self.transform_point(bbox.min);
        let p1 = self.transform_point(Point::new(bbox.max.x, bbox.min.y));
        let p2 = self.transform_point(Point::new(bbox.min.x, bbox.max.y));
        let p3 = self.transform_point(bbox.max);
        Box2D::new(p0.min(p1).min(p2).min(p3), p0.max(p1).max(p2).max(p3))
    }

    #[inline]
    pub const fn to_array(&self) -> [f64; 6] {
        [self.m11, self.m12, self.m21, self.m22, self.m31, self.m32]
    }
}

impl Transformable for Point {
    #[inline]
    fn transformed(&self, transform: &Transform) -> Self {
        transform.transform_point(*self)
    }
}

impl Transformable for Box2D {
    #[inline]
    fn transformed(&self, transform: &Transform) -> Self {
        transform.outer_transformed_box(self)
    }
}

/// Extracts the unbiased IEEE-754 binary exponent of a strictly positive finite `f64`
/// (normal or subnormal) so `scale_pow2(v, -exp) ∈ [1.0, 2.0)`.
#[inline]
fn extract_pow2_exp(v: f64) -> i32 {
    const SUBNORMAL_SCALE: f64 = 18_014_398_509_481_984.0; // 2^54
    let (norm, bias) = if v < f64::MIN_POSITIVE {
        (v * SUBNORMAL_SCALE, 1023 + 54)
    } else {
        (v, 1023)
    };
    (((norm.to_bits() >> 52) & 0x7ff) as i32) - bias
}

/// Multiplies `x` by `2^exp` via exact power-of-two IEEE-754 exponent shifts (0 ULP rounding
/// whenever the result stays in normal range).
#[inline]
fn scale_pow2(mut x: f64, mut exp: i32) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let pow2 = |e: i32| f64::from_bits(u64::from((e + 1023).cast_unsigned()) << 52);
    while exp > 1023 {
        x *= pow2(1023);
        exp -= 1023;
        if !x.is_finite() {
            return x;
        }
    }
    while exp < -1022 {
        x *= pow2(-1022);
        exp += 1022;
        if x == 0.0 {
            return x;
        }
    }
    x * pow2(exp)
}

#[cfg(test)]
mod tests {
    use hegel::TestCase;

    use super::Transform;
    use crate::geom::{
        primitives::{Box2D, Point},
        test_generators::{affine_transform, point_in, rect_in},
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-50.0, -50.0), Point::new(50.0, 50.0));

    fn approx_transform(a: Transform, b: Transform, tol: f64) -> bool {
        a.to_array()
            .into_iter()
            .zip(b.to_array())
            .all(|(x, y)| (x - y).abs() <= tol)
    }

    #[hegel::test]
    fn transform_group_and_action_laws(tc: TestCase) {
        let a = tc.draw(affine_transform(5.0, 50.0));
        let b = tc.draw(affine_transform(5.0, 50.0));
        let c = tc.draw(affine_transform(5.0, 50.0));
        let p = tc.draw(point_in(BOUNDS));

        // Identity & Default
        assert_eq!(Transform::default(), Transform::identity());
        assert_eq!(a.then(&Transform::identity()), a);
        assert_eq!(Transform::identity().then(&a), a);

        // pre_translate equivalence: T.pre_translate(v) == translation(v).then(T)
        let offset = crate::geom::primitives::vector(
            tc.draw(crate::geom::test_generators::coord(-50.0, 50.0)),
            tc.draw(crate::geom::test_generators::coord(-50.0, 50.0)),
        );
        assert!(approx_transform(
            a.pre_translate(offset),
            Transform::translation(offset.x, offset.y).then(&a),
            1e-11
        ));

        // Transformable impls for Point & Box2D match direct methods
        use crate::geom::traits::Transformable;
        assert_eq!(p.transformed(&a), a.transform_point(p));

        // Associativity: (a * b) * c == a * (b * c)
        let lhs = a.then(&b).then(&c);
        let rhs = a.then(&b.then(&c));
        let scale = lhs
            .to_array()
            .into_iter()
            .map(f64::abs)
            .fold(1.0_f64, f64::max);
        assert!(
            approx_transform(lhs, rhs, 1e-10 * scale),
            "associativity failed: lhs={lhs:?}, rhs={rhs:?}"
        );

        // Point action homomorphism: (a.then(b))(p) == b(a(p))
        let composed = a.then(&b).transform_point(p);
        let sequential = b.transform_point(a.transform_point(p));
        let pt_scale = composed.x.abs().max(composed.y.abs()).max(1.0);
        assert!((composed - sequential).length() <= 1e-10 * pt_scale);

        // Determinant multiplicativity: det(a * b) == det(a) * det(b)
        let det_ab = a.then(&b).determinant();
        let det_a_det_b = a.determinant() * b.determinant();
        assert!(
            (det_ab - det_a_det_b).abs() <= 1e-10 * det_a_det_b.abs().max(1.0),
            "det mismatch: {det_ab} vs {det_a_det_b}"
        );

        // Inverse: a * a^-1 == I and a^-1 * a == I
        let inv = a.inverse().expect("non-singular transform must invert");
        assert!(
            approx_transform(a.then(&inv), Transform::identity(), 1e-9),
            "a * a^-1 = {:?}",
            a.then(&inv)
        );
        assert!(
            approx_transform(inv.then(&a), Transform::identity(), 1e-9),
            "a^-1 * a = {:?}",
            inv.then(&a)
        );

        // Extreme-scale inverse (`2^±664 ≈ 10^±200`, where raw `det` overflows/underflows in
        // `f64`, using exact powers of two so constructing `scaled` adds zero rounding error).
        let extreme_s = if tc.draw(hegel::generators::booleans()) {
            f64::from_bits(((1023 + 664) as u64) << 52)
        } else {
            f64::from_bits(((1023 - 664) as u64) << 52)
        };
        let scaled = Transform::new(
            a.m11 * extreme_s,
            a.m12 * extreme_s,
            a.m21 * extreme_s,
            a.m22 * extreme_s,
            a.m31 * extreme_s,
            a.m32 * extreme_s,
        );
        let scaled_inv = scaled
            .inverse()
            .expect("extreme-scale non-singular transform must invert");
        assert!(
            approx_transform(scaled.then(&scaled_inv), Transform::identity(), 1e-9),
            "scaled * scaled^-1 = {:?}",
            scaled.then(&scaled_inv)
        );
        // Only compare entrywise against `inv / extreme_s` when constructing `scaled` did not
        // lose mantissa bits to IEEE-754 subnormal/zero underflow on any non-zero entry of `a`.
        let all_entries_normal = a
            .to_array()
            .into_iter()
            .zip(scaled.to_array())
            .all(|(orig, sc)| orig == 0.0 || sc.abs() >= f64::MIN_POSITIVE);
        if all_entries_normal {
            let expected_scaled_inv = Transform::new(
                inv.m11 / extreme_s,
                inv.m12 / extreme_s,
                inv.m21 / extreme_s,
                inv.m22 / extreme_s,
                inv.m31,
                inv.m32,
            );
            for (got, exp) in scaled_inv
                .to_array()
                .into_iter()
                .zip(expected_scaled_inv.to_array())
            {
                assert!(
                    (got - exp).abs() <= 1e-11 * exp.abs().max(1e-300),
                    "extreme-scale inverse entry mismatch: got={got:e}, expected={exp:e}"
                );
            }
        }

        // outer_transformed_box soundness: every point in rect maps inside transformed box
        let rect = tc.draw(rect_in(BOUNDS, 0.0));
        assert_eq!(rect.transformed(&a), a.outer_transformed_box(&rect));
        let q = tc.draw(point_in(rect));
        let tbox = a.outer_transformed_box(&rect).inflate(1e-9, 1e-9);
        assert!(
            tbox.contains_inclusive(a.transform_point(q)),
            "transformed point {:?} outside outer_transformed_box {:?}",
            a.transform_point(q),
            tbox
        );

        // transform_vector equals linear difference of transform_point
        let v = q - p;
        let tv = a.transform_vector(v);
        let dp = a.transform_point(p + v) - a.transform_point(p);
        let v_scale = tv.length().max(dp.length()).max(1.0);
        assert!((tv - dp).length() <= 1e-10 * v_scale);
    }

    #[hegel::test]
    fn rotation_and_skew_geometric_laws(tc: TestCase) {
        use core::f64::consts::{FRAC_PI_2, TAU};

        use crate::geom::{
            primitives::{Angle, vector},
            test_generators::coord,
        };

        let a = Angle::radians(tc.draw(coord(-TAU, TAU)));
        let b = Angle::radians(tc.draw(coord(-TAU, TAU)));
        let ra = Transform::rotation(a);
        let rb = Transform::rotation(b);

        // Rotation: det == 1, R(a) * R(b) == R(a + b), R(a) * R(-a) == I
        assert!((ra.determinant() - 1.0).abs() <= 1e-12);
        assert!(approx_transform(
            ra.then(&rb),
            Transform::rotation(a + b),
            1e-12
        ));
        assert!(approx_transform(
            ra.then(&Transform::rotation(-a)),
            Transform::identity(),
            1e-12
        ));

        // Rotation preserves vector lengths and dot products
        let u = vector(tc.draw(coord(-100.0, 100.0)), tc.draw(coord(-100.0, 100.0)));
        let v = vector(tc.draw(coord(-100.0, 100.0)), tc.draw(coord(-100.0, 100.0)));
        let ru = ra.transform_vector(u);
        let rv = ra.transform_vector(v);
        let scale = u.square_length().max(v.square_length()).max(1.0);
        assert!((ru.length() - u.length()).abs() <= 1e-11 * u.length().max(1.0));
        assert!((ru.dot(rv) - u.dot(v)).abs() <= 1e-11 * scale);

        // Skew preserves area (det == 1), fixes its axis, and shears the orthogonal axis by tan(angle)
        let skew_angle = Angle::radians(tc.draw(coord(-FRAC_PI_2 + 0.1, FRAC_PI_2 - 0.1)));
        let sx = Transform::skew_x(skew_angle);
        let sy = Transform::skew_y(skew_angle);
        let tan_a = skew_angle.radians.tan();
        assert!((sx.determinant() - 1.0).abs() <= 1e-12);
        assert!((sy.determinant() - 1.0).abs() <= 1e-12);
        assert_eq!(sx.transform_vector(vector(u.x, 0.0)), vector(u.x, 0.0));
        assert_eq!(sy.transform_vector(vector(0.0, u.y)), vector(0.0, u.y));
        assert!(
            (sx.transform_vector(vector(0.0, u.y)) - vector(u.y * tan_a, u.y)).length()
                <= 1e-12 * (u.y.abs() * tan_a.abs()).max(1.0)
        );
        assert!(
            (sy.transform_vector(vector(u.x, 0.0)) - vector(u.x, u.x * tan_a)).length()
                <= 1e-12 * (u.x.abs() * tan_a.abs()).max(1.0)
        );
    }

    #[test]
    fn singular_transform_has_no_inverse() {
        assert_eq!(Transform::scale(0.0, 2.0).inverse(), None);
        assert_eq!(Transform::new(1.0, 2.0, 2.0, 4.0, 5.0, 6.0).inverse(), None);
        assert_eq!(
            Transform::new(1.0, 0.0, 0.0, 1.0, f64::NAN, 0.0).inverse(),
            None
        );
        assert_eq!(
            Transform::new(1.0, 0.0, 0.0, 1.0, 0.0, f64::INFINITY).inverse(),
            None
        );
    }
}
