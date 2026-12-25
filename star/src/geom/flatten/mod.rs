//! Curve flattening into polylines and circular arcs.

mod arcs;

pub use self::arcs::{ArcOrLineSegment, FlattenWithArcs};
use crate::geom::{
    EVAL_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{Arc, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc},
    primitives::Point,
    traits::ParamCurve,
};

/// Flattens a 2D curve into a polyline (excluding the start point, ending at the end point)
/// whose Hausdorff distance from the true curve is at most `tolerance`.
///
/// <https://en.wikipedia.org/wiki/Hausdorff_distance>
pub trait Flatten {
    /// Returns polyline vertices approximating `self` within Hausdorff `tolerance`.
    #[must_use]
    fn flattened(&self, tolerance: f64) -> Vec<Point>;
}

impl Flatten for LineSegment {
    fn flattened(&self, _tolerance: f64) -> Vec<Point> {
        vec![self.to]
    }
}

fn finite_step_count(raw: f64) -> usize {
    if raw.is_finite() && raw >= 1.0 {
        raw.ceil() as usize
    } else {
        1
    }
}

/// Raph Levien's closed-form approximation to `∫_0^x (1 + 4u²)^(-1/4) du`.
#[inline]
fn approx_parabola_integral(x: f64) -> f64 {
    const D: f64 = 0.67;
    const D4: f64 = D * D * D * D;
    x / (1.0 - D + (D4 + 0.25 * x * x).sqrt().sqrt())
}

/// Inverse of [`approx_parabola_integral`].
#[inline]
fn approx_parabola_inv_integral(x: f64) -> f64 {
    const B: f64 = 0.39;
    x * (1.0 - B + (B * B + 0.25 * x * x).sqrt())
}

/// Exact Hausdorff distance from the scaled parabola `(S*x, S*x²)` on `[a, b]` to its chord,
/// or `f64::INFINITY` if the curve overhangs an endpoint of the finite chord.
#[inline]
fn parabola_chord_error(scale: f64, a: f64, b: f64) -> f64 {
    let sum = a + b;
    // Check that both endpoint tangents make acute angles with the chord so every point
    // projects onto the finite chord segment (can only fail when a and b have opposite signs).
    if a * b < 0.0 && (1.0 + 2.0 * a * sum < 0.0 || 1.0 + 2.0 * b * sum < 0.0) {
        return f64::INFINITY;
    }
    let dx = (b - a).abs();
    // Factor `dx` across both operands so large `|a|, |b|` cannot overflow `dx * dx`.
    (scale * dx) * (dx / (4.0 * 1.0_f64.hypot(sum)))
}

struct ParabolaFit<'a> {
    quad: &'a QuadraticBezierSegment,
    scale: f64,
    x0: f64,
    inv_dx: f64,
    tolerance: f64,
}

impl ParabolaFit<'_> {
    /// Emits certified parabola sample points for `(a, b]` into `out`, splitting only when the
    /// exact chord error exceeds `tolerance`. Termination is guaranteed in `f64` because an
    /// overhanging apex split (`a * b < 0`) occurs at most once, every subsequent bisection
    /// reduces error by 4×, and `a.min(b) < mid < a.max(b)` stops at 1 ULP.
    fn emit_certified_span(&self, a: f64, b: f64, out: &mut Vec<Point>) {
        let sum = a + b;
        let overhangs_apex =
            a * b < 0.0 && (1.0 + 2.0 * a * sum < 0.0 || 1.0 + 2.0 * b * sum < 0.0);
        let needs_split = if overhangs_apex {
            true
        } else {
            let err = parabola_chord_error(self.scale, a, b);
            err.is_finite() && err > self.tolerance
        };
        if needs_split {
            let mid = if overhangs_apex {
                0.0
            } else {
                f64::midpoint(a, b)
            };
            if a.min(b) < mid && mid < a.max(b) {
                self.emit_certified_span(a, mid, out);
                self.emit_certified_span(mid, b, out);
                return;
            }
        }
        let t = ((b - self.x0) * self.inv_dx).clamp(0.0, 1.0);
        out.push(self.quad.sample(t));
    }
}

