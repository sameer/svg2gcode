//! Parametric `(t, u)` intersections between 2D curve and line primitives.

mod arc;
mod bezier;

use bezier::BezierCurve;
use smallvec::{SmallVec, smallvec};

use crate::geom::{
    CROSS_ROUNDOFF_EPSILON, EPS_POW_2_3, PAIR_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc},
    primitives::Point,
    traits::{BoundingBox, ParamCurve},
};

/// Computes exact parametric `(t, u) ∈ [0, 1]²` intersections between `self` and `Rhs`.
///
/// # Edge cases
/// - Endpoint contacts (`t ∈ {0, 1}` or `u ∈ {0, 1}`) are reported uniformly across all curve
///   and line pairs.
/// - Overlapping collinear [`LineSegment`]×[`LineSegment`] pairs report the endpoints of their
///   shared interval.
/// - Identical, coincident, or collinear overlapping curved segments (where the implicit distance
///   polynomial vanishes identically) return no isolated intersections (`[]`).
pub trait Intersections<Rhs = Self> {
    /// Returns the tuple `(t, u)` of intersections with respect to `self` and `rhs`.
    fn intersections(&self, rhs: &Rhs) -> SmallVec<[(f64, f64); 3]>;

    /// Returns whether `self` and `rhs` have any intersection.
    #[inline]
    fn intersects(&self, rhs: &Rhs) -> bool {
        !self.intersections(rhs).is_empty()
    }
}

/// Clamps finite pairs to `[0, 1]` and deduplicates within `tol` in parameter space.
pub(super) fn clean_intersections_with_tol(
    pairs: impl IntoIterator<Item = (f64, f64)>,
    tol: f64,
) -> SmallVec<[(f64, f64); 3]> {
    let mut out: SmallVec<[(f64, f64); 3]> = SmallVec::new();
    for (t, u) in pairs {
        if !t.is_finite() || !u.is_finite() {
            continue;
        }
        let (t, u) = (t.clamp(0.0, 1.0), u.clamp(0.0, 1.0));
        if !out
            .iter()
            .any(|&(other_t, other_u)| (other_t - t).abs() < tol && (other_u - u).abs() < tol)
        {
            out.push((t, u));
        }
    }
    out
}

/// Clamps finite pairs to `[0, 1]` and deduplicates within `√ε` (double-root parameter resolution).
pub(super) fn clean_intersections(
    pairs: impl IntoIterator<Item = (f64, f64)>,
) -> SmallVec<[(f64, f64); 3]> {
    clean_intersections_with_tol(pairs, SQRT_EPSILON)
}

impl Intersections<LineSegment> for LineSegment {
    fn intersections(&self, rhs: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        let b1 = self.bounding_box();
        let b2 = rhs.bounding_box();
        let coord_scale = b1
            .min
            .x
            .abs()
            .max(b1.min.y.abs())
            .max(b1.max.x.abs())
            .max(b1.max.y.abs())
            .max(b2.min.x.abs())
            .max(b2.min.y.abs())
            .max(b2.max.x.abs())
            .max(b2.max.y.abs())
            .max(1.0);
        // Degenerate or overflowed
        let self_sq = self.square_length();
        let rhs_sq = rhs.square_length();
        if self_sq == 0.0 || rhs_sq == 0.0 || !self_sq.is_finite() || !rhs_sq.is_finite() {
            return smallvec![];
        }

        let self_len = self_sq.sqrt();
        let rhs_len = rhs_sq.sqrt();
        let snap_tol = PAIR_ROUNDOFF_EPSILON * coord_scale;
        if b1.intersects_with_margin(&b2, snap_tol) {
            let v1 = self.to_vector();
            let v2 = rhs.to_vector();
            let det = v1.cross(v2);
            // Directional noise in `v1, v2` is `O(ε · coord_scale)`, so `det = v1 × v2` has
            // roundoff `O(ε · coord_scale · (|v1| + |v2|))` in addition to `O(ε · |v1| · |v2|)`.
            let det_tol = CROSS_ROUNDOFF_EPSILON
                * (self_len * rhs_len).max(coord_scale * (self_len + rhs_len));
            if det.abs() > det_tol {
                let diff = rhs.from - self.from;
                let t = diff.cross(v2) / det;
                let u = diff.cross(v1) / det;
                let tc = t.clamp(0.0, 1.0);
                let uc = u.clamp(0.0, 1.0);
                if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
                    return smallvec![(tc, uc)];
                }
                if t.is_finite() && u.is_finite() {
                    if (self.sample(tc) - rhs.sample(uc)).length() <= snap_tol {
                        return smallvec![(tc, uc)];
                    }
                    // At grazing crossings (`sin θ << 1`), a 1-ULP shift slides the infinite-line
                    // root along the segment by `ULP / sin θ`; project the clamped endpoint onto
                    // the other segment so actual Euclidean distance `<= snap_tol` is tested.
                    if !(0.0..=1.0).contains(&u) {
                        let ep = rhs.sample(uc);
                        let t_ep = ((ep - self.from).dot(v1) / self_sq).clamp(0.0, 1.0);
                        if (self.sample(t_ep) - ep).length() <= snap_tol {
                            return smallvec![(t_ep, uc)];
                        }
                    }
                    if !(0.0..=1.0).contains(&t) {
                        let ep = self.sample(tc);
                        let u_ep = ((ep - rhs.from).dot(v2) / rhs_sq).clamp(0.0, 1.0);
                        if (ep - rhs.sample(u_ep)).length() <= snap_tol {
                            return smallvec![(tc, u_ep)];
                        }
                    }
                }
                return smallvec![];
            }
        }

