use super::{
    box2d::Box2D,
    vec::{Angle, Point, Vector, diff_of_products},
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

    #[inline]
    pub fn rotation(angle: Angle) -> Self {
        let (sin, cos) = angle.sin_cos();
        Self::new(cos, sin, -sin, cos, 0.0, 0.0)
    }

    #[inline]
    pub fn skew_x(angle: Angle) -> Self {
        Self::new(1.0, 0.0, angle.radians.tan(), 1.0, 0.0, 0.0)
    }

    #[inline]
    pub fn skew_y(angle: Angle) -> Self {
        Self::new(1.0, angle.radians.tan(), 0.0, 1.0, 0.0, 0.0)
    }

    /// Returns the transform applying `self` followed by `other`.
    #[inline]
    pub const fn then(&self, other: &Self) -> Self {
        Self {
            m11: self.m11 * other.m11 + self.m12 * other.m21,
            m12: self.m11 * other.m12 + self.m12 * other.m22,
            m21: self.m21 * other.m11 + self.m22 * other.m21,
            m22: self.m21 * other.m12 + self.m22 * other.m22,
            m31: self.m31 * other.m11 + self.m32 * other.m21 + other.m31,
            m32: self.m31 * other.m12 + self.m32 * other.m22 + other.m32,
        }
    }

    #[inline]
    pub const fn pre_translate(&self, offset: Vector) -> Self {
        Self::translation(offset.x, offset.y).then(self)
    }

    #[inline]
    pub const fn then_translate(&self, offset: Vector) -> Self {
        self.then(&Self::translation(offset.x, offset.y))
    }

    #[inline]
    pub fn then_rotate(&self, angle: Angle) -> Self {
        self.then(&Self::rotation(angle))
    }

    #[inline]
    pub const fn then_scale(&self, sx: f64, sy: f64) -> Self {
        self.then(&Self::scale(sx, sy))
    }

    #[inline]
    pub fn determinant(&self) -> f64 {
        diff_of_products(self.m11, self.m22, self.m12, self.m21)
    }

    pub fn inverse(&self) -> Option<Self> {
        let det = self.determinant();
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let inv_det = 1.0 / det;
        Some(Self {
            m11: self.m22 * inv_det,
            m12: -self.m12 * inv_det,
            m21: -self.m21 * inv_det,
            m22: self.m11 * inv_det,
            m31: (self.m21 * self.m32 - self.m22 * self.m31) * inv_det,
            m32: (self.m12 * self.m31 - self.m11 * self.m32) * inv_det,
        })
    }

    #[inline]
    pub const fn transform_point(&self, pt: Point) -> Point {
        Point {
            x: pt.x * self.m11 + pt.y * self.m21 + self.m31,
            y: pt.x * self.m12 + pt.y * self.m22 + self.m32,
        }
    }

    #[inline]
    pub const fn transform_vector(&self, v: Vector) -> Vector {
        Vector {
            x: v.x * self.m11 + v.y * self.m21,
            y: v.x * self.m12 + v.y * self.m22,
        }
    }

    /// Returns the axis-aligned bounding box enclosing the four transformed corners of `bbox`.
    #[inline]
    pub const fn outer_transformed_box(&self, bbox: &Box2D) -> Box2D {
        let p0 = self.transform_point(bbox.min);
        let p1 = self.transform_point(Point::new(bbox.max.x, bbox.min.y));
        let p2 = self.transform_point(Point::new(bbox.min.x, bbox.max.y));
        let p3 = self.transform_point(bbox.max);
        Box2D::new(
            p0.min(p1).min(p2).min(p3),
            p0.max(p1).max(p2).max(p3),
        )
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