/// Flattens `q` into `out` (excluding `q.from`, ending at `q.to`) using Raph Levien's
/// analytic parabola-integral flattening, certifying every chord against the exact parabola
/// Hausdorff error bound.
fn flatten_quad_into(q: &QuadraticBezierSegment, tolerance: f64, out: &mut Vec<Point>) {
    let d0 = q.ctrl - q.from;
    let d1 = q.to - q.ctrl;
    let d2 = d1 - d0;
    let d2_sq = d2.square_length();
    if tolerance <= 0.0 || !tolerance.is_finite() || d2_sq == 0.0 || !d2_sq.is_finite() {
        out.push(q.to);
        return;
    }

    let d2_len = d2_sq.sqrt();
    let coord_scale = q
        .from
        .x
        .abs()
        .max(q.from.y.abs())
        .max(q.ctrl.x.abs())
        .max(q.ctrl.y.abs())
        .max(q.to.x.abs())
        .max(q.to.y.abs());
    // Floor tolerance at `√ε * d2_len` (caps chord count at O(ε^-1/4)) and at
    // `16ε * coord_scale` (absorbs coordinate ULP quantization noise).
    let tol = tolerance
        .max(SQRT_EPSILON * d2_len)
        .max(EVAL_ROUNDOFF_EPSILON * coord_scale);
    let cross = d0.cross(d2);
    // Near-collinear foldback: perpendicular deviation is below roundoff, so avoid dividing
    // by tiny `cross` and emit the exact reversal apex if it lies inside (0, 1).
    if cross.abs() <= EVAL_ROUNDOFF_EPSILON * d0.length() * d2_len {
        let t_apex = -d0.dot(d2) / d2_sq;
        if t_apex > 0.0 && t_apex < 1.0 {
            out.push(q.sample(t_apex));
        }
        out.push(q.to);
        return;
    }
    let x0 = d0.dot(d2) / (2.0 * cross);
    let x2 = d1.dot(d2) / (2.0 * cross);
    // Scale relating physical coordinates to canonical parabola y = x^2: 4*(cross/d2_len)^2 / d2_len.
    let perp = 2.0 * (cross / d2_len);
    let scale = (perp * perp) / d2_len;
    let inv_dx = 1.0 / (x2 - x0);
    if !x0.is_finite() || !x2.is_finite() || !scale.is_finite() || !inv_dx.is_finite() {
        out.push(q.to);
        return;
    }

    let a0 = approx_parabola_integral(x0);
    let a2 = approx_parabola_integral(x2);
    let da = a2 - a0;
    let steps = finite_step_count(0.5 * da.abs() * (scale / tol).sqrt());

    let fit = ParabolaFit {
        quad: q,
        scale,
        x0,
        inv_dx,
        tolerance: tol,
    };
    let inv_steps = 1.0 / (steps as f64);
    let (x_min, x_max) = if x0 <= x2 { (x0, x2) } else { (x2, x0) };
    let mut prev_x = x0;
    for i in 1..steps {
        let u = a0 + da * (i as f64) * inv_steps;
        let x = approx_parabola_inv_integral(u).clamp(x_min, x_max);
        if (x - prev_x) * (x2 - x0) > 0.0 {
            fit.emit_certified_span(prev_x, x, out);
            prev_x = x;
        }
    }
    fit.emit_certified_span(prev_x, x2, out);
    if let Some(last) = out.last_mut() {
        *last = q.to;
    }
}

impl Flatten for QuadraticBezierSegment {
    /// Uses Raph Levien's analytic parabola-integral flattening for near-optimal non-uniform
    /// `t`-stepping within `tolerance`.
    fn flattened(&self, tolerance: f64) -> Vec<Point> {
        let mut points = Vec::new();
        flatten_quad_into(self, tolerance, &mut points);
        points
    }
}

