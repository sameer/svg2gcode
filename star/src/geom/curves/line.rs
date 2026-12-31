use core::ops::Range;

use crate::geom::{
    CROSS_ROUNDOFF_EPSILON, NORMAL_SQUARE_FLOOR,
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
    /// Anchors from whichever line's reference point is closer to the intersection (avoiding
    /// large-step cancellation) and breaks distance ties symmetrically via midpoint.
    pub fn intersection(&self, other: &Self) -> Option<Point> {
        let len1 = self.vector.length();
        let len2 = other.vector.length();
        if len1 == 0.0 || len2 == 0.0 || !len1.is_finite() || !len2.is_finite() {
            return None;
        }
        let det = self.vector.cross(other.vector);
        let len_prod = len1 * len2;
        let diff = other.point - self.point;
        let fast_t_u = if det.is_finite() && len_prod >= NORMAL_SQUARE_FLOOR && len_prod.is_finite()
        {
            if det.abs() <= CROSS_ROUNDOFF_EPSILON * len_prod {
                return None;
            }
            let t = diff.cross(other.vector) / det;
            let u = diff.cross(self.vector) / det;
            (t.is_finite() && u.is_finite()).then_some((t, u))
        } else {
            None
        };

        let eval = |origin: Point, dir: Vector, step: f64| {
            Point::new(dir.x.mul_add(step, origin.x), dir.y.mul_add(step, origin.y))
        };
        let pt = if let Some((t, u)) = fast_t_u {
            match (t.abs() * len1).total_cmp(&(u.abs() * len2)) {
                core::cmp::Ordering::Less => eval(self.point, self.vector, t),
                core::cmp::Ordering::Greater => eval(other.point, other.vector, u),
                core::cmp::Ordering::Equal => {
                    let p1 = eval(self.point, self.vector, t);
                    let p2 = eval(other.point, other.vector, u);
                    Point::new(f64::midpoint(p1.x, p2.x), f64::midpoint(p1.y, p2.y))
                }
            }
        } else {
            let v1 = self.vector.normalize();
            let v2 = other.vector.normalize();
            let unit_det = v1.cross(v2);
            if !unit_det.is_finite() || unit_det.abs() <= CROSS_ROUNDOFF_EPSILON {
                return None;
            }
            let d1 = diff.cross(v2) / unit_det;
            let d2 = diff.cross(v1) / unit_det;
            if !d1.is_finite() || !d2.is_finite() {
                return None;
            }
            match d1.abs().total_cmp(&d2.abs()) {
                core::cmp::Ordering::Less => eval(self.point, v1, d1),
                core::cmp::Ordering::Greater => eval(other.point, v2, d2),
                core::cmp::Ordering::Equal => {
                    let p1 = eval(self.point, v1, d1);
                    let p2 = eval(other.point, v2, d2);
                    Point::new(f64::midpoint(p1.x, p2.x), f64::midpoint(p1.y, p2.y))
                }
            }
        };
        (pt.x.is_finite() && pt.y.is_finite()).then_some(pt)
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

    /// Closest point on this finite segment to `pt` (overflow-, underflow-, and
    /// cancellation-safe, anchoring symmetrically at `self.from` or `self.to`).
    pub fn closest_point(&self, pt: Point) -> Point {
        let v = self.to_vector();
        let len_sq = v.square_length();
        let d_from = pt - self.from;
        let d_to = pt - self.to;
        let dot_from = d_from.dot(v);
        let dot_to = d_to.dot(v);
        if len_sq >= NORMAL_SQUARE_FLOOR
            && len_sq.is_finite()
            && dot_from.is_finite()
            && dot_to.is_finite()
        {
            if dot_from <= 0.0 {
                return self.from;
            }
            if dot_to >= 0.0 {
                return self.to;
            }
            return if dot_from <= -dot_to {
                let t = dot_from / len_sq;
                Point::new(v.x.mul_add(t, self.from.x), v.y.mul_add(t, self.from.y))
            } else {
                let s = dot_to / len_sq;
                Point::new(v.x.mul_add(s, self.to.x), v.y.mul_add(s, self.to.y))
            };
        }
        let len = v.length();
        if len == 0.0 || !len.is_finite() {
            return self.from;
        }
        let dir = v.normalize();
        let p_from = d_from.dot(dir);
        let p_to = d_to.dot(dir);
        if p_from <= 0.0 {
            return self.from;
        }
        if p_to >= 0.0 {
            return self.to;
        }
        if p_from <= -p_to {
            Point::new(
                dir.x.mul_add(p_from, self.from.x),
                dir.y.mul_add(p_from, self.from.y),
            )
        } else {
            Point::new(
                dir.x.mul_add(p_to, self.to.x),
                dir.y.mul_add(p_to, self.to.y),
            )
        }
    }
}

impl ParamCurve for LineSegment {
    #[inline]
    fn start(&self) -> Point {
        self.from
    }

    #[inline]
    fn end(&self) -> Point {
        self.to
    }

    #[inline]
    fn baseline(&self) -> Self {
        *self
    }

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

            // Anchoring at the closer line avoids large-step cancellation when one line's
            // reference point is shifted far along its direction (`1e8 * unit_dir`).
            let l1_far = Line {
                point: l1.point + l1.vector.normalize() * 1e8,
                vector: l1.vector,
            };
            let p_far = l1_far
                .intersection(&l2)
                .expect("shifted non-parallel lines must intersect");
            assert!(
                (p_far - p12).length() <= 1e-6 * scale / sin_angle,
                "far-anchor Line::intersection drift: far={p_far:?}, orig={p12:?}"
            );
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

        // Idempotence on points already on the segment & reversal symmetry
        assert!((seg.closest_point(sample) - sample).length() <= 1e-10 * scale);
        assert!((seg.reversed().closest_point(pt) - closest).length() <= 1e-13 * scale);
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
