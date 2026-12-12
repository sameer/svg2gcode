use core::ops::Range;

use crate::geom::{
    primitives::{Box2D, Point, Transform, Vector},
    traits::{BoundingBox, ParamCurve, Transformable},
};

/// An infinite 2D line defined by a point and a direction vector.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Line {
    pub point: Point,
    pub vector: Vector,
}

impl Line {
    /// Intersects two infinite lines; returns `None` if parallel or degenerate.
    pub fn intersection(&self, other: &Self) -> Option<Point> {
        let det = self.vector.cross(other.vector);
        if det.abs() <= 1e-14 * self.vector.length() * other.vector.length() {
            return None;
        }
        let t = (other.point - self.point).cross(other.vector) / det;
        Some(self.point + self.vector * t)
    }

    /// Signed perpendicular distance from this line to `pt` (positive on the left of `vector`).
    #[inline]
    pub fn signed_distance_to_point(&self, pt: Point) -> f64 {
        let len = self.vector.length();
        if len == 0.0 {
            return (pt - self.point).length();
        }
        self.vector.cross(pt - self.point) / len
    }

    /// Unsigned perpendicular distance from this line to `pt`.
    #[inline]
    pub fn distance_to_point(&self, pt: Point) -> f64 {
        self.signed_distance_to_point(pt).abs()
    }
}

/// A finite 2D line segment from `from` to `to`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineSegment {
    pub from: Point,
    pub to: Point,
}

impl LineSegment {
    #[inline]
    pub const fn to_vector(&self) -> Vector {
        Vector::new(self.to.x - self.from.x, self.to.y - self.from.y)
    }

    #[inline]
    pub const fn to_line(&self) -> Line {
        Line {
            point: self.from,
            vector: self.to_vector(),
        }
    }

    #[inline]
    pub const fn square_length(&self) -> f64 {
        self.to_vector().square_length()
    }

    #[inline]
    pub fn length(&self) -> f64 {
        self.to_vector().length()
    }

    /// Closest point on this finite segment to `pt`.
    pub fn closest_point(&self, pt: Point) -> Point {
        let v = self.to_vector();
        let len_sq = v.square_length();
        if len_sq == 0.0 {
            return self.from;
        }
        let t = ((pt - self.from).dot(v) / len_sq).clamp(0.0, 1.0);
        self.from + v * t
    }
}

impl ParamCurve for LineSegment {
    #[inline]
    fn sample(&self, t: f64) -> Point {
        self.from.lerp(self.to, t)
    }

    #[inline]
    fn derivative(&self, _t: f64) -> Vector {
        self.to_vector()
    }

    #[inline]
    fn split_range(&self, range: Range<f64>) -> Self {
        Self {
            from: self.sample(range.start),
            to: self.sample(range.end),
        }
    }

    #[inline]
    fn reversed(&self) -> Self {
        Self {
            from: self.to,
            to: self.from,
        }
    }
}

impl BoundingBox for LineSegment {
    #[inline]
    fn bounding_box(&self) -> Box2D {
        Box2D::new(self.from.min(self.to), self.from.max(self.to))
    }
}

impl Transformable for LineSegment {
    #[inline]
    fn transformed(&self, transform: &Transform) -> Self {
        Self {
            from: transform.transform_point(self.from),
            to: transform.transform_point(self.to),
        }
    }
}

impl From<LineSegment> for Line {
    #[inline]
    fn from(seg: LineSegment) -> Self {
        seg.to_line()
    }
}