impl Flatten for CubicBezierSegment {
    /// Lowers the cubic to optimal midpoint quadratics within `0.1 * tolerance` (exact bound
    /// `|p3 - 3*p2 + 3*p1 - p0| / (12 * sqrt(3) * k^3)`), then flattens each quadratic
    /// analytically within the remaining tolerance budget.
    fn flattened(&self, tolerance: f64) -> Vec<Point> {
        if tolerance <= 0.0 || !tolerance.is_finite() {
            return vec![self.to];
        }
        // Adjacent-difference form cancels common translation offsets before multiplying.
        let d0 = self.ctrl1 - self.from;
        let d1 = self.ctrl2 - self.ctrl1;
        let d2 = self.to - self.ctrl2;
        let cubic_err_vec = (d2 - d1) - (d1 - d0);
        let cubic_err = cubic_err_vec.length();
        if !cubic_err.is_finite() {
            return vec![self.to];
        }

        let extent = d0.length().max(d1.length()).max(d2.length());
        let coord_scale = self
            .from
            .x
            .abs()
            .max(self.from.y.abs())
            .max(self.ctrl1.x.abs())
            .max(self.ctrl1.y.abs())
            .max(self.ctrl2.x.abs())
            .max(self.ctrl2.y.abs())
            .max(self.to.x.abs())
            .max(self.to.y.abs());
        let tol = tolerance
            .max(SQRT_EPSILON * extent)
            .max(EVAL_ROUNDOFF_EPSILON * coord_scale);

        // Exact max deviation of a cubic from its midpoint quadratic is |D| / (12 * sqrt(3)).
        const INV_12_SQRT_3: f64 = 1.0 / (12.0 * 1.732_050_807_568_877_2);
        let base_quad_err = cubic_err * INV_12_SQRT_3;
        let quad_tol = 0.1 * tol;
        let num_quads = finite_step_count((base_quad_err / quad_tol).cbrt());
        // Reclaim all unused tolerance budget from `ceil(num_quads)` for quadratic flattening.
        let k = num_quads as f64;
        let actual_quad_err = base_quad_err / (k * k * k);
        let flat_tol = tol - actual_quad_err;

        let mut points = Vec::new();
        let inv_k = 1.0 / (num_quads as f64);
        for i in 0..num_quads {
            let t0 = (i as f64) * inv_k;
            let t1 = if i + 1 == num_quads {
                1.0
            } else {
                ((i + 1) as f64) * inv_k
            };
            let sub = if num_quads == 1 {
                *self
            } else {
                self.split_range(t0..t1)
            };
            // Midpoint quadratic interpolating sub(0), sub(0.5), sub(1).
            let ctrl = sub
                .from
                .lerp(sub.ctrl1, 1.5)
                .lerp(sub.to.lerp(sub.ctrl2, 1.5), 0.5);
            let q = QuadraticBezierSegment {
                from: sub.from,
                ctrl,
                to: sub.to,
            };
            flatten_quad_into(&q, flat_tol, &mut points);
        }
        // Ensure exact final endpoint without rounding drift from sub-cubic splitting.
        if let Some(last) = points.last_mut() {
            *last = self.to;
        }
        points
    }
}

/// Reduces an arc's `start_angle` and `sweep_angle` modulo `2π` (preserving a full `±2π` turn
/// for non-zero exact multiples of `2π`) so `start + sweep * t` never overflows and multi-turn
/// sweeps cannot cause unbounded splitting.
pub(super) fn normalize_arc_angles(arc: &Arc) -> Arc {
    use core::f64::consts::TAU;
    let start = if arc.start_angle.radians.abs() > TAU {
        arc.start_angle.radians % TAU
    } else {
        arc.start_angle.radians
    };
    let sweep = if arc.sweep_angle.radians.abs() <= TAU {
        arc.sweep_angle.radians
    } else {
        let rem = arc.sweep_angle.radians % TAU;
        if rem == 0.0 {
            TAU.copysign(arc.sweep_angle.radians)
        } else {
            rem
        }
    };
    Arc {
        start_angle: crate::geom::primitives::Angle::radians(start),
        sweep_angle: crate::geom::primitives::Angle::radians(sweep),
        ..*arc
    }
}