        // Parallel: test the shorter segment's endpoints against the longer segment's line
        // (the longer line has the smaller directional roundoff `ε · coord_scale / |v|`).
        let dist_tol = (CROSS_ROUNDOFF_EPSILON * self_len.max(rhs_len)).max(snap_tol);
        let collinear = if self_len >= rhs_len {
            let line1 = self.to_line();
            line1.distance_to_point(rhs.from) <= dist_tol
                && line1.distance_to_point(rhs.to) <= dist_tol
        } else {
            let line2 = rhs.to_line();
            line2.distance_to_point(self.from) <= dist_tol
                && line2.distance_to_point(self.to) <= dist_tol
        };
        if !collinear {
            return smallvec![];
        }

        let param_on =
            |seg: &LineSegment, p: Point| (p - seg.from).dot(seg.to_vector()) / seg.square_length();

        let [t_from, t_to] = [rhs.from, rhs.to].map(|p| param_on(self, p));
        if !t_from.is_finite() || !t_to.is_finite() {
            return smallvec![];
        }
        let arr @ [t_min, t_max] = [t_from.min(t_to), t_from.max(t_to)];

        // Disjoint collinear
        if t_min > 1.0 + SQRT_EPSILON || t_max < -SQRT_EPSILON {
            return smallvec![];
        }
        let arr @ [t_low, t_high] = arr.map(|t| t.clamp(0., 1.));

        let [u_low, u_high] = arr.map(|t| param_on(rhs, self.sample(t)));
        if !u_low.is_finite() || !u_high.is_finite() {
            return smallvec![];
        }
        let [u_low, u_high] = [u_low.clamp(0.0, 1.0), u_high.clamp(0.0, 1.0)];

