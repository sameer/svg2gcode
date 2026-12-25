//! Parametric `(t, u)` intersections between 2D curve and line primitives.

mod arc;
mod cubic;

use smallvec::{SmallVec, smallvec};

use crate::geom::{
    EPSILON_TWO_THIRDS, EVAL_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{
        CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc,
        roots::{solve_cubic, solve_quadratic},
    },
    primitives::Point,
    traits::{BoundingBox, ParamCurve},
};

/// Computes exact parametric `(t, u) ∈ [0, 1]²` intersections between `self` and `Rhs`.
pub trait Intersections<Rhs = Self> {
    /// Returns the tuple `(t, u)` of intersections with respect to `self` and `rhs`.
    fn intersections(&self, rhs: &Rhs) -> SmallVec<[(f64, f64); 3]>;

    /// Returns whether `self` and `rhs` have any intersection.
    #[inline]
    fn intersects(&self, rhs: &Rhs) -> bool {
        !self.intersections(rhs).is_empty()
    }
}

/// Clamps pairs to `[0, 1]` and deduplicates within `√ε` (double-root parameter resolution).
pub(super) fn clean_intersections(
    pairs: impl IntoIterator<Item = (f64, f64)>,
) -> SmallVec<[(f64, f64); 3]> {
    let mut out: SmallVec<[(f64, f64); 3]> = SmallVec::new();
    for (t, u) in pairs {
        let (t, u) = (t.clamp(0.0, 1.0), u.clamp(0.0, 1.0));
        if !out.iter().any(|&(other_t, other_u)| {
            (other_t - t).abs() < SQRT_EPSILON && (other_u - u).abs() < SQRT_EPSILON
        }) {
            out.push((t, u));
        }
    }
    out
}

impl Intersections<LineSegment> for LineSegment {
    fn intersections(&self, rhs: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        if self.bounding_box().intersects(&rhs.bounding_box()) {
            let v1 = self.to_vector();
            let v2 = rhs.to_vector();
            let det = v1.cross(v2);
            if det != 0.0 {
                let diff = rhs.from - self.from;
                let t = diff.cross(v2) / det;
                let u = diff.cross(v1) / det;
                if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
                    let t_end = t <= 0.0 || t >= 1.0;
                    let u_end = u <= 0.0 || u >= 1.0;
                    if !(t_end && u_end) {
                        return smallvec![(t, u)];
                    }
                }
            }
        }

        // Degenerate
        if self.square_length() == 0.0 || rhs.square_length() == 0.0 {
            return smallvec![];
        }

        // Parallel
        let line1 = self.to_line();
        let line2 = rhs.to_line();
        let dist_tol = EPSILON_TWO_THIRDS * self.square_length().max(rhs.square_length()).sqrt();
        if !(line1.distance_to_point(rhs.from) <= dist_tol
            && line1.distance_to_point(rhs.to) <= dist_tol
            && line2.distance_to_point(self.from) <= dist_tol
            && line2.distance_to_point(self.to) <= dist_tol)
        {
            return smallvec![];
        }

        let param_on =
            |seg: &LineSegment, p: Point| (p - seg.from).dot(seg.to_vector()) / seg.square_length();

        let [t_from, t_to] = [rhs.from, rhs.to].map(|p| param_on(self, p));
        let arr @ [t_min, t_max] = [t_from.min(t_to), t_from.max(t_to)];

        // Disjoint collinear
        if t_min > 1.0 + SQRT_EPSILON || t_max < -SQRT_EPSILON {
            return smallvec![];
        }
        let arr @ [t_low, t_high] = arr.map(|t| t.clamp(0., 1.));

        let [u_low, u_high] = arr
            .map(|t| param_on(rhs, self.sample(t)))
            .map(|u| u.clamp(0.0, 1.0));

        if t_high - t_low <= SQRT_EPSILON {
            // Single shared
            smallvec![(t_low, u_low)]
        } else {
            // Overlapping collinear interval
            smallvec![(t_low, u_low), (t_high, u_high)]
        }
    }
}

/// Projects candidate curve-line roots `t ∈ [0, 1]` onto `line_seg`, verifying segment bounds and residual.
fn filter_line_segment_roots(
    curve: &impl ParamCurve,
    line_seg: &LineSegment,
    world_extent: f64,
    roots: impl IntoIterator<Item = f64>,
) -> SmallVec<[(f64, f64); 3]> {
    let line_vec = line_seg.to_vector();
    let line_len_sq = line_vec.square_length();
    let residual_tol = EPSILON_TWO_THIRDS * world_extent;
    let residual_tol_sq = residual_tol * residual_tol;
    clean_intersections(
        roots
            .into_iter()
            .filter(|t| (0.0..=1.0).contains(t))
            .filter_map(|t| {
                let u = (curve.sample(t) - line_seg.from).dot(line_vec) / line_len_sq;
                if (-SQRT_EPSILON..=1.0 + SQRT_EPSILON).contains(&u)
                    && (curve.sample(t) - line_seg.sample(u.clamp(0.0, 1.0))).square_length()
                        <= residual_tol_sq
                {
                    Some((t, u))
                } else {
                    None
                }
            }),
    )
}

