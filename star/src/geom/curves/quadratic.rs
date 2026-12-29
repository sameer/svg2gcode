use std::ops::Range;

use super::{CubicBezierSegment, LineSegment};
use crate::geom::{
    primitives::{Box2D, Point, Transform, Vector, point},
    traits::{BoundingBox, ParamCurve, Transformable},
};

/// A 2D quadratic Bézier curve segment `B(t) = (1-t)²·from + 2t(1-t)·ctrl + t²·to`.
///
/// <https://en.wikipedia.org/wiki/B%C3%A9zier_curve>
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct QuadraticBezierSegment {
    pub from: Point,
    pub ctrl: Point,
    pub to: Point,
}

impl QuadraticBezierSegment {
    fn x(&self, t: f64) -> f64 {
        let inv = 1.0 - t;
        inv * inv * self.from.x + 2.0 * inv * t * self.ctrl.x + t * t * self.to.x
    }

    fn y(&self, t: f64) -> f64 {
        let inv = 1.0 - t;
        inv * inv * self.from.y + 2.0 * inv * t * self.ctrl.y + t * t * self.to.y
    }

    /// Straight chord connecting `from` to `to`.
    #[must_use]
    pub const fn baseline(&self) -> LineSegment {
        LineSegment {
            from: self.from,
            to: self.to,
        }
    }

    /// Degree-elevates this quadratic Bézier to an exact equivalent cubic Bézier.
    #[must_use]
    pub fn to_cubic(&self) -> CubicBezierSegment {
        CubicBezierSegment {
            from: self.from,
            ctrl1: self.from + (self.ctrl - self.from) * (2.0 / 3.0),
            ctrl2: self.to + (self.ctrl - self.to) * (2.0 / 3.0),
            to: self.to,
        }
    }
}

impl ParamCurve for QuadraticBezierSegment {
    fn sample(&self, t: f64) -> Point {
        let inv = 1.0 - t;
        let a = inv * inv;
        let b = 2.0 * inv * t;
        let c = t * t;
        point(
            a * self.from.x + b * self.ctrl.x + c * self.to.x,
            a * self.from.y + b * self.ctrl.y + c * self.to.y,
        )
    }

    fn derivative(&self, t: f64) -> Vector {
        let inv = 1.0 - t;
        (self.ctrl - self.from) * (2.0 * inv) + (self.to - self.ctrl) * (2.0 * t)
    }

    /// Splits the curve at parameter `t` using de Casteljau's algorithm.
    ///
    /// <https://en.wikipedia.org/wiki/De_Casteljau%27s_algorithm>
    fn split(&self, t: f64) -> (Self, Self) {
        let ctrl1 = self.from.lerp(self.ctrl, t);
        let ctrl2 = self.ctrl.lerp(self.to, t);
        let mid = ctrl1.lerp(ctrl2, t);
        (
            Self {
                from: self.from,
                ctrl: ctrl1,
                to: mid,
            },
            Self {
                from: mid,
                ctrl: ctrl2,
                to: self.to,
            },
        )
    }

    fn split_range(&self, t_range: Range<f64>) -> Self {
        // Exact quadratic blossom evaluation `b(t0,t0), b(t0,t1), b(t1,t1)`:
        // pure convex combinations (no division, preserves convex-hull containment on tiny spans).
        let t0 = t_range.start;
        let t1 = t_range.end;

        let a0 = self.from.lerp(self.ctrl, t0);
        let a1 = self.ctrl.lerp(self.to, t0);
        let b0 = self.from.lerp(self.ctrl, t1);
        let b1 = self.ctrl.lerp(self.to, t1);

        Self {
            from: a0.lerp(a1, t0),
            ctrl: a0.lerp(a1, t1),
            to: b0.lerp(b1, t1),
        }
    }

    #[inline]
    fn reversed(&self) -> Self {
        Self {
            from: self.to,
            ctrl: self.ctrl,
            to: self.from,
        }
    }
}

impl BoundingBox for QuadraticBezierSegment {
    fn bounding_box(&self) -> Box2D {
        let mut min_x = self.from.x.min(self.to.x);
        let mut max_x = self.from.x.max(self.to.x);
        let mut min_y = self.from.y.min(self.to.y);
        let mut max_y = self.from.y.max(self.to.y);

        // Derivative in x: 2 * ((ctrl - from) + t * ((from - ctrl) + (to - ctrl))) = 0
        let denom_x = (self.from.x - self.ctrl.x) + (self.to.x - self.ctrl.x);
        if denom_x != 0.0 {
            let t = (self.from.x - self.ctrl.x) / denom_x;
            if t > 0.0 && t < 1.0 {
                let x = self.x(t);
                min_x = min_x.min(x);
                max_x = max_x.max(x);
            }
        }

        let denom_y = (self.from.y - self.ctrl.y) + (self.to.y - self.ctrl.y);
        if denom_y != 0.0 {
            let t = (self.from.y - self.ctrl.y) / denom_y;
            if t > 0.0 && t < 1.0 {
                let y = self.y(t);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }

        Box2D::new(point(min_x, min_y), point(max_x, max_y))
    }
}

impl Transformable for QuadraticBezierSegment {
    fn transformed(&self, transform: &Transform) -> Self {
        Self {
            from: transform.transform_point(self.from),
            ctrl: transform.transform_point(self.ctrl),
            to: transform.transform_point(self.to),
        }
    }
}

impl From<QuadraticBezierSegment> for CubicBezierSegment {
    #[inline]
    fn from(q: QuadraticBezierSegment) -> Self {
        q.to_cubic()
    }
}