        if (t_high - t_low) * self_len <= SQRT_EPSILON * self_len.min(rhs_len) {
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
    coord_scale: f64,
    max_roots: usize,
    roots: impl IntoIterator<Item = f64>,
) -> SmallVec<[(f64, f64); 3]> {
    let line_vec = line_seg.to_vector();
    let line_len_sq = line_vec.square_length();
    let residual_tol = (EPS_POW_2_3 * world_extent).max(PAIR_ROUNDOFF_EPSILON * coord_scale);
    let residual_tol_sq = residual_tol * residual_tol;
    let endpoint_tol = PAIR_ROUNDOFF_EPSILON * coord_scale;
    let endpoint_tol_sq = endpoint_tol * endpoint_tol;
    let check_t = |t: f64, tol_sq: f64| -> Option<(f64, f64)> {
        if !(-SQRT_EPSILON..=1.0 + SQRT_EPSILON).contains(&t) {
            return None;
        }
        let tc = t.clamp(0.0, 1.0);
        let pt = curve.sample(tc);
        let u = (pt - line_seg.from).dot(line_vec) / line_len_sq;
        if !u.is_finite() {
            return None;
        }
        let uc = u.clamp(0.0, 1.0);
        let ep = line_seg.sample(uc);
        if (-SQRT_EPSILON..=1.0 + SQRT_EPSILON).contains(&u) && (pt - ep).square_length() <= tol_sq
        {
            return Some((tc, uc));
        }
        // When `pt` lies on the infinite line but `u` slightly overhangs `[0, 1]` at a grazing
        // crossing (`sin θ << 1`), ULP noise slides `pt` along the line by `ULP / sin θ`.
        // Take one tangent projection of the clamped line endpoint `ep` onto `curve` and accept
        // only if the true Euclidean distance `|curve(t_ep) - ep| <= tol`.
        if !(0.0..=1.0).contains(&u) && (pt - line_seg.sample(u)).square_length() <= tol_sq {
            let deriv = curve.derivative(tc);
            let deriv_sq = deriv.square_length();
            if deriv_sq > 0.0 {
                let t_ep = (tc + (ep - pt).dot(deriv) / deriv_sq).clamp(0.0, 1.0);
                if (curve.sample(t_ep) - ep).square_length() <= tol_sq {
                    return Some((t_ep, uc));
                }
            }
        }
        None
    };
    let mut hits = clean_intersections(
        roots
            .into_iter()
            .filter_map(|t| check_t(t, residual_tol_sq))
            .chain(
                [0.0, 1.0]
                    .into_iter()
                    .filter_map(|t| check_t(t, endpoint_tol_sq)),
            ),
    );
    // Bézout bound: a non-collinear degree-`max_roots` curve intersects a line at most
    // `max_roots` times; if an endpoint seed + solver root exceed this, keep the tightest.
    if hits.len() > max_roots {
        hits.sort_by(|&(t1, u1), &(t2, u2)| {
            let d1 = (curve.sample(t1) - line_seg.sample(u1)).square_length();
            let d2 = (curve.sample(t2) - line_seg.sample(u2)).square_length();
            d1.total_cmp(&d2)
        });
        hits.truncate(max_roots);
        hits.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    }
    hits
}

/// Shared `Quad × LineSegment` and `Cubic × LineSegment` intersection pipeline:
/// bounding-box early exit, collinear rejection, degree-2/degree-3 signed-distance solve,
/// and root projection/filtering.
fn intersect_bezier_line<C: BezierCurve>(
    curve: &C,
    line_seg: &LineSegment,
) -> SmallVec<[(f64, f64); 3]> {
    let b1 = curve.fast_bounds();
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
    if !b1.intersects_with_margin(&b2, PAIR_ROUNDOFF_EPSILON * coord_scale) {
        return smallvec![];
    }
    let line_vec = line_seg.to_vector();
    if line_vec.square_length() == 0.0 {
        return smallvec![];
    }
    let normal = line_vec.perp();
    let max_dist = curve
        .control_points()
        .iter()
        .map(|&p| (p - line_seg.from).dot(normal).abs())
        .fold(0.0_f64, f64::max);
    let union = b1.union(&b2);
    let extent = union.width().max(union.height());
    let collinear_tol =
        (EPS_POW_2_3 * extent).max(PAIR_ROUNDOFF_EPSILON * coord_scale) * line_vec.length();
    if max_dist <= collinear_tol {
        return smallvec![];
    }

    filter_line_segment_roots(
        curve,
        line_seg,
        extent,
        coord_scale,
        C::DEGREE,
        curve.solve_signed_distance(line_seg.from, normal),
    )
}

impl Intersections<LineSegment> for CubicBezierSegment {
    fn intersections(&self, line_seg: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        intersect_bezier_line(self, line_seg)
    }
}

impl Intersections<LineSegment> for QuadraticBezierSegment {
    fn intersections(&self, line_seg: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        intersect_bezier_line(self, line_seg)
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
    fn zoomed_slow_endpoint_cubic_collinear_quad_finds_endpoint_crossing() {
        let cubic = CubicBezierSegment {
            from: point(0.0, 0.0),
            ctrl1: point(0.0, 10_666.67),
            ctrl2: point(0.0, 16_000.0),
            to: point(-0.001, 16_000.001),
        };
        let crossing = cubic.to;
        let step = crate::geom::primitives::vector(0.036_64, 0.007_99);
        let quad = QuadraticBezierSegment {
            from: crossing + step,
            ctrl: crossing + step,
            to: crossing - step * 3.0,
        };
        let fwd = cubic.intersections(&quad);
        assert!(
            fwd.iter()
                .any(|&(t, u)| (t - 1.0).abs() <= 1e-6 && (u - 0.5).abs() <= 1e-6),
            "missed zoomed slow-endpoint crossing (1.0, 0.5): got {fwd:?}"
        );
        let rev = quad.intersections(&cubic);
        assert!(
            rev.iter()
                .any(|&(u, t)| (t - 1.0).abs() <= 1e-6 && (u - 0.5).abs() <= 1e-6),
            "missed reversed zoomed slow-endpoint crossing (0.5, 1.0): got {rev:?}"
        );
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
                cubic_bezier, line_segment, quadratic_bezier, straight_line_svg_arc, svg_arc,
            };

            match tc.draw(gs::integers::<u8>().min_value(0).max_value(4)) {
                0 => Self::Line(tc.draw(line_segment(bounds))),
                1 => Self::Quad(tc.draw(quadratic_bezier(bounds))),
                2 => Self::Cubic(tc.draw(cubic_bezier(bounds))),
                3 => Self::Arc(tc.draw(svg_arc(bounds))),
                _ => {
                    tc.event("arc/zero_radius_straight_line");
                    Self::Arc(tc.draw(straight_line_svg_arc(bounds)))
                }
            }
        }