impl Intersections<LineSegment> for CubicBezierSegment {
    fn intersections(&self, line_seg: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        let b1 = self.fast_bounding_box();
        let b2 = line_seg.bounding_box();
        let coord_scale = b1
            .min
            .x
            .abs()
            .max(b1.max.x.abs())
            .max(b1.min.y.abs())
            .max(b1.max.y.abs())
            .max(b2.min.x.abs())
            .max(b2.max.x.abs())
            .max(b2.min.y.abs())
            .max(b2.max.y.abs());
        if !b1.intersects_with_margin(&b2, EVAL_ROUNDOFF_EPSILON * coord_scale) {
            return smallvec![];
        }
        let line_vec = line_seg.to_vector();
        if line_vec.square_length() == 0.0 {
            return smallvec![];
        }
        let normal = line_vec.perp();
        let d0 = (self.from - line_seg.from).dot(normal);
        let d1 = (self.ctrl1 - line_seg.from).dot(normal);
        let d2 = (self.ctrl2 - line_seg.from).dot(normal);
        let d3 = (self.to - line_seg.from).dot(normal);
        let a = -d0 + 3.0 * d1 - 3.0 * d2 + d3;
        let b = 3.0 * (d0 - 2.0 * d1 + d2);
        let c = 3.0 * (d1 - d0);

        let union = b1.union(&b2);
        let extent = union.width().max(union.height());
        filter_line_segment_roots(self, line_seg, extent, solve_cubic(a, b, c, d0))
    }
}

impl Intersections<LineSegment> for QuadraticBezierSegment {
    fn intersections(&self, line_seg: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        let b1 = self.bounding_box();
        let b2 = line_seg.bounding_box();
        let coord_scale = b1
            .min
            .x
            .abs()
            .max(b1.max.x.abs())
            .max(b1.min.y.abs())
            .max(b1.max.y.abs())
            .max(b2.min.x.abs())
            .max(b2.max.x.abs())
            .max(b2.min.y.abs())
            .max(b2.max.y.abs());
        if !b1.intersects_with_margin(&b2, EVAL_ROUNDOFF_EPSILON * coord_scale) {
            return smallvec![];
        }
        let line_vec = line_seg.to_vector();
        if line_vec.square_length() == 0.0 {
            return smallvec![];
        }
        let normal = line_vec.perp();
        let d0 = (self.from - line_seg.from).dot(normal);
        let d1 = (self.ctrl - line_seg.from).dot(normal);
        let d2 = (self.to - line_seg.from).dot(normal);
        // d(t) = (d0 - 2*d1 + d2)*t^2 + 2*(d1 - d0)*t + d0
        let a = d0 - 2.0 * d1 + d2;
        let b = 2.0 * (d1 - d0);

        let union = b1.union(&b2);
        let extent = union.width().max(union.height());
        filter_line_segment_roots(self, line_seg, extent, solve_quadratic(a, b, d0))
    }
}

impl Intersections<QuadraticBezierSegment> for CubicBezierSegment {
    fn intersections(&self, rhs: &QuadraticBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        cubic::quad_cubic_intersections(rhs, self)
            .into_iter()
            .map(|(u, t)| (t, u))
            .collect()
    }
}

impl Intersections<CubicBezierSegment> for QuadraticBezierSegment {
    fn intersections(&self, rhs: &CubicBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        cubic::quad_cubic_intersections(self, rhs)
    }
}

impl Intersections<QuadraticBezierSegment> for QuadraticBezierSegment {
    fn intersections(&self, rhs: &QuadraticBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        cubic::quad_quad_intersections(self, rhs)
    }
}

impl Intersections<SvgArc> for CubicBezierSegment {
    fn intersections(&self, svg_arc: &SvgArc) -> SmallVec<[(f64, f64); 3]> {
        svg_arc
            .intersections(self)
            .into_iter()
            .map(|(t, u)| (u, t))
            .collect()
    }
}

impl Intersections<QuadraticBezierSegment> for SvgArc {
    fn intersections(&self, qbs: &QuadraticBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        self.intersections(&qbs.to_cubic())
    }
}

