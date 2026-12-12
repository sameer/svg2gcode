//! Parametric `(t, u)` intersections between 2D curve and line primitives.

mod arc;
mod cubic;

use smallvec::{SmallVec, smallvec};

use crate::geom::{
    curves::{
        CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc,
        roots::{solve_cubic, solve_quadratic},
    },
    primitives::Point,
    traits::{BoundingBox, ParamCurve},
};

/// Used to exclude intersection endpoints and dedupe intersections.
pub const PARAM_EPSILON: f64 = 1e-6;

/// Semi-arbitrary floating-point error margin.
pub(crate) const ROUNDOFF_EPSILON: f64 = 16.0 * f64::EPSILON;

pub trait Intersections<Rhs = Self> {
    /// Returns the tuple `(t, u)` of intersections with respect to `self` and `rhs`.
    fn intersections(&self, rhs: &Rhs) -> SmallVec<[(f64, f64); 3]>;

    /// Returns whether `self` and `rhs` have any intersection.
    #[inline]
    fn intersects(&self, rhs: &Rhs) -> bool {
        !self.intersections(rhs).is_empty()
    }
}

/// Clamps pairs to `[0, 1]` and deduplicates within [`PARAM_EPSILON`].
pub(super) fn clean_intersections(
    pairs: impl IntoIterator<Item = (f64, f64)>,
) -> SmallVec<[(f64, f64); 3]> {
    let mut out: SmallVec<[(f64, f64); 3]> = SmallVec::new();
    for (t, u) in pairs {
        let (t, u) = (t.clamp(0.0, 1.0), u.clamp(0.0, 1.0));
        if !out.iter().any(|&(other_t, other_u)| {
            (other_t - t).abs() < PARAM_EPSILON && (other_u - u).abs() < PARAM_EPSILON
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
        if self.square_length() <= f64::EPSILON || rhs.square_length() <= f64::EPSILON {
            return smallvec![];
        }

        // Parallel
        let line1 = self.to_line();
        let line2 = rhs.to_line();
        if !(line1.distance_to_point(rhs.from) <= PARAM_EPSILON
            && line1.distance_to_point(rhs.to) <= PARAM_EPSILON
            && line2.distance_to_point(self.from) <= PARAM_EPSILON
            && line2.distance_to_point(self.to) <= PARAM_EPSILON)
        {
            return smallvec![];
        }

        let param_on =
            |seg: &LineSegment, p: Point| (p - seg.from).dot(seg.to_vector()) / seg.square_length();

        let [t_from, t_to] = [rhs.from, rhs.to].map(|p| param_on(self, p));
        let arr @ [t_min, t_max] = [t_from.min(t_to), t_from.max(t_to)];

        // Disjoint collinear
        if t_min > 1.0 + PARAM_EPSILON || t_max < -PARAM_EPSILON {
            return smallvec![];
        }
        let arr @ [t_low, t_high] = arr.map(|t| t.clamp(0., 1.));

        let [u_low, u_high] = arr
            .map(|t| param_on(rhs, self.sample(t)))
            .map(|u| u.clamp(0.0, 1.0));

        if t_high - t_low <= PARAM_EPSILON {
            // Single shared
            smallvec![(t_low, u_low)]
        } else {
            // Overlapping collinear interval
            smallvec![(t_low, u_low), (t_high, u_high)]
        }
    }
}

impl Intersections<LineSegment> for CubicBezierSegment {
    fn intersections(&self, line_seg: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        if !self
            .fast_bounding_box()
            .intersects_with_margin(&line_seg.bounding_box(), ROUNDOFF_EPSILON)
        {
            return smallvec![];
        }
        let line_vec = line_seg.to_vector();
        let line_len_sq = line_vec.square_length();
        if line_len_sq == 0.0 {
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

        clean_intersections(
            solve_cubic(a, b, c, d0)
                .into_iter()
                .filter(|t| (0.0..=1.0).contains(t))
                .filter_map(|t| {
                    let u = (self.sample(t) - line_seg.from).dot(line_vec) / line_len_sq;
                    if (-PARAM_EPSILON..=1.0 + PARAM_EPSILON).contains(&u)
                        && (self.sample(t) - line_seg.sample(u.clamp(0.0, 1.0))).square_length()
                            <= PARAM_EPSILON * PARAM_EPSILON
                    {
                        Some((t, u))
                    } else {
                        None
                    }
                }),
        )
    }
}

impl Intersections<LineSegment> for QuadraticBezierSegment {
    fn intersections(&self, line_seg: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        if !self
            .bounding_box()
            .intersects_with_margin(&line_seg.bounding_box(), ROUNDOFF_EPSILON)
        {
            return smallvec![];
        }
        let line_vec = line_seg.to_vector();
        let line_len_sq = line_vec.square_length();
        if line_len_sq == 0.0 {
            return smallvec![];
        }
        let normal = line_vec.perp();
        let d0 = (self.from - line_seg.from).dot(normal);
        let d1 = (self.ctrl - line_seg.from).dot(normal);
        let d2 = (self.to - line_seg.from).dot(normal);
        // d(t) = (d0 - 2*d1 + d2)*t^2 + 2*(d1 - d0)*t + d0
        let a = d0 - 2.0 * d1 + d2;
        let b = 2.0 * (d1 - d0);

        clean_intersections(
            solve_quadratic(a, b, d0)
                .into_iter()
                .filter(|t| (0.0..=1.0).contains(t))
                .filter_map(|t| {
                    let u = (self.sample(t) - line_seg.from).dot(line_vec) / line_len_sq;
                    if (-PARAM_EPSILON..=1.0 + PARAM_EPSILON).contains(&u)
                        && (self.sample(t) - line_seg.sample(u.clamp(0.0, 1.0))).square_length()
                            <= PARAM_EPSILON * PARAM_EPSILON
                    {
                        Some((t, u))
                    } else {
                        None
                    }
                }),
        )
    }
}

impl Intersections<QuadraticBezierSegment> for CubicBezierSegment {
    fn intersections(&self, rhs: &QuadraticBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        self.intersections(&rhs.to_cubic())
    }
}

impl Intersections<CubicBezierSegment> for QuadraticBezierSegment {
    fn intersections(&self, rhs: &CubicBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        rhs.intersections(self)
            .into_iter()
            .map(|(t, u)| (u, t))
            .collect()
    }
}

impl Intersections<QuadraticBezierSegment> for QuadraticBezierSegment {
    fn intersections(&self, rhs: &QuadraticBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        self.to_cubic().intersections(rhs)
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
            assert!(
                dist <= PARAM_EPSILON,
                "false positive at ({t}, {u}): dist={dist}"
            );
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
    fn cubic_line_intersections_rejects_bogus_cardano_root() {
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
            assert!(
                dist <= PARAM_EPSILON,
                "bogus root at ({t}, {u}): dist={dist}"
            );
        }
    }

    #[test]
    fn cubic_line_intersections_polishes_cardano_cube_root_drift() {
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
}