        fn sample(&self, t: f64) -> Point {
            match self {
                Self::Line(c) => c.sample(t),
                Self::Quad(c) => c.sample(t),
                Self::Cubic(c) => c.sample(t),
                Self::Arc(c) if c.is_straight_line() => LineSegment {
                    from: c.from,
                    to: c.to,
                }
                .sample(t),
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
                Self::Arc(c) if c.is_straight_line() => LineSegment {
                    from: c.from,
                    to: c.to,
                }
                .derivative(t),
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
                Self::Arc(c) if c.is_straight_line() => {
                    let (a, b) = LineSegment {
                        from: c.from,
                        to: c.to,
                    }
                    .split(s);
                    (
                        Self::Arc(SvgArc {
                            from: a.from,
                            to: a.to,
                            ..*c
                        }),
                        Self::Arc(SvgArc {
                            from: b.from,
                            to: b.to,
                            ..*c
                        }),
                    )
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

    const BOUNDS: crate::geom::primitives::Box2D =
        crate::geom::primitives::Box2D::new(Point::new(-30.0, -30.0), Point::new(30.0, 30.0));

    fn is_transverse_interior(a: &TestCurve, b: &TestCurve, t: f64, u: f64) -> bool {
        if !(1e-3..=1.0 - 1e-3).contains(&t) || !(1e-3..=1.0 - 1e-3).contains(&u) {
            return false;
        }
        let d1 = a.derivative(t);
        let d2 = b.derivative(u);
        let l1 = d1.length();
        let l2 = d2.length();
        l1 >= 0.05 && l2 >= 0.05 && d1.cross(d2).abs() > 0.05 * l1 * l2
    }

    #[hegel::test]
    fn intersections_are_invariant_under_rigid_transform(tc: hegel::TestCase) {
        use core::f64::consts::TAU;

        use crate::geom::{
            primitives::{Angle, Transform, vector},
            test_generators::{affine_transform, coord},
        };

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
        for &(t, u) in &orig {
            if is_transverse_interior(&c1, &c2, t, u) {
                tc.event("isects/transverse_interior_checked");
                let expected_moved_pt = rigid.transform_point(c1.sample(t));
                assert!(
                    moved.iter().any(|&(mt, mu)| {
                        ((mt - t).abs() <= 1e-4 && (mu - u).abs() <= 1e-4)
                            || ((tc1.sample(mt) - expected_moved_pt).length() <= 1e-4
                                && (tc2.sample(mu) - expected_moved_pt).length() <= 1e-4)
                    }),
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
                let moved_pt = tc1.sample(t);
                assert!(
                    orig.iter().any(|&(ot, ou)| {
                        ((ot - t).abs() <= 1e-4 && (ou - u).abs() <= 1e-4)
                            || ((rigid.transform_point(c1.sample(ot)) - moved_pt).length() <= 1e-4
                                && (rigid.transform_point(c2.sample(ou)) - moved_pt).length()
                                    <= 1e-4)
                    }),
                    "rigid transform invented transverse crossing ({t}, {u}): orig={orig:?}, moved={moved:?}"
                );
            }
        }
    }

    #[hegel::test]
    fn planted_transverse_crossing_is_found_for_all_curve_pairs(tc: hegel::TestCase) {
        use core::f64::consts::PI;

        use crate::geom::{
            primitives::{Angle, Transform},
            test_generators::coord,
        };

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
                // Cap scale-up so micro-sweep arcs (`1e-11` rad) don't explode coordinates to
                // `1e11` where 1 ULP (`1.5e-5`) exceeds the test's `1e-4` parameter tolerance.
                let factor = (0.15 / speed).min(1e3);
                c = c.transformed(&Transform::scale(factor, factor));
            }
            (c, s)
        };

        let (raw_c1, raw_c2) = match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(9),
        ) {
            0 => {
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
                if tc.draw(
                    hegel::generators::integers::<u8>()
                        .min_value(0)
                        .max_value(3),
                ) == 0
                {
                    use core::f64::consts::TAU;

                    use crate::geom::{primitives::vector, traits::Transformable};

                    // Near-concentric equal circles offset by `d ∈ [1e-8, 1e-4] · r`: must find the
                    // crossing rather than falsely treating them as concentric.
                    tc.event("pair/Circle×Circle_near_concentric");
                    let r = tc.draw(coord(0.5, 15.0));
                    let offset = r * 10.0_f64.powf(tc.draw(coord(-8.0, -4.0)));
                    let rot = Angle::radians(tc.draw(coord(0.0, TAU)));
                    let center = tc.draw(crate::geom::test_generators::point_in(BOUNDS));
                    let xform = Transform::rotation(rot).then_translate(center - Point::zero());
                    let c1 = crate::geom::curves::Arc {
                        center: Point::zero(),
                        radii: vector(r, r),
                        start_angle: Angle::zero(),
                        sweep_angle: Angle::radians(PI),
                        x_rotation: Angle::zero(),
                    }
                    .to_svg_arc()
                    .transformed(&xform);
                    let c2 = crate::geom::curves::Arc {
                        center: Point::new(offset, 0.0),
                        radii: vector(r, r),
                        start_angle: Angle::zero(),
                        sweep_angle: Angle::radians(PI),
                        x_rotation: Angle::zero(),
                    }
                    .to_svg_arc()
                    .transformed(&xform);
                    let hits = c1.intersections(&c2);
                    assert_eq!(
                        hits.len(),
                        1,
                        "near-concentric equal circles (r={r}, offset={offset:e}) expected 1 hit, got {hits:?}"
                    );
                    return;
                }
                tc.event("pair/Circle×Circle");
                (mk_circle(&tc), mk_circle(&tc))
            }
            1 => {
                // Dedicated dual-eccentric (`100:1..1000:1 × 100:1..1000:1`) ellipse × ellipse
                // regime to stress-test `intersect_elliptical_arcs` Weierstrass conditioning.
                let mk_skinny_ellipse = |tc: &hegel::TestCase| -> TestCurve {
                    use core::f64::consts::{PI, TAU};

                    use crate::geom::{
                        curves::Arc,
                        primitives::vector,
                        test_generators::{MIN_LEN, point_in},
                    };

                    let rx = tc.draw(coord(2.0, 20.0));
                    let aspect = 10.0_f64.powf(tc.draw(coord(2.0, 3.0)));
                    let ry = rx / aspect;
                    let start = Angle::radians(tc.draw(coord(0.0, TAU)));
                    let sign = if tc.draw(hegel::generators::booleans()) {
                        1.0
                    } else {
                        -1.0
                    };
                    let sweep = Angle::radians(sign * tc.draw(coord(0.2, TAU - 0.2)));
                    let x_rotation = Angle::radians(tc.draw(coord(0.0, PI)));
                    let center = tc.draw(point_in(BOUNDS));
                    let mut arc = Arc {
                        center,
                        radii: vector(rx, ry),
                        start_angle: start,
                        sweep_angle: sweep,
                        x_rotation,
                    };
                    if (arc.to() - arc.from()).length() < MIN_LEN {
                        arc.sweep_angle = Angle::radians(sign * PI * 0.75);
                    }
                    TestCurve::Arc(arc.to_svg_arc())
                };
                tc.event("pair/SkinnyEllipse×SkinnyEllipse");
                (mk_skinny_ellipse(&tc), mk_skinny_ellipse(&tc))
            }
            _ => (TestCurve::draw(&tc, BOUNDS), TestCurve::draw(&tc, BOUNDS)),
        };
        // Mix interior crossings with exact start/end (`t0, u0 ∈ {0.0, 1.0}`) contacts.
        let draw_param = |tc: &hegel::TestCase, tag: &'static str| -> f64 {
            match tc.draw(
                hegel::generators::integers::<u8>()
                    .min_value(0)
                    .max_value(7),
            ) {
                0 => {
                    tc.event(tag);
                    0.0
                }
                1 => {
                    tc.event(tag);
                    1.0
                }
                _ => tc.draw(coord(0.05, 0.95)),
            }
        };
        let raw_t0 = draw_param(&tc, "crossing/endpoint_t0");
        let raw_u0 = draw_param(&tc, "crossing/endpoint_u0");
        // Occasionally shrink a normal-sized `c2` by 100:1..10,000:1 to stress extreme size-ratio
        // pairs (avoid shrinking an already micro-sweep `1e-9` arc below `f64` ULP resolution).
        let raw_c2 = if tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(4),
        ) == 0
            && (raw_c2.sample(1.0) - raw_c2.sample(0.0)).length() >= 1e-2
        {
            tc.event("crossing/extreme_size_ratio");
            let shrink = 10.0_f64.powf(tc.draw(coord(-4.0, -2.0)));
            raw_c2.transformed(&Transform::scale(shrink, shrink))
        } else {
            raw_c2
        };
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
        // Occasionally translate the entire pair far from the origin (`[-1e4, 1e4]`) so
        // `coord_scale / radius` ratios up to `~1e4` are exercised on interior and endpoint hits.
        let (c1, c2_planted) = if tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(3),
        ) == 0
        {
            tc.event("crossing/far_from_origin");
            let tx = tc.draw(coord(-1e4, 1e4));
            let ty = tc.draw(coord(-1e4, 1e4));
            let shift = Transform::translation(tx, ty);
            (c1.transformed(&shift), c2_planted.transformed(&shift))
        } else {
            (c1, c2_planted)
        };
        // If either curve is a near-semicircle or skinny SvgArc whose endpoint-parameterized
        // roundtrip drifted during placement/translation, shift the non-curved-arc curve (exact
        // to machine precision) so the planted intersection actually lies on both curves.
        let is_curved_arc = |c: &TestCurve| matches!(c, TestCurve::Arc(a) if !a.is_straight_line());
        let (c1, c2_planted, crossing_pt) = if is_curved_arc(&c1) && !is_curved_arc(&c2_planted) {
            let p1 = c1.sample(t0);
            let drift = p1 - c2_planted.sample(u0);
            let shifted_c2 = if drift.x != 0.0 || drift.y != 0.0 {
                c2_planted.transformed(&Transform::translation(drift.x, drift.y))
            } else {
                c2_planted
            };
            (c1, shifted_c2, p1)
        } else {
            let p2 = c2_planted.sample(u0);
            let drift = p2 - c1.sample(t0);
            let shifted_c1 = if drift.x != 0.0 || drift.y != 0.0 {
                c1.transformed(&Transform::translation(drift.x, drift.y))
            } else {
                c1
            };
            (shifted_c1, c2_planted, p2)
        };
        // When both curves are curved endpoint-parameterized SvgArcs and one sits on an SVG F.6.5
        // center-reconstruction singularity (near-semicircle `scale ≈ 1` or near-full `2π - δ`),
        // a 1-ULP translation can shift its center beyond `f64` endpoint quantization, pushing an
        // endpoint crossing strictly outside the other arc.
        let pair_scale = crossing_pt.x.abs().max(crossing_pt.y.abs()).max(1.0);
        let planted_gap = (c1.sample(t0) - c2_planted.sample(u0)).length();
        tc.assume(planted_gap <= 2.0 * f64::EPSILON * pair_scale);