impl Intersections<SvgArc> for QuadraticBezierSegment {
    fn intersections(&self, svg_arc: &SvgArc) -> SmallVec<[(f64, f64); 3]> {
        svg_arc
            .intersections(self)
            .into_iter()
            .map(|(t, u)| (u, t))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::primitives::point;

    #[test]
    fn cubic_intersections_rejects_near_miss_false_positive() {
        let quad = QuadraticBezierSegment {
            from: point(1.0, 0.0),
            ctrl: point(0.0, 1.0),
            to: point(-0.015_625, -2.775_557_561_562_891_4e-17),
        };
        let cubic = CubicBezierSegment {
            from: point(1.0, 0.0),
            ctrl1: point(0.0, -1.0),
            ctrl2: point(-1.0, 0.0),
            to: point(0.0, 0.0),
        };

        for (t, u) in quad.intersections(&cubic) {
            let dist = (quad.sample(t) - cubic.sample(u)).length();
            assert!(dist <= 1e-6, "false positive at ({t}, {u}): dist={dist}");
        }
    }

    #[test]
    fn near_closed_cubic_spike_is_symmetric() {
        let spike = CubicBezierSegment {
            from: point(0.0, -3.136_978_048_174_959e-11),
            ctrl1: point(0.0, 0.0),
            ctrl2: point(0.0, 35.0),
            to: point(5.595_022_794_059_641e-10, 0.0),
        };
        let other = CubicBezierSegment {
            from: point(-20.0, 0.0),
            ctrl1: point(0.0, 0.0),
            ctrl2: point(11.0, 0.0),
            to: point(0.0, 40.0),
        };
        let forward = spike.intersections(&other);
        let reverse = other.intersections(&spike);
        assert_eq!(forward.len(), 2, "forward={forward:?}");
        assert_eq!(reverse.len(), 2, "reverse={reverse:?}");
    }

    #[test]
    fn cubic_line_intersections_rejects_near_miss_root() {
        let line = LineSegment {
            from: point(0.0, 0.0),
            to: point(2.471_150_033_578_34e-5, 31.0),
        };
        let cubic = CubicBezierSegment {
            from: point(0.0, 0.0),
            ctrl1: point(13.290_301_503_907_045, 0.0),
            ctrl2: point(13.290_301_503_907_045, 2.0),
            to: point(0.0, -1.0),
        };
        for (t, u) in cubic.intersections(&line) {
            let dist = (cubic.sample(t) - line.sample(u)).length();
            assert!(dist <= 1e-6, "bogus root at ({t}, {u}): dist={dist}");
        }
    }

    #[test]
    fn cubic_line_intersections_exact_on_cusp_cubic() {
        let cubic = CubicBezierSegment {
            from: point(0.0, 0.0),
            ctrl1: point(49.0, 3.0),
            ctrl2: point(49.0, 0.0),
            to: point(49.0, 0.0),
        };
        let crossing = cubic.sample(0.25);
        let normal = cubic.derivative(0.25).normalize().perp();
        let line = LineSegment {
            from: crossing - normal,
            to: crossing + normal,
        };
        let isects = cubic.intersections(&line);
        let &[(t, u)] = isects.as_slice() else {
            panic!("expected 1 intersection, got {isects:?}");
        };
        assert!((t - 0.25).abs() < 1e-10, "t={t}");
        assert!((u - 0.5).abs() < 1e-10, "u={u}");
    }

    #[test]
    fn degenerate_zero_length_line_has_no_intersections() {
        let zero_line = LineSegment {
            from: point(1.0, 1.0),
            to: point(1.0, 1.0),
        };
        let line = LineSegment {
            from: point(0.0, 0.0),
            to: point(2.0, 2.0),
        };
        let quad = QuadraticBezierSegment {
            from: point(0.0, 0.0),
            ctrl: point(1.0, 2.0),
            to: point(2.0, 0.0),
        };
        let cubic = quad.to_cubic();
        assert!(!line.intersects(&zero_line));
        assert!(!quad.intersects(&zero_line));
        assert!(!cubic.intersects(&zero_line));
    }

    #[derive(Clone, Copy, Debug)]
    enum TestCurve {
        Line(LineSegment),
        Quad(QuadraticBezierSegment),
        Cubic(CubicBezierSegment),
        Arc(SvgArc),
    }

    impl TestCurve {
        fn draw(tc: &hegel::TestCase, bounds: crate::geom::primitives::Box2D) -> Self {
            use hegel::generators as gs;

            use crate::geom::test_generators::{
                cubic_bezier, line_segment, quadratic_bezier, svg_arc,
            };

            match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
                0 => Self::Line(tc.draw(line_segment(bounds))),
                1 => Self::Quad(tc.draw(quadratic_bezier(bounds))),
                2 => Self::Cubic(tc.draw(cubic_bezier(bounds))),
                _ => Self::Arc(tc.draw(svg_arc(bounds))),
            }
        }

        fn sample(&self, t: f64) -> Point {
            match self {
                Self::Line(c) => c.sample(t),
                Self::Quad(c) => c.sample(t),
                Self::Cubic(c) => c.sample(t),
                Self::Arc(c) => c.to_arc().sample(t),
            }
        }

        fn transformed(&self, t: &crate::geom::primitives::Transform) -> Self {
            use crate::geom::traits::Transformable;

            match self {
                Self::Line(c) => Self::Line(c.transformed(t)),
                Self::Quad(c) => Self::Quad(c.transformed(t)),
                Self::Cubic(c) => Self::Cubic(c.transformed(t)),
                Self::Arc(c) => Self::Arc(c.transformed(t)),
            }
        }

        fn derivative(&self, t: f64) -> crate::geom::primitives::Vector {
            match self {
                Self::Line(c) => c.derivative(t),
                Self::Quad(c) => c.derivative(t),
                Self::Cubic(c) => c.derivative(t),
                Self::Arc(c) => c.to_arc().derivative(t),
            }
        }

        fn bounding_box(&self) -> crate::geom::primitives::Box2D {
            match self {
                Self::Line(c) => c.bounding_box(),
                Self::Quad(c) => c.bounding_box(),
                Self::Cubic(c) => c.bounding_box(),
                Self::Arc(c) => c.bounding_box(),
            }
        }

        fn reversed(&self) -> Self {
            match self {
                Self::Line(c) => Self::Line(c.reversed()),
                Self::Quad(c) => Self::Quad(c.reversed()),
                Self::Cubic(c) => Self::Cubic(c.reversed()),
                Self::Arc(c) => Self::Arc(c.reversed()),
            }
        }

        fn split(&self, s: f64) -> (Self, Self) {
            match self {
                Self::Line(c) => {
                    let (a, b) = c.split(s);
                    (Self::Line(a), Self::Line(b))
                }
                Self::Quad(c) => {
                    let (a, b) = c.split(s);
                    (Self::Quad(a), Self::Quad(b))
                }
                Self::Cubic(c) => {
                    let (a, b) = c.split(s);
                    (Self::Cubic(a), Self::Cubic(b))
                }
                Self::Arc(c) => {
                    let (a, b) = c.to_arc().split(s);
                    (Self::Arc(a.to_svg_arc()), Self::Arc(b.to_svg_arc()))
                }
            }
        }

        const fn bezout_bound(&self, other: &Self) -> usize {
            let (a, b) = if self.kind_rank() <= other.kind_rank() {
                (self.kind_rank(), other.kind_rank())
            } else {
                (other.kind_rank(), self.kind_rank())
            };
            match (a, b) {
                (0, 0 | 1 | 3) => 2,
                (0, 2) => 3,
                (1, 1 | 3) | (3, 3) => 4,
                (1, 2) | (2, 3) => 6,
                _ => 9,
            }
        }

        const fn kind_rank(&self) -> u8 {
            match self {
                Self::Line(_) => 0,
                Self::Quad(_) => 1,
                Self::Cubic(_) => 2,
                Self::Arc(_) => 3,
            }
        }

        const fn pair_label(&self, other: &Self) -> &'static str {
            let (a, b) = if self.kind_rank() <= other.kind_rank() {
                (self.kind_rank(), other.kind_rank())
            } else {
                (other.kind_rank(), self.kind_rank())
            };
            match (a, b) {
                (0, 0) => "pair/Line×Line",
                (0, 1) => "pair/Line×Quad",
                (0, 2) => "pair/Line×Cubic",
                (0, 3) => "pair/Line×Arc",
                (1, 1) => "pair/Quad×Quad",
                (1, 2) => "pair/Quad×Cubic",
                (1, 3) => "pair/Quad×Arc",
                (2, 2) => "pair/Cubic×Cubic",
                (2, 3) => "pair/Cubic×Arc",
                _ => "pair/Arc×Arc",
            }
        }

