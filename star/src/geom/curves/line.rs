use core::ops::Range;

use crate::geom::{
    CROSS_ROUNDOFF_EPSILON,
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
        if det.abs() <= CROSS_ROUNDOFF_EPSILON * self.vector.length() * other.vector.length() {
            return None;
        }
        let t = (other.point - self.point).cross(other.vector) / det;
        Some(self.point + self.vector * t)
    }

    /// Signed perpendicular distance from this line to `pt` (positive on the left of `vector`),
    /// or the unsigned Euclidean distance to `self.point` when `vector` is zero.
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

    /// Closest point on this finite segment to `pt` (overflow- and underflow-safe).
    pub fn closest_point(&self, pt: Point) -> Point {
        let v = self.to_vector();
        let len_sq = v.square_length();
        let dot = (pt - self.from).dot(v);
        if len_sq > 0.0 && len_sq.is_finite() && dot.is_finite() {
            let t = (dot / len_sq).clamp(0.0, 1.0);
            return self.from + v * t;
        }
        let len = v.length();
        if len == 0.0 || !len.is_finite() {
            return self.from;
        }
        let dir = v / len;
        let proj = (pt - self.from).dot(dir).clamp(0.0, len);
        self.from + dir * proj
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

#[cfg(test)]
mod tests {
    use hegel::TestCase;

    use super::{Line, LineSegment};
    use crate::geom::{
        primitives::{Box2D, Point},
        test_generators::{coord, line_segment, point_in},
        traits::ParamCurve,
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-50.0, -50.0), Point::new(50.0, 50.0));

    #[hegel::test]
    fn line_intersection_and_signed_distance_laws(tc: TestCase) {
        let seg1: LineSegment = tc.draw(line_segment(BOUNDS));
        let seg2: LineSegment = tc.draw(line_segment(BOUNDS));
        let l1 = super::Line::from(seg1);
        let l2 = seg2.to_line();
        assert_eq!(l1, seg1.to_line());

        // Parallel line returns None
        let parallel = Line {
            point: l1.point + l1.vector.perp(),
            vector: l1.vector * tc.draw(coord(0.25, 4.0)),
        };
        assert_eq!(l1.intersection(&parallel), None);

        // Non-parallel intersection: symmetric, guaranteed Some for non-parallel, zero distance
        let sin_angle =
            l1.vector.cross(l2.vector).abs() / (l1.vector.length() * l2.vector.length());
        let i12 = l1.intersection(&l2);
        let i21 = l2.intersection(&l1);
        assert_eq!(i12.is_some(), i21.is_some());
        if sin_angle > 1e-4 {
            let p12 = i12.expect("non-parallel lines must intersect");
            let p21 = i21.expect("non-parallel lines must intersect");
            let scale = p12.x.abs().max(p12.y.abs()).max(1.0);
            assert!((p12 - p21).length() <= 1e-8 * scale / sin_angle);
            assert!(l1.distance_to_point(p12) <= 1e-8 * scale);
            assert!(l2.distance_to_point(p12) <= 1e-8 * scale);
        }

        // Signed distance laws
        let pt = tc.draw(point_in(BOUNDS));
        let d = l1.signed_distance_to_point(pt);
        assert!((d.abs() - l1.distance_to_point(pt)).abs() <= 1e-12);

        // Shifting along line direction leaves signed distance invariant
        let shift_along = tc.draw(coord(-50.0, 50.0));
        let d_along = l1.signed_distance_to_point(pt + l1.vector.normalize() * shift_along);
        assert!((d_along - d).abs() <= 1e-9 * (d.abs() + shift_along.abs() + 1.0));

        // Shifting along unit left-normal adds +offset to signed distance
        let shift_normal = tc.draw(coord(-50.0, 50.0));
        let unit_normal = l1.vector.normalize().perp();
        let d_normal = l1.signed_distance_to_point(pt + unit_normal * shift_normal);
        assert!(
            (d_normal - (d + shift_normal)).abs() <= 1e-9 * (d.abs() + shift_normal.abs() + 1.0)
        );

        // Reversing line direction negates signed distance
        let l1_rev = Line {
            point: l1.point,
            vector: -l1.vector,
        };
        assert!((l1_rev.signed_distance_to_point(pt) + d).abs() <= 1e-12 * d.abs().max(1.0));
    }

    #[hegel::test]
    fn line_segment_closest_point_optimality_and_orthogonality(tc: TestCase) {
        let base_seg: LineSegment = tc.draw(line_segment(BOUNDS));
        let base_pt = tc.draw(point_in(BOUNDS));
        let t = tc.draw(coord(0.0, 1.0));
        // Exercise normal, underflow (`1e-200`, `len_sq == 0`), and overflow (`1e200`, `len_sq == ∞`) regimes.
        let exp: f64 = match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(2),
        ) {
            0 => 0.0,
            1 => 200.0,
            _ => -200.0,
        };
        let mag = 10.0_f64.powf(exp);
        let seg = LineSegment {
            from: Point::new(base_seg.from.x * mag, base_seg.from.y * mag),
            to: Point::new(base_seg.to.x * mag, base_seg.to.y * mag),
        };
        let pt = Point::new(base_pt.x * mag, base_pt.y * mag);

        let closest = seg.closest_point(pt);
        assert!(closest.x.is_finite() && closest.y.is_finite());
        let dist_closest = (closest - pt).length();
        let seg_len = seg.length();
        let scale = seg_len.max(dist_closest).max(mag);

        // Optimality: closest is at least as close as any sampled point on the segment
        let sample = seg.sample(t);
        assert!(
            dist_closest <= (sample - pt).length() + 1e-10 * scale,
            "closest {closest:?} (dist={dist_closest}) farther than sample({t})={sample:?} (dist={})",
            (sample - pt).length()
        );

        // Orthogonality when strictly interior (using overflow/underflow-safe unit direction)
        let dir = seg.to_vector() / seg_len;
        let t_proj = (closest - seg.from).dot(dir) / seg_len;
        assert!((-1e-12..=1.0 + 1e-12).contains(&t_proj));
        if (1e-6..=1.0 - 1e-6).contains(&t_proj) {
            let dot = (pt - closest).dot(dir);
            assert!(
                dot.abs() <= 1e-9 * scale,
                "interior closest point not orthogonal: dot={dot}"
            );
        }

        // Idempotence on points already on the segment
        assert!((seg.closest_point(sample) - sample).length() <= 1e-10 * scale);
    }

    #[test]
    fn line_degenerate_contracts() {
        use crate::geom::primitives::{point, vector};

        let zero_dir = super::Line {
            point: point(3.0, 4.0),
            vector: vector(0.0, 0.0),
        };
        assert!((zero_dir.distance_to_point(point(6.0, 8.0)) - 5.0).abs() <= 1e-12);

        // Near-parallel threshold scales with |v1| * |v2|, not |v1| + |v2|.
        let l_base = super::Line {
            point: Point::zero(),
            vector: vector(100.0, 0.0),
        };
        let l_near = super::Line {
            point: point(0.0, 1.0),
            vector: vector(100.0, 1e-13),
        };
        assert_eq!(l_base.intersection(&l_near), None);
    }
}