impl Flatten for Arc {
    /// Flattens the elliptical arc into uniform angular steps within `tolerance`.
    fn flattened(&self, tolerance: f64) -> Vec<Point> {
        let sweep = self.sweep_angle.radians;
        if sweep == 0.0 || !sweep.is_finite() || !self.start_angle.radians.is_finite() {
            return vec![self.to()];
        }
        let arc = normalize_arc_angles(self);
        let sweep = arc.sweep_angle.radians;
        let max_radius = arc.radii.x.abs().max(arc.radii.y.abs());
        let coord_scale = arc.center.x.abs().max(arc.center.y.abs()).max(max_radius);
        let tol = tolerance
            .max(SQRT_EPSILON * max_radius)
            .max(EVAL_ROUNDOFF_EPSILON * coord_scale);
        let steps = if tolerance > 0.0 && max_radius > 0.5 * tol && max_radius.is_finite() {
            // Chord error of a circle of radius R with step angle dθ is
            //   R * (1 - cos(dθ/2)) = 2 * R * sin²(dθ/4) <= tolerance
            //   => dθ <= 4 * asin(sqrt(tolerance / (2 * R)))
            // Half-angle form avoids catastrophic cancellation in `1 - tol/R` as `tol/R -> 0`,
            // and `0.5 * (tol / max_radius)` avoids `2.0 * max_radius` overflow near `f64::MAX`.
            let max_step = 4.0 * (0.5 * (tol / max_radius)).sqrt().clamp(0.0, 1.0).asin();
            if max_step > 0.0 {
                finite_step_count(sweep.abs() / max_step)
            } else {
                1
            }
        } else {
            1
        };

        let mut points = Vec::with_capacity(steps);
        let inv_steps = 1.0 / (steps as f64);
        for i in 1..steps {
            let t = (i as f64) * inv_steps;
            points.push(arc.sample(t));
        }
        points.push(arc.to());
        points
    }
}

impl Flatten for SvgArc {
    fn flattened(&self, tolerance: f64) -> Vec<Point> {
        if self.is_straight_line() {
            return vec![self.to];
        }
        let arc = self.to_arc();
        if arc.sweep_angle.radians == 0.0 || !arc.sweep_angle.radians.is_finite() {
            vec![self.to]
        } else {
            Flatten::flattened(&arc, tolerance)
        }
    }
}

#[cfg(test)]
pub(in crate::geom) mod tests {
    use hegel::TestCase;