        fn intersections(&self, other: &Self) -> SmallVec<[(f64, f64); 3]> {
            match (self, other) {
                (Self::Line(a), Self::Line(b)) => a.intersections(b),
                (Self::Line(a), Self::Quad(b)) => b
                    .intersections(a)
                    .into_iter()
                    .map(|(u, t)| (t, u))
                    .collect(),
                (Self::Line(a), Self::Cubic(b)) => b
                    .intersections(a)
                    .into_iter()
                    .map(|(u, t)| (t, u))
                    .collect(),
                (Self::Line(a), Self::Arc(b)) => b
                    .intersections(a)
                    .into_iter()
                    .map(|(u, t)| (t, u))
                    .collect(),
                (Self::Quad(a), Self::Line(b)) => a.intersections(b),
                (Self::Quad(a), Self::Quad(b)) => a.intersections(b),
                (Self::Quad(a), Self::Cubic(b)) => a.intersections(b),
                (Self::Quad(a), Self::Arc(b)) => a.intersections(b),
                (Self::Cubic(a), Self::Line(b)) => a.intersections(b),
                (Self::Cubic(a), Self::Quad(b)) => a.intersections(b),
                (Self::Cubic(a), Self::Cubic(b)) => a.intersections(b),
                (Self::Cubic(a), Self::Arc(b)) => a.intersections(b),
                (Self::Arc(a), Self::Line(b)) => a.intersections(b),
                (Self::Arc(a), Self::Quad(b)) => a.intersections(b),
                (Self::Arc(a), Self::Cubic(b)) => a.intersections(b),
                (Self::Arc(a), Self::Arc(b)) => a.intersections(b),
            }
        }
    }

    #[hegel::test]
    fn intersections_are_invariant_under_rigid_transform(tc: hegel::TestCase) {
        use core::f64::consts::TAU;

        use crate::geom::{
            primitives::{Angle, Box2D, Transform, vector},
            test_generators::{affine_transform, coord},
        };

        const BOUNDS: Box2D = Box2D::new(Point::new(-30.0, -30.0), Point::new(30.0, 30.0));

        let c1 = TestCurve::draw(&tc, BOUNDS);
        let c2 = TestCurve::draw(&tc, BOUNDS);
        tc.event(c1.pair_label(&c2));
        let angle = Angle::radians(tc.draw(coord(-TAU, TAU)));
        // Mix moderate and large coordinate offsets to stress ULP loss on translated small curves.
        let offset_bound = if tc.draw(hegel::generators::booleans()) {
            tc.event("offset/moderate");
            100.0
        } else {
            tc.event("offset/large_1e4");
            1e4
        };
        let tx = tc.draw(coord(-offset_bound, offset_bound));
        let ty = tc.draw(coord(-offset_bound, offset_bound));
        let rigid = Transform::rotation(angle).then_translate(vector(tx, ty));
        let aff = tc.draw(affine_transform(3.0, 50.0));
        let split_s = tc.draw(coord(0.1, 0.9));

        let orig = c1.intersections(&c2);
        if let (TestCurve::Line(l1), TestCurve::Line(l2)) = (c1, c2) {
            assert_eq!(l1.intersects(&l2), !orig.is_empty());
        }
        // 1. Bézout degree bound implication.
        assert!(
            orig.len() <= c1.bezout_bound(&c2),
            "intersections {} exceeded Bézout bound {} for {c1:?} × {c2:?}: {orig:?}",
            orig.len(),
            c1.bezout_bound(&c2)
        );
        // 2. Disjoint bounding boxes imply empty intersections.
        if !c1
            .bounding_box()
            .intersects_with_margin(&c2.bounding_box(), 1e-5)
        {
            tc.event("isects/disjoint_bbox");
            assert!(
                orig.is_empty(),
                "disjoint bboxes produced intersections {orig:?} for {c1:?} × {c2:?}"
            );
        }

        match orig.len() {
            0 => tc.event("isects/0"),
            1 => tc.event("isects/1"),
            2 => tc.event("isects/2"),
            _ => tc.event("isects/3+"),
        }
        tc.target_labelled(orig.len() as f64, "intersection_count");

        let tc1 = c1.transformed(&rigid);
        let tc2 = c2.transformed(&rigid);
        let moved = tc1.intersections(&tc2);
        let swapped = c2.intersections(&c1);
        let rev_c1 = c1.reversed().intersections(&c2);
        let (c1_left, c1_right) = c1.split(split_s);
        let left_isects = c1_left.intersections(&c2);
        let right_isects = c1_right.intersections(&c2);
        let ac1 = c1.transformed(&aff);
        let ac2 = c2.transformed(&aff);
        let aff_isects = ac1.intersections(&ac2);

        // Every well-conditioned interior transverse crossing must be preserved across
        // rigid transforms, symmetry, reversal, split locality, and general affine transforms.
        let is_transverse_interior = |a: &TestCurve, b: &TestCurve, t: f64, u: f64| -> bool {
            if !(1e-3..=1.0 - 1e-3).contains(&t) || !(1e-3..=1.0 - 1e-3).contains(&u) {
                return false;
            }
            let d1 = a.derivative(t);
            let d2 = b.derivative(u);
            let l1 = d1.length();
            let l2 = d2.length();
            l1 >= 0.05 && l2 >= 0.05 && d1.cross(d2).abs() > 0.05 * l1 * l2
        };

        for &(t, u) in &orig {
            if is_transverse_interior(&c1, &c2, t, u) {
                tc.event("isects/transverse_interior_checked");
                assert!(
                    moved
                        .iter()
                        .any(|&(mt, mu)| (mt - t).abs() <= 1e-4 && (mu - u).abs() <= 1e-4),
                    "rigid transform dropped transverse crossing ({t}, {u}): orig={orig:?}, moved={moved:?}"
                );
                assert!(
                    swapped
                        .iter()
                        .any(|&(su, st)| (st - t).abs() <= 1e-4 && (su - u).abs() <= 1e-4),
                    "symmetry dropped transverse crossing ({t}, {u}): orig={orig:?}, swapped={swapped:?}"
                );
                assert!(
                    rev_c1
                        .iter()
                        .any(|&(rt, ru)| (rt - (1.0 - t)).abs() <= 1e-4 && (ru - u).abs() <= 1e-4),
                    "reversal dropped transverse crossing ({t}, {u}): orig={orig:?}, rev={rev_c1:?}"
                );
                if t < split_s - 2e-3 {
                    let expected_t = t / split_s;
                    assert!(
                        left_isects.iter().any(|&(lt, lu)| {
                            (lt - expected_t).abs() <= 1e-3 && (lu - u).abs() <= 1e-3
                        }),
                        "split(left, s={split_s}) dropped crossing ({t}, {u}): left={left_isects:?}"
                    );
                } else if t > split_s + 2e-3 {
                    let expected_t = (t - split_s) / (1.0 - split_s);
                    assert!(
                        right_isects.iter().any(|&(rt, ru)| {
                            (rt - expected_t).abs() <= 1e-3 && (ru - u).abs() <= 1e-3
                        }),
                        "split(right, s={split_s}) dropped crossing ({t}, {u}): right={right_isects:?}"
                    );
                }
                // General affine transform may reparameterize SvgArc, so match by mapped world point.
                let expected_pt = aff.transform_point(c1.sample(t));
                let pt_scale = expected_pt.x.abs().max(expected_pt.y.abs()).max(1.0);
                assert!(
                    aff_isects.iter().any(|&(at, au)| {
                        (ac1.sample(at) - expected_pt).length() <= 1e-3 * pt_scale
                            && (ac2.sample(au) - expected_pt).length() <= 1e-3 * pt_scale
                    }),
                    "affine transform dropped crossing ({t}, {u}) -> {expected_pt:?}: aff={aff_isects:?}"
                );
            }
        }
        for &(t, u) in &moved {
            if is_transverse_interior(&tc1, &tc2, t, u) {
                assert!(
                    orig.iter()
                        .any(|&(ot, ou)| (ot - t).abs() <= 1e-4 && (ou - u).abs() <= 1e-4),
                    "rigid transform invented transverse crossing ({t}, {u}): orig={orig:?}, moved={moved:?}"
                );
            }
        }
    }

    #[hegel::test]
    fn planted_transverse_crossing_is_found_for_all_curve_pairs(tc: hegel::TestCase) {
        use core::f64::consts::PI;

        use crate::geom::{
            primitives::{Angle, Box2D, Transform},
            test_generators::coord,
        };

        const BOUNDS: Box2D = Box2D::new(Point::new(-30.0, -30.0), Point::new(30.0, 30.0));

        // Constructively ensure non-degenerate tangent speed at the crossing parameter:
        // if a curve has a cusp or tiny speed at the drawn parameter, try a fallback interior
        // parameter and scale up if needed.
        let ensure_speed = |mut c: TestCurve, mut s: f64| -> (TestCurve, f64) {
            if c.derivative(s).length() < 1e-6 {
                for cand in [0.5, 0.25, 0.75, 0.37, 0.63] {
                    if c.derivative(cand).length() >= 1e-6 {
                        s = cand;
                        break;
                    }
                }
            }
            let speed = c.derivative(s).length();
            if speed < 0.1 && speed > 0.0 {
                let factor = 0.15 / speed;
                c = c.transformed(&Transform::scale(factor, factor));
            }
            (c, s)
        };

        let (raw_c1, raw_c2) = if tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(9),
        ) == 0
        {
            // Dedicated circle × circle regime to ensure `intersect_circles` crossing paths are hit.
            let mk_circle = |tc: &hegel::TestCase| -> TestCurve {
                use core::f64::consts::{PI, TAU};

                use crate::geom::{
                    curves::Arc,
                    primitives::vector,
                    test_generators::{MIN_LEN, point_in},
                };

                let r = tc.draw(coord(0.5, 15.0));
                let start = Angle::radians(tc.draw(coord(0.0, TAU)));
                let sign = if tc.draw(hegel::generators::booleans()) {
                    1.0
                } else {
                    -1.0
                };
                let sweep = Angle::radians(sign * tc.draw(coord(0.2, TAU - 0.2)));
                let center = tc.draw(point_in(BOUNDS));
                let mut arc = Arc {
                    center,
                    radii: vector(r, r),
                    start_angle: start,
                    sweep_angle: sweep,
                    x_rotation: Angle::zero(),
                };
                if (arc.to() - arc.from()).length() < MIN_LEN {
                    arc.sweep_angle = Angle::radians(sign * PI);
                }
                TestCurve::Arc(arc.to_svg_arc())
            };
            tc.event("pair/Circle×Circle");
            (mk_circle(&tc), mk_circle(&tc))
        } else {
            (TestCurve::draw(&tc, BOUNDS), TestCurve::draw(&tc, BOUNDS))
        };
        let raw_t0 = tc.draw(coord(0.05, 0.95));
        let raw_u0 = tc.draw(coord(0.05, 0.95));
        let (c1, t0) = ensure_speed(raw_c1, raw_t0);
        let (c2, u0) = ensure_speed(raw_c2, raw_u0);

        tc.event(c1.pair_label(&c2));

        // Constructively rotate c2 around c2(u0) to hit a drawn transverse crossing angle,
        // mixing grazing-transverse (3.4°–10°) and general angles (10°–170°).
        let crossing_angle = if tc.draw(hegel::generators::booleans()) {
            tc.event("crossing/grazing_3_to_10deg");
            tc.draw(coord(0.06, 0.18))
        } else {
            let a = tc.draw(coord(0.18, PI - 0.18));
            if (a - core::f64::consts::FRAC_PI_2).abs() <= 0.18 {
                tc.event("crossing/near_orthogonal");
            } else {
                tc.event("crossing/oblique");
            }
            a
        };
        let flip = if tc.draw(hegel::generators::booleans()) {
            0.0
        } else {
            PI
        };
        tc.event_value("crossing_angle_deg", crossing_angle.to_degrees());

        let d1 = c1.derivative(t0);
        let d2 = c2.derivative(u0);
        let rot_rad = d1.y.atan2(d1.x) - d2.y.atan2(d2.x) + crossing_angle + flip;
        let p2 = c2.sample(u0);
        let crossing_pt = c1.sample(t0);
        let place_c2 = Transform::translation(-p2.x, -p2.y)
            .then_rotate(Angle::radians(rot_rad))
            .then_translate(crossing_pt - Point::zero());
        let c2_rotated = c2.transformed(&place_c2);
        let residual = crossing_pt - c2_rotated.sample(u0);
        let c2_planted = c2_rotated.transformed(&Transform::translation(residual.x, residual.y));
        // If `c2_planted` is a >1000:1 skinny SvgArc whose endpoint-parameterized roundtrip still
        // drifted slightly from `crossing_pt`, translate `c1` onto `c2_planted(u0)` instead.
        let drift = c2_planted.sample(u0) - crossing_pt;
        let (c1, crossing_pt) = if drift.length() > 1e-7 {
            let shifted = c1.transformed(&Transform::translation(drift.x, drift.y));
            (shifted, c2_planted.sample(u0))
        } else {
            (c1, crossing_pt)
        };

        let isects = c1.intersections(&c2_planted);
        tc.event_value("planted/total_intersections", isects.len() as f64);
        assert!(
            isects.iter().any(|&(t, u)| {
                ((t - t0).abs() <= 1e-4 && (u - u0).abs() <= 1e-4)
                    || ((c1.sample(t) - crossing_pt).length() <= 1e-4
                        && (c2_planted.sample(u) - crossing_pt).length() <= 1e-4)
            }),
            "missed planted transverse crossing ({t0}, {u0}) at {crossing_pt:?} (c2_planted(u0)={:?}, dist={}) between {c1:?} and {c2_planted:?}; got {isects:?}",
            c2_planted.sample(u0),
            (c2_planted.sample(u0) - crossing_pt).length()
        );
    }

    #[hegel::test]
    fn intersections_are_scale_invariant(tc: hegel::TestCase) {
        use crate::geom::{
            primitives::{Box2D, Transform},
            test_generators::coord,
        };

        const BOUNDS: Box2D = Box2D::new(Point::new(-30.0, -30.0), Point::new(30.0, 30.0));

        let exp = tc.draw(coord(-6.0, 6.0));
        let scale = 10.0_f64.powf(exp);
        if exp < -2.0 {
            tc.event("scale/micro");
        } else if exp > 2.0 {
            tc.event("scale/macro");
        } else {
            tc.event("scale/unit");
        }
        let scale_tf = Transform::scale(scale, scale);

        let c1 = TestCurve::draw(&tc, BOUNDS);
        let c2 = TestCurve::draw(&tc, BOUNDS);
        tc.event(c1.pair_label(&c2));

        let sc1 = c1.transformed(&scale_tf);
        let sc2 = c2.transformed(&scale_tf);

        let orig = c1.intersections(&c2);
        let scaled = sc1.intersections(&sc2);

        assert!(
            scaled.len() <= c1.bezout_bound(&c2),
            "scaled (s={scale:e}) intersections {} exceeded Bézout bound {} for {c1:?} × {c2:?}: {scaled:?}",
            scaled.len(),
            c1.bezout_bound(&c2)
        );

        let bbox = c1.bounding_box().union(&c2.bounding_box());
        let world_scale = bbox
            .min
            .x
            .abs()
            .max(bbox.min.y.abs())
            .max(bbox.max.x.abs())
            .max(bbox.max.y.abs())
            .max(1.0);

        for &(t, u) in &scaled {
            assert!(
                (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u),
                "scaled (s={scale:e}) intersection out of [0, 1]: ({t}, {u})"
            );
            let dist = (sc1.sample(t) - sc2.sample(u)).length();
            assert!(
                dist <= 1e-3 * scale * world_scale,
                "scaled (s={scale:e}) intersection ({t}, {u}) residual {dist:e} > {:e} for {c1:?} × {c2:?}",
                1e-3 * scale * world_scale
            );
        }

        let is_transverse_interior = |a: &TestCurve, b: &TestCurve, t: f64, u: f64| -> bool {
            if !(1e-3..=1.0 - 1e-3).contains(&t) || !(1e-3..=1.0 - 1e-3).contains(&u) {
                return false;
            }
            let d1 = a.derivative(t);
            let d2 = b.derivative(u);
            let l1 = d1.length();
            let l2 = d2.length();
            l1 >= 0.05 && l2 >= 0.05 && d1.cross(d2).abs() > 0.05 * l1 * l2
        };

        for &(t, u) in &orig {
            if is_transverse_interior(&c1, &c2, t, u) {
                tc.event("scale_isects/transverse_checked");
                assert!(
                    scaled
                        .iter()
                        .any(|&(st, su)| (st - t).abs() <= 1e-4 && (su - u).abs() <= 1e-4),
                    "scaling by {scale:e} dropped transverse crossing ({t}, {u}) for {c1:?} × {c2:?}: orig={orig:?}, scaled={scaled:?}"
                );
            }
        }
        for &(t, u) in &scaled {
            if is_transverse_interior(&c1, &c2, t, u) {
                assert!(
                    orig.iter()
                        .any(|&(ot, ou)| (ot - t).abs() <= 1e-4 && (ou - u).abs() <= 1e-4),
                    "scaling by {scale:e} introduced spurious transverse crossing ({t}, {u}) for {c1:?} × {c2:?}: orig={orig:?}, scaled={scaled:?}"
                );
            }
        }
    }

    /// Independent black-box completeness oracle: densely samples both curves on a uniform
    /// parameter grid, finds every polyline segment crossing, certifies it to `< 1e-10` via an
    /// independent 2D Newton polish using only `sample`/`derivative`, and asserts that the exact
    /// algebraic solver finds every single certified transverse crossing (catching dropped roots
    /// on multi-crossing pairs).
    #[hegel::test]
    fn dense_polyline_oracle_finds_all_transverse_crossings(tc: hegel::TestCase) {
        use crate::geom::primitives::Box2D;

        const BOUNDS: Box2D = Box2D::new(Point::new(-30.0, -30.0), Point::new(30.0, 30.0));
        const GRID: usize = 48;

        let c1 = TestCurve::draw(&tc, BOUNDS);
        let c2 = TestCurve::draw(&tc, BOUNDS);
        tc.event(c1.pair_label(&c2));

        // Coincident curves (identical or reversed) have infinitely many intersections;
        // `Intersections` intentionally returns `[]` for them.
        let same_fwd = [0.1, 0.37, 0.63, 0.9]
            .into_iter()
            .all(|t| (c1.sample(t) - c2.sample(t)).length() < 1e-9);
        let same_rev = [0.1, 0.37, 0.63, 0.9]
            .into_iter()
            .all(|t| (c1.sample(t) - c2.sample(1.0 - t)).length() < 1e-9);
        if same_fwd || same_rev {
            return;
        }

        let actual = c1.intersections(&c2);
        let pts1: Vec<(f64, Point)> = (0..=GRID)
            .map(|i| {
                let t = i as f64 / GRID as f64;
                (t, c1.sample(t))
            })
            .collect();
        let pts2: Vec<(f64, Point)> = (0..=GRID)
            .map(|j| {
                let u = j as f64 / GRID as f64;
                (u, c2.sample(u))
            })
            .collect();

        let mut certified_count = 0usize;
        for &[(t0, a0), (t1, a1)] in pts1.array_windows::<2>() {
            let box1 = Box2D::from_points([a0, a1]);
            for &[(u0, b0), (u1, b1)] in pts2.array_windows::<2>() {
                let box2 = Box2D::from_points([b0, b1]);
                if !box1.intersects(&box2) {
                    continue;
                }
                let d1 = a1 - a0;
                let d2 = b1 - b0;
                let denom = d1.cross(d2);
                if denom.abs() <= 1e-12 * d1.length() * d2.length() {
                    continue;
                }
                let diff = b0 - a0;
                let alpha = diff.cross(d2) / denom;
                let beta = diff.cross(d1) / denom;
                if !(0.0..=1.0).contains(&alpha) || !(0.0..=1.0).contains(&beta) {
                    continue;
                }

                // Independently polish (t, u) with 2D Newton using only curve sample + derivative.
                let mut t = t0 + alpha * (t1 - t0);
                let mut u = u0 + beta * (u1 - u0);
                for _ in 0..12 {
                    let f = c1.sample(t) - c2.sample(u);
                    if f.square_length() < 1e-24 {
                        break;
                    }
                    let j1 = c1.derivative(t);
                    let j2 = -c2.derivative(u);
                    let det = j1.cross(j2);
                    if det.abs() < 1e-18 {
                        break;
                    }
                    let dt = -f.cross(j2) / det;
                    let du = -j1.cross(f) / det;
                    t += dt;
                    u += du;
                    if !t.is_finite()
                        || !u.is_finite()
                        || t < -0.1
                        || t > 1.1
                        || u < -0.1
                        || u > 1.1
                    {
                        break;
                    }
                }

                if !(1e-4..=1.0 - 1e-4).contains(&t) || !(1e-4..=1.0 - 1e-4).contains(&u) {
                    continue;
                }
                let residual = (c1.sample(t) - c2.sample(u)).length();
                if residual >= 1e-10 {
                    continue;
                }
                let v1 = c1.derivative(t);
                let v2 = c2.derivative(u);
                let l1 = v1.length();
                let l2 = v2.length();
                if l1 < 1e-3 || l2 < 1e-3 || v1.cross(v2).abs() <= 1e-3 * l1 * l2 {
                    continue;
                }

                certified_count += 1;
                assert!(
                    actual
                        .iter()
                        .any(|&(at, au)| (at - t).abs() <= 1e-3 && (au - u).abs() <= 1e-3),
                    "exact solver missed certified transverse crossing ({t}, {u}) (residual={residual:e}) for {c1:?} × {c2:?}; actual={actual:?}"
                );
            }
        }
        if certified_count >= 2 {
            tc.event("oracle/multi_crossing");
        }
    }
}