        let isects = c1.intersections(&c2_planted);
        tc.event_value("planted/total_intersections", isects.len() as f64);
        assert!(
            isects.iter().any(|&(t, u)| {
                ((t - t0).abs() <= 1e-4 && (u - u0).abs() <= 1e-4)
                    || ((c1.sample(t) - crossing_pt).length() <= 1e-4
                        && (c2_planted.sample(u) - crossing_pt).length() <= 1e-4)
            }),
            "missed planted transverse crossing ({t0}, {u0}) at {crossing_pt:?} (c1(t0)={:?}, c2(u0)={:?}, gap={planted_gap:e}) between {c1:?} and {c2_planted:?}; got {isects:?}",
            c1.sample(t0),
            c2_planted.sample(u0),
        );
    }

    #[hegel::test]
    fn intersections_are_scale_invariant(tc: hegel::TestCase) {
        use crate::geom::{primitives::Transform, test_generators::coord};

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
            let box1 = Box2D::from_points(a0, [a1]);
            for &[(u0, b0), (u1, b1)] in pts2.array_windows::<2>() {
                let box2 = Box2D::from_points(b0, [b1]);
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

    #[hegel::test]
    fn coincident_curved_segments_return_no_intersections(tc: hegel::TestCase) {
        use crate::geom::test_generators::{coord, cubic_bezier, quadratic_bezier, svg_arc};

        let a = tc.draw(coord(0.05, 0.45));
        let b = tc.draw(coord(0.55, 0.95));

        match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(3),
        ) {
            0 => {
                tc.event("coincident/Quad");
                let q = tc.draw(quadratic_bezier(BOUNDS));
                assert!(q.intersections(&q).is_empty(), "Quad × self: {q:?}");
                assert!(
                    q.intersections(&q.reversed()).is_empty(),
                    "Quad × reversed: {q:?}"
                );
                assert!(
                    q.intersections(&q.split_range(a..b)).is_empty(),
                    "Quad × subcurve: {q:?}"
                );
            }
            1 => {
                tc.event("coincident/Cubic");
                let c = tc.draw(cubic_bezier(BOUNDS));
                assert!(c.intersections(&c).is_empty(), "Cubic × self: {c:?}");
                assert!(
                    c.intersections(&c.reversed()).is_empty(),
                    "Cubic × reversed: {c:?}"
                );
                assert!(
                    c.intersections(&c.split_range(a..b)).is_empty(),
                    "Cubic × subcurve: {c:?}"
                );
            }
            2 => {
                tc.event("coincident/DegreeElevatedQuad");
                // Exercises the near-quadratic (`c3 ≈ 0`) cubic intersection branch.
                let q = tc.draw(quadratic_bezier(BOUNDS));
                let c = q.to_cubic();
                assert!(
                    c.intersections(&c).is_empty(),
                    "Quad::to_cubic × self: {c:?}"
                );
                assert!(
                    c.intersections(&c.reversed()).is_empty(),
                    "Quad::to_cubic × reversed: {c:?}"
                );
                assert!(
                    c.intersections(&c.split_range(a..b)).is_empty(),
                    "Quad::to_cubic × subcurve: {c:?}"
                );
            }
            _ => {
                tc.event("coincident/SvgArc");
                let arc = tc.draw(svg_arc(BOUNDS));
                assert!(arc.intersections(&arc).is_empty(), "SvgArc × self: {arc:?}");
                assert!(
                    arc.intersections(&arc.reversed()).is_empty(),
                    "SvgArc × reversed: {arc:?}"
                );
                let parent = arc.to_arc();
                let sub = parent.split_range(a..b).to_svg_arc();
                // Near-semicircle or skinny-ellipse `SvgArc::to_arc()` roundtrip can drift
                // in center by more than `1e-13 * min_radius`, producing a distinct ellipse
                // in canonical space; only assert coincident sub-arcs when the canonical
                // center drift is below `1e-13`.
                let min_r = parent.radii.x.abs().min(parent.radii.y.abs());
                if min_r > 0.0 && (sub.to_arc().center - parent.center).length() <= 1e-13 * min_r {
                    assert!(
                        arc.intersections(&sub).is_empty(),
                        "SvgArc × subarc: {arc:?} vs {sub:?}"
                    );
                }
            }
        }
    }

    #[hegel::test]
    fn collinear_line_and_bezier_intersections_follow_contract(tc: hegel::TestCase) {
        use core::f64::consts::TAU;

        use crate::geom::{
            primitives::vector,
            test_generators::{coord, point_in},
        };

        // Mix origin-centered and far-from-origin (`[-1e4, 1e4]`) coordinates, plus short
        // segments (`~0.05..1.0`), so `coord_scale / |v|` ratios up to `~1e5` are exercised.
        let origin = if tc.draw(hegel::generators::booleans()) {
            tc.draw(point_in(BOUNDS))
        } else {
            tc.event("collinear/far_from_origin");
            let tx = tc.draw(coord(-1e4, 1e4));
            let ty = tc.draw(coord(-1e4, 1e4));
            Point::new(tx, ty)
        };
        let angle = tc.draw(coord(0.0, TAU));
        let (sin_a, cos_a) = angle.sin_cos();
        let dir = vector(cos_a, sin_a);
        let at = |s: f64| origin + dir * s;

        match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(2),
        ) {
            0 => {
                // Overlapping collinear LineSegment × LineSegment must report both endpoints of
                // the shared interval (never a single bogus noise point from `det` roundoff).
                tc.event("collinear/Line×Line_overlap");
                let step_max = if tc.draw(hegel::generators::booleans()) {
                    10.0
                } else {
                    0.2
                };
                let a0 = tc.draw(coord(-step_max, 0.0));
                let b0 = a0 + tc.draw(coord(0.05, step_max));
                let a1 = b0 + tc.draw(coord(0.05, step_max));
                let b1 = a1 + tc.draw(coord(0.05, step_max));
                let l1 = LineSegment {
                    from: at(a0),
                    to: at(a1),
                };
                let l2 = LineSegment {
                    from: at(b0),
                    to: at(b1),
                };
                let isects = l1.intersections(&l2);
                assert_eq!(
                    isects.len(),
                    2,
                    "collinear overlapping segments must report 2 interval endpoints: l1={l1:?}, l2={l2:?}, got={isects:?}"
                );
            }
            1 => {
                // Collinear QuadraticBezierSegment lying on a LineSegment must return `[]`.
                tc.event("collinear/Quad×Line");
                let s0 = tc.draw(coord(-20.0, 20.0));
                let s1 = tc.draw(coord(-20.0, 20.0));
                let s2 = s0 + tc.draw(coord(1.0, 20.0));
                let q = QuadraticBezierSegment {
                    from: at(s0),
                    ctrl: at(s1),
                    to: at(s2),
                };
                let seg = LineSegment {
                    from: at(s0.min(s1).min(s2) - 1.0),
                    to: at(s0.max(s1).max(s2) + 1.0),
                };
                let isects = q.intersections(&seg);
                assert!(
                    isects.is_empty(),
                    "collinear Quad × Line must return []: q={q:?}, seg={seg:?}, got={isects:?}"
                );
            }
            _ => {
                // Collinear CubicBezierSegment lying on a LineSegment must return `[]`.
                tc.event("collinear/Cubic×Line");
                let s0 = tc.draw(coord(-20.0, 20.0));
                let s1 = tc.draw(coord(-20.0, 20.0));
                let s2 = tc.draw(coord(-20.0, 20.0));
                let s3 = s0 + tc.draw(coord(1.0, 20.0));
                let c = CubicBezierSegment {
                    from: at(s0),
                    ctrl1: at(s1),
                    ctrl2: at(s2),
                    to: at(s3),
                };
                let seg = LineSegment {
                    from: at(s0.min(s1).min(s2).min(s3) - 1.0),
                    to: at(s0.max(s1).max(s2).max(s3) + 1.0),
                };
                let isects = c.intersections(&seg);
                assert!(
                    isects.is_empty(),
                    "collinear Cubic × Line must return []: c={c:?}, seg={seg:?}, got={isects:?}"
                );
            }
        }
    }

    #[hegel::test]
    fn planted_tangency_is_found_for_curve_pairs(tc: hegel::TestCase) {
        use core::f64::consts::{FRAC_PI_2, PI, TAU};

        use crate::geom::{
            curves::Arc,
            primitives::{Angle, Transform, point, vector},
            test_generators::{coord, point_in},
            traits::Transformable,
        };

        // Build exact canonical tangent pairs at the origin with horizontal tangent, then apply
        // a random rigid transform (rotation + translation).
        let origin = tc.draw(point_in(BOUNDS));
        let rot = Angle::radians(tc.draw(coord(0.0, TAU)));
        let rigid = Transform::rotation(rot).then_translate(origin - Point::zero());
        let expected = rigid.transform_point(Point::zero());

        let (c1, c2, scale) = match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(5),
        ) {
            // Line tangent to QuadraticBezier at its apex (t = 0.5)
            0 => {
                tc.event("tangency/Line×Quad");
                let w = tc.draw(coord(1.0, 15.0));
                let h = tc.draw(coord(1.0, 15.0));
                let l = LineSegment {
                    from: point(-w, 0.0),
                    to: point(w, 0.0),
                };
                // y(t) = 2h * (t - 0.5)^2 * 2 -> apex at (0, 0) when from=(-w, h), ctrl=(0, -h), to=(w, h)
                let q = QuadraticBezierSegment {
                    from: point(-w, h),
                    ctrl: point(0.0, -h),
                    to: point(w, h),
                };
                (
                    TestCurve::Line(l.transformed(&rigid)),
                    TestCurve::Quad(q.transformed(&rigid)),
                    w.max(h),
                )
            }
            // Line tangent to CubicBezier at t = 0.5
            1 => {
                tc.event("tangency/Line×Cubic");
                let w = tc.draw(coord(1.0, 15.0));
                let h = tc.draw(coord(1.0, 15.0));
                let l = LineSegment {
                    from: point(-w, 0.0),
                    to: point(w, 0.0),
                };
                // Symmetric arch with apex y(0.5) = (h - 3*(h/3))/8? Use from=(-w, h), ctrl1=(-w/3, -h/3), ctrl2=(w/3, -h/3), to=(w, h):
                // y(0.5) = (1/8)*h + (3/8)*(-h/3) + (3/8)*(-h/3) + (1/8)*h = 0, y'(0.5) = 0.
                let c = CubicBezierSegment {
                    from: point(-w, h),
                    ctrl1: point(-w / 3.0, -h / 3.0),
                    ctrl2: point(w / 3.0, -h / 3.0),
                    to: point(w, h),
                };
                (
                    TestCurve::Line(l.transformed(&rigid)),
                    TestCurve::Cubic(c.transformed(&rigid)),
                    w.max(h),
                )
            }
            // Opposite-curvature QuadraticBezier × QuadraticBezier tangent at (0, 0)
            2 => {
                tc.event("tangency/Quad×Quad");
                let w1 = tc.draw(coord(1.0, 15.0));
                let h1 = tc.draw(coord(1.0, 15.0));
                let w2 = tc.draw(coord(1.0, 15.0));
                let h2 = tc.draw(coord(1.0, 15.0));
                let q1 = QuadraticBezierSegment {
                    from: point(-w1, h1),
                    ctrl: point(0.0, -h1),
                    to: point(w1, h1),
                };
                let q2 = QuadraticBezierSegment {
                    from: point(-w2, -h2),
                    ctrl: point(0.0, h2),
                    to: point(w2, -h2),
                };
                (
                    TestCurve::Quad(q1.transformed(&rigid)),
                    TestCurve::Quad(q2.transformed(&rigid)),
                    w1.max(h1).max(w2).max(h2),
                )
            }
            // Opposite-curvature CubicBezier × CubicBezier tangent at (0, 0)
            3 => {
                tc.event("tangency/Cubic×Cubic");
                let w1 = tc.draw(coord(1.0, 15.0));
                let h1 = tc.draw(coord(1.0, 15.0));
                let w2 = tc.draw(coord(1.0, 15.0));
                let h2 = tc.draw(coord(1.0, 15.0));
                let c1 = CubicBezierSegment {
                    from: point(-w1, h1),
                    ctrl1: point(-w1 / 3.0, -h1 / 3.0),
                    ctrl2: point(w1 / 3.0, -h1 / 3.0),
                    to: point(w1, h1),
                };
                let c2 = CubicBezierSegment {
                    from: point(-w2, -h2),
                    ctrl1: point(-w2 / 3.0, h2 / 3.0),
                    ctrl2: point(w2 / 3.0, h2 / 3.0),
                    to: point(w2, -h2),
                };
                (
                    TestCurve::Cubic(c1.transformed(&rigid)),
                    TestCurve::Cubic(c2.transformed(&rigid)),
                    w1.max(h1).max(w2).max(h2),
                )
            }
            // Arc tangent to CubicBezier at (0, 0)
            4 => {
                tc.event("tangency/Arc×Cubic");
                let r = tc.draw(coord(1.0, 15.0));
                let w = tc.draw(coord(1.0, 15.0));
                let h = tc.draw(coord(1.0, 15.0));
                let arc = Arc {
                    center: point(0.0, r),
                    radii: vector(r, r),
                    start_angle: Angle::radians(-FRAC_PI_2 - 0.8),
                    sweep_angle: Angle::radians(1.6),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc();
                let c = CubicBezierSegment {
                    from: point(-w, -h),
                    ctrl1: point(-w / 3.0, h / 3.0),
                    ctrl2: point(w / 3.0, h / 3.0),
                    to: point(w, -h),
                };
                (
                    TestCurve::Arc(arc.transformed(&rigid)),
                    TestCurve::Cubic(c.transformed(&rigid)),
                    r.max(w).max(h),
                )
            }
            // Osculating (equal-curvature) Circle × Ellipse tangency at (0, 0):
            // ellipse with radii (a, b) centered at (0, b) has curvature b / a^2 at (0, 0),
            // matching a circle of radius R = a^2 / b centered at (0, R) — a 4-fold root!
            _ => {
                tc.event("tangency/Arc×Arc_osculating");
                let a = tc.draw(coord(2.0, 10.0));
                // Keep `b < a` so the ellipse and its osculating circle are distinct curves
                // (when `a == b` they are the exact same circle and intentionally return `[]`).
                let b = a * tc.draw(coord(0.3, 0.85));
                let r = (a * a) / b;
                let e = Arc {
                    center: point(0.0, b),
                    radii: vector(a, b),
                    start_angle: Angle::radians(-FRAC_PI_2 - 0.7),
                    sweep_angle: Angle::radians(1.4),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc();
                let circ = Arc {
                    center: point(0.0, r),
                    radii: vector(r, r),
                    start_angle: Angle::radians(-FRAC_PI_2 - 0.6),
                    sweep_angle: Angle::radians(1.2),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc();
                (
                    TestCurve::Arc(e.transformed(&rigid)),
                    TestCurve::Arc(circ.transformed(&rigid)),
                    a.max(b).max(r),
                )
            }
        };

        let _ = PI;
        let isects = c1.intersections(&c2);
        assert!(
            isects.iter().any(|&(t, u)| {
                (c1.sample(t) - expected).length() <= 1e-2 * scale
                    && (c2.sample(u) - expected).length() <= 1e-2 * scale
            }),
            "missed planted tangency at {expected:?} between {c1:?} and {c2:?}; got {isects:?}"
        );
    }
}