    use super::Flatten;
    use crate::geom::{
        curves::LineSegment,
        primitives::{Box2D, Point},
        test_generators::{coord, cubic_bezier, quadratic_bezier, svg_arc},
        traits::ParamCurve,
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-100.0, -100.0), Point::new(100.0, 100.0));

    /// Exact point-to-curve distance via nearest reference chords + golden-section refinement.
    pub(super) fn point_to_curve_dist(
        curve: &impl ParamCurve,
        ref_pts: &[(f64, Point)],
        query: Point,
    ) -> f64 {
        let mut best_idx = 0usize;
        let mut best_sq = f64::INFINITY;
        for (idx, &[(..), (..)]) in ref_pts.array_windows::<2>().enumerate() {
            if let Some(&[(_, p0), (_, p1)]) = ref_pts.get(idx..idx + 2) {
                let seg = LineSegment { from: p0, to: p1 };
                let d_sq = (seg.closest_point(query) - query).square_length();
                if d_sq < best_sq {
                    best_sq = d_sq;
                    best_idx = idx;
                }
            }
        }
        const INV_PHI: f64 = 0.618_033_988_749_894_9;
        let mut min_sq = f64::INFINITY;
        let start = best_idx.saturating_sub(1);
        let end = (best_idx + 1).min(ref_pts.len().saturating_sub(2));
        for idx in start..=end {
            let Some(&[(mut lo, _), (mut hi, _)]) = ref_pts.get(idx..idx + 2) else {
                continue;
            };
            let mut left = hi - INV_PHI * (hi - lo);
            let mut right = lo + INV_PHI * (hi - lo);
            let mut f_left = (curve.sample(left) - query).square_length();
            let mut f_right = (curve.sample(right) - query).square_length();
            for _ in 0..40 {
                if f_left < f_right {
                    hi = right;
                    right = left;
                    f_right = f_left;
                    left = hi - INV_PHI * (hi - lo);
                    f_left = (curve.sample(left) - query).square_length();
                } else {
                    lo = left;
                    left = right;
                    f_left = f_right;
                    right = lo + INV_PHI * (hi - lo);
                    f_right = (curve.sample(right) - query).square_length();
                }
            }
            let mid_sq = (curve.sample(f64::midpoint(lo, hi)) - query).square_length();
            min_sq = min_sq.min(f_left).min(f_right).min(mid_sq);
        }
        min_sq.sqrt()
    }

    /// Two-sided Hausdorff distance between `curve` and the flattened polyline `pts`.
    pub(in crate::geom) fn max_polyline_deviation(curve: &impl ParamCurve, pts: &[Point]) -> f64 {
        const MIN_SAMPLES: usize = 200;
        const MAX_REVERSE_CHECKS: usize = 64;
        let ref_samples = pts.len().clamp(MIN_SAMPLES, 1000);
        let ref_pts: Vec<(f64, Point)> = (0..=ref_samples)
            .map(|step| {
                let t = step as f64 / ref_samples as f64;
                (t, curve.sample(t))
            })
            .collect();
        let from = curve.sample(0.0);

        // Forward direction: curve -> polyline.
        let mut max_dist = 0.0_f64;
        for &(_, p) in &ref_pts {
            let mut prev = from;
            let mut min_dist = f64::INFINITY;
            for &next in pts {
                let seg = LineSegment {
                    from: prev,
                    to: next,
                };
                min_dist = min_dist.min((seg.closest_point(p) - p).length());
                prev = next;
            }
            max_dist = max_dist.max(min_dist);
        }

        // Reverse direction: polyline -> curve (checks vertices and segment midpoints).
        let stride = (pts.len() / MAX_REVERSE_CHECKS).max(1);
        let mut prev = from;
        for (idx, &next) in pts.iter().enumerate() {
            if idx % stride == 0 {
                let mid = prev.lerp(next, 0.5);
                max_dist = max_dist
                    .max(point_to_curve_dist(curve, &ref_pts, next))
                    .max(point_to_curve_dist(curve, &ref_pts, mid));
            }
            prev = next;
        }
        max_dist
    }

    #[hegel::test]
    fn flattened_curves_stay_within_tolerance(tc: TestCase) {
        let tolerance = tc.draw(coord(1e-3, 1.0));

        let qbs = tc.draw(quadratic_bezier(BOUNDS));
        let q_pts = Flatten::flattened(&qbs, tolerance);
        tc.event_value("flatten/quad_pts", q_pts.len() as f64);
        assert_eq!(q_pts.last().copied(), Some(qbs.to));
        let q_err = max_polyline_deviation(&qbs, &q_pts);
        assert!(
            q_err <= tolerance + 1e-12,
            "quadratic flattened error {q_err} > tolerance {tolerance} for {qbs:?}"
        );

        let cbs = tc.draw(cubic_bezier(BOUNDS));
        let c_pts = Flatten::flattened(&cbs, tolerance);
        tc.event_value("flatten/cubic_pts", c_pts.len() as f64);
        assert_eq!(c_pts.last().copied(), Some(cbs.to));
        let c_err = max_polyline_deviation(&cbs, &c_pts);
        assert!(
            c_err <= tolerance + 1e-12,
            "cubic flattened error {c_err} > tolerance {tolerance} for {cbs:?}"
        );

        let line = tc.draw(crate::geom::test_generators::line_segment(BOUNDS));
        assert_eq!(Flatten::flattened(&line, tolerance), vec![line.to]);

        let svg_a = tc.draw(svg_arc(BOUNDS));
        let arc = svg_a.to_arc();
        let a_pts = Flatten::flattened(&arc, tolerance);
        assert_eq!(Flatten::flattened(&svg_a, tolerance), a_pts);
        tc.event_value("flatten/arc_pts", a_pts.len() as f64);
        assert_eq!(a_pts.last().copied(), Some(arc.to()));
        let a_err = max_polyline_deviation(&arc, &a_pts);
        assert!(
            a_err <= tolerance + 1e-12,
            "arc flattened error {a_err} > tolerance {tolerance} for {arc:?}"
        );
    }

    #[test]
    fn flatten_degenerate_svg_arc_returns_endpoint() {
        let straight = super::SvgArc {
            from: Point::new(1.0, 2.0),
            to: Point::new(5.0, 6.0),
            radii: crate::geom::primitives::vector(0.0, 4.0),
            x_rotation: crate::geom::primitives::Angle::zero(),
            flags: crate::geom::curves::ArcFlags::default(),
        };
        assert_eq!(Flatten::flattened(&straight, 0.01), vec![straight.to]);

        // Analytic curvature-adaptive flattening must emit strictly fewer segments than uniform
        // Wang stepping on an asymmetric parabola (guards `approx_parabola_{inv_,}integral`).
        let asymmetric = super::QuadraticBezierSegment {
            from: Point::new(0.0, 0.0),
            ctrl: Point::new(0.5, 0.0),
            to: Point::new(100.0, 100.0),
        };
        let pts = Flatten::flattened(&asymmetric, 1e-2);
        assert!(
            pts.len() < 40,
            "expected analytic flattening to beat Wang (~60 steps), got {}",
            pts.len()
        );
    }
}
