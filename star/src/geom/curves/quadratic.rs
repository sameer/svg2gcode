use std::ops::Range;

use super::CubicBezierSegment;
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
    /// Conservative axis-aligned bounding box of the control polygon.
    pub const fn control_polygon_bounds(&self) -> Box2D {
        let min_x = self.from.x.min(self.ctrl.x).min(self.to.x);
        let max_x = self.from.x.max(self.ctrl.x).max(self.to.x);
        let min_y = self.from.y.min(self.ctrl.y).min(self.to.y);
        let max_y = self.from.y.max(self.ctrl.y).max(self.to.y);
        Box2D::new(point(min_x, min_y), point(max_x, max_y))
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
    #[inline]
    fn start(&self) -> Point {
        self.from
    }

    #[inline]
    fn end(&self) -> Point {
        self.to
    }

    fn sample(&self, t: f64) -> Point {
        // De Casteljau via P0811 monotonic `lerp`: guarantees exact endpoint interpolation
        // and convex-hull containment even far from the origin.
        self.from
            .lerp(self.ctrl, t)
            .lerp(self.ctrl.lerp(self.to, t), t)
    }

    fn derivative(&self, t: f64) -> Vector {
        let d0 = self.ctrl - self.from;
        let d1 = self.to - self.ctrl;
        d0.lerp(d1, t) * 2.0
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
                let x = self.sample(t).x;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
            }
        }

        let denom_y = (self.from.y - self.ctrl.y) + (self.to.y - self.ctrl.y);
        if denom_y != 0.0 {
            let t = (self.from.y - self.ctrl.y) / denom_y;
            if t > 0.0 && t < 1.0 {
                let y = self.sample(t).y;
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }

        Box2D::new(point(min_x, min_y), point(max_x, max_y))
    }

    #[inline]
    fn fast_bounding_box(&self) -> Box2D {
        self.control_polygon_bounds()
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
