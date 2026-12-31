//! Curve flattening into polylines and circular arcs.

mod arcs;

#[cfg(test)]
pub(in crate::geom) use self::arcs::tests::approx_max_deviation_with_ts;
pub use self::arcs::{ArcOrLineSegment, FlattenWithArcs};
use crate::geom::{
    CROSS_ROUNDOFF_EPSILON, PAIR_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{Arc, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc},
    primitives::{Point, diff_of_products, sum_of_products},
    traits::ParamCurve,
};

/// Flattens a 2D curve into a polyline (excluding the start point, ending at the end point)
/// whose Hausdorff distance from the true curve is at most the effective tolerance
/// `max(tolerance, √ε · extent, 8ε · coord_scale)` (the IEEE-754 conditioning floor).
/// Non-positive or non-finite tolerances fall back to the direct chord (`[to]`).
///
/// <https://en.wikipedia.org/wiki/Hausdorff_distance>
pub trait Flatten {
    /// Returns polyline vertices approximating `self` within Hausdorff `tolerance`.
    #[must_use]
    fn flattened(&self, tolerance: f64) -> Vec<Point> {
        let mut out = Vec::new();
        self.flatten_into(tolerance, &mut out);
        out
    }

    /// Appends polyline vertices approximating `self` within Hausdorff `tolerance` into `out`.
    fn flatten_into(&self, tolerance: f64, out: &mut Vec<Point>);
}

impl Flatten for LineSegment {
    fn flatten_into(&self, _tolerance: f64, out: &mut Vec<Point>) {
        out.push(self.to);
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to finite [1.0, u32::MAX] after ceil()"
)]
fn finite_step_count(raw: f64) -> u32 {
    if raw.is_finite() && raw >= 1.0 {
        raw.ceil().min(f64::from(u32::MAX)) as u32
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

/// Exact Hausdorff distance from the scaled parabola `(S*x, S*x²)` on a non-overhanging
/// span `[a, b]` to its chord (caller checks `overhangs_apex` first).
#[inline]
fn parabola_chord_error(scale: f64, a: f64, b: f64) -> f64 {
    let sum = a + b;
    let dx = (b - a).abs();
    // Factor `dx` across both operands so large `|a|, |b|` cannot overflow `dx * dx`.
    (scale * dx) * (dx / (4.0 * 1.0_f64.hypot(sum)))
}

struct ParabolaFit<'a> {
    qbs: &'a QuadraticBezierSegment,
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
        out.push(self.qbs.sample(t));
    }
}

impl Flatten for QuadraticBezierSegment {
    /// Flattens `self` into `out` (excluding `self.from`, ending at `self.to`) using Raph
    /// Levien's analytic parabola-integral flattening, certifying every chord against the exact
    /// parabola Hausdorff error bound.
    fn flatten_into(&self, tolerance: f64, out: &mut Vec<Point>) {
        let d0 = self.ctrl - self.from;
        let d1 = self.to - self.ctrl;
        let d2 = d1 - d0;
        let d2_len = d2.length();
        if tolerance <= 0.0 || !tolerance.is_finite() || d2_len == 0.0 || !d2_len.is_finite() {
            out.push(self.to);
            return;
        }

        let coord_scale = self
            .from
            .max_abs()
            .max(self.ctrl.max_abs())
            .max(self.to.max_abs());
        // Floor tolerance at `√ε * d2_len` (caps chord count at O(ε^-1/4)) and at
        // `8ε * coord_scale` (absorbs coordinate ULP quantization noise).
        let tol = tolerance
            .max(SQRT_EPSILON * d2_len)
            .max(PAIR_ROUNDOFF_EPSILON * coord_scale);
        let d2_unit = d2.normalize();
        let cross_n = d0.cross(d2_unit);
        // Near-collinear foldback: perpendicular deviation is below roundoff, so avoid dividing
        // by tiny `cross_n` and emit the exact reversal apex if it lies inside (0, 1).
        if cross_n.abs() <= CROSS_ROUNDOFF_EPSILON * d0.length() {
            let t_apex = -(d0 / d2_len).dot(d2_unit);
            if t_apex > 0.0 && t_apex < 1.0 {
                out.push(self.sample(t_apex));
            }
            out.push(self.to);
            return;
        }
        let x0 = d0.dot(d2_unit) / (2.0 * cross_n);
        let x2 = d1.dot(d2_unit) / (2.0 * cross_n);
        // Scale relating physical coordinates to canonical parabola `y = x²`:
        // `4 * cross_n² / d2_len`, factored as `(perp / d2_len) * perp` to avoid `perp²` overflow.
        let perp = 2.0 * cross_n;
        let scale = (perp / d2_len) * perp;
        let inv_dx = 1.0 / (x2 - x0);
        if !x0.is_finite() || !x2.is_finite() || !scale.is_finite() || !inv_dx.is_finite() {
            out.push(self.to);
            return;
        }

        let a0 = approx_parabola_integral(x0);
        let a2 = approx_parabola_integral(x2);
        let da = a2 - a0;
        let steps = finite_step_count(0.5 * da.abs() * (scale / tol).sqrt());

        let fit = ParabolaFit {
            qbs: self,
            scale,
            x0,
            inv_dx,
            tolerance: tol,
        };
        let inv_steps = 1.0 / f64::from(steps);
        let (x_min, x_max) = if x0 <= x2 { (x0, x2) } else { (x2, x0) };
        let mut prev_x = x0;
        for i in 1..steps {
            let u = a0 + da * f64::from(i) * inv_steps;
            let x = approx_parabola_inv_integral(u).clamp(x_min, x_max);
            if (x - prev_x) * (x2 - x0) > 0.0 {
                fit.emit_certified_span(prev_x, x, out);
                prev_x = x;
            }
        }
        fit.emit_certified_span(prev_x, x2, out);
        if let Some(last) = out.last_mut() {
            *last = self.to;
        }
    }
}

impl Flatten for CubicBezierSegment {
    /// Lowers the CBS to optimal midpoint QBS segments within `0.1 * tolerance` (exact bound
    /// `|p3 - 3*p2 + 3*p1 - p0| / (12 * sqrt(3) * k^3)`), then flattens each QBS
    /// analytically within the remaining tolerance budget.
    fn flatten_into(&self, tolerance: f64, out: &mut Vec<Point>) {
        if tolerance <= 0.0 || !tolerance.is_finite() {
            out.push(self.to);
            return;
        }
        // Adjacent-difference form cancels common translation offsets before multiplying.
        let d0 = self.ctrl1 - self.from;
        let d1 = self.ctrl2 - self.ctrl1;
        let d2 = self.to - self.ctrl2;
        let cbs_err_vec = (d2 - d1) - (d1 - d0);
        let cbs_err = cbs_err_vec.length();
        if !cbs_err.is_finite() {
            out.push(self.to);
            return;
        }

        let extent = d0.length().max(d1.length()).max(d2.length());
        let coord_scale = self
            .from
            .max_abs()
            .max(self.ctrl1.max_abs())
            .max(self.ctrl2.max_abs())
            .max(self.to.max_abs());
        let tol = tolerance
            .max(SQRT_EPSILON * extent)
            .max(PAIR_ROUNDOFF_EPSILON * coord_scale);
        // Fast path: if the CBS already lies within `tol` of its finite baseline, emit a single
        // segment instead of letting parametric third-derivative error over-split straight curves.
        if self.approx_linear(tol) {
            out.push(self.to);
            return;
        }

        // Exact max deviation of a CBS from its midpoint QBS is |D| / (12 * sqrt(3)).
        const INV_12_SQRT_3: f64 = 1.0 / (12.0 * 1.732_050_807_568_877_2);
        const CUBIC_TO_QUAD_TOL_FRACTION: f64 = 0.1;
        let base_qbs_err = cbs_err * INV_12_SQRT_3;
        let qbs_tol = CUBIC_TO_QUAD_TOL_FRACTION * tol;
        let num_qbs = finite_step_count((base_qbs_err / qbs_tol).cbrt());
        // Reclaim all unused tolerance budget from `ceil(num_qbs)` for QBS flattening.
        let k = f64::from(num_qbs);
        let actual_qbs_err = base_qbs_err / (k * k * k);
        let flat_tol = tol - actual_qbs_err;

        let start_len = out.len();
        let inv_k = 1.0 / k;
        for i in 0..num_qbs {
            let t0 = f64::from(i) * inv_k;
            let t1 = if i + 1 == num_qbs {
                1.0
            } else {
                f64::from(i + 1) * inv_k
            };
            let sub = if num_qbs == 1 {
                *self
            } else {
                self.split_range(t0..t1)
            };
            // Midpoint QBS interpolating sub(0), sub(0.5), sub(1).
            let ctrl = sub
                .from
                .lerp(sub.ctrl1, 1.5)
                .lerp(sub.to.lerp(sub.ctrl2, 1.5), 0.5);
            let qbs = QuadraticBezierSegment {
                from: sub.from,
                ctrl,
                to: sub.to,
            };
            Flatten::flatten_into(&qbs, flat_tol, out);
        }
        // Ensure exact final endpoint without rounding drift from sub-CBS splitting.
        if out.len() > start_len
            && let Some(last) = out.last_mut()
        {
            *last = self.to;
        }
    }
}

/// Exact certified Hausdorff distance bound from an elliptical arc of semi-axes `(rx, ry)`,
/// midpoint parameter angle `mid_angle`, and sweep magnitude `sweep_mag < π` to its chord.
///
/// For `E(θ_m + δ) = C + u_m cos(δ) + v_m sin(δ)` on `[-α, α]` (`α = sweep_mag / 2`):
/// - When both endpoint tangents project inside the finite chord
///   (`|u_m · v_m| · sin(α) ≤ |v_m|² · cos(α)`), the exact max Hausdorff distance is purely
///   perpendicular: `2 sin²(α/2) · |u_m × v_m| / |v_m| = 2 sin²(α/2) · (rx · ry) / |v_m|`.
/// - Otherwise the arc overhangs a chord endpoint near a sharp ellipse tip, and we fall back to
///   the exact conservative bound `2 sin²(α/2) · |u_m|`.
fn ellipse_chord_error_bound(rx: f64, ry: f64, mid_angle: f64, sweep_mag: f64) -> f64 {
    let (sin_m, cos_m) = mid_angle.sin_cos();
    let v_len = (rx * sin_m).hypot(ry * cos_m);
    let (sin_half, cos_half) = (0.5 * sweep_mag).sin_cos();
    let sin_quarter = (0.25 * sweep_mag).sin();
    let sagitta_factor = 2.0 * sin_quarter * sin_quarter;

    // Check `|u_m · v_m| · sin(α) <= |v_m|² · cos(α)` in overflow-free normalized form.
    let no_overhang = if v_len > 0.0 && cos_half > 0.0 {
        let ux_n = (rx / v_len) * cos_m;
        let uy_n = (ry / v_len) * sin_m;
        let vx_n = -(rx / v_len) * sin_m;
        let vy_n = (ry / v_len) * cos_m;
        let uv_norm = sum_of_products(ux_n, vx_n, uy_n, vy_n).abs();
        uv_norm * sin_half <= cos_half
    } else {
        false
    };
    // Since `v_len >= min_r` always, `min_r / v_len <= 1.0`, so grouping `(min_r / v_len)` with
    // `(max_r * sagitta_factor)` never overflows for any finite `rx, ry <= f64::MAX`.
    if no_overhang {
        let (min_r, max_r) = if rx <= ry { (rx, ry) } else { (ry, rx) };
        (min_r / v_len) * (max_r * sagitta_factor)
    } else {
        (rx * cos_m).hypot(ry * sin_m) * sagitta_factor
    }
}

impl Arc {
    /// Reduces `start_angle` modulo `2π` and folds multi-turn `sweep_angle` (`|sweep| > 2π`) into
    /// one full turn plus its remainder (`sign * (2π + |sweep| % 2π)`, bounded by `4π`) so
    /// multi-turn arcs trace the full ellipse locus, preserve the endpoint up to angle-reduction
    /// roundoff, and stay O(1)-bounded.
    pub(super) fn with_normalized_angles(&self) -> Self {
        use core::f64::consts::TAU;
        let start = if self.start_angle.radians.abs() > TAU {
            self.start_angle.radians % TAU
        } else {
            self.start_angle.radians
        };
        let raw_sweep = self.sweep_angle.radians;
        let sweep = if raw_sweep.abs() > TAU {
            (TAU + (raw_sweep.abs() % TAU)).copysign(raw_sweep)
        } else {
            raw_sweep
        };
        Self {
            start_angle: crate::geom::primitives::Angle::radians(start),
            sweep_angle: crate::geom::primitives::Angle::radians(sweep),
            ..*self
        }
    }

    /// Exact certified Hausdorff distance bound from this elliptical arc (`|sweep| < π`) to its chord.
    pub(super) fn chord_error_bound(&self) -> f64 {
        let rx = self.radii.x.abs();
        let ry = self.radii.y.abs();
        let mid_angle = self.start_angle.radians + 0.5 * self.sweep_angle.radians;
        ellipse_chord_error_bound(rx, ry, mid_angle, self.sweep_angle.radians.abs())
    }
}

impl Flatten for Arc {
    /// Flattens the elliptical arc within `tolerance`: globally optimal uniform angular stepping
    /// for circles, and certified curvature-adaptive marching for eccentric ellipses.
    fn flatten_into(&self, tolerance: f64, out: &mut Vec<Point>) {
        let sweep = self.sweep_angle.radians;
        if sweep == 0.0
            || !sweep.is_finite()
            || !self.start_angle.radians.is_finite()
            || !self.center.x.is_finite()
            || !self.center.y.is_finite()
            || !self.radii.x.is_finite()
            || !self.radii.y.is_finite()
        {
            out.push(self.end());
            return;
        }
        let arc = self.with_normalized_angles();
        let sweep = arc.sweep_angle.radians;
        let rx = arc.radii.x.abs();
        let ry = arc.radii.y.abs();
        let max_radius = rx.max(ry);
        let min_radius = rx.min(ry);
        let coord_scale = arc.center.max_abs().max(max_radius);
        let tol = tolerance
            .max(SQRT_EPSILON * max_radius)
            .max(PAIR_ROUNDOFF_EPSILON * coord_scale);
        if tolerance <= 0.0
            || !tolerance.is_finite()
            || !max_radius.is_finite()
            || max_radius <= 0.5 * tol
        {
            out.push(arc.end());
            return;
        }

        // Chord error of a circle of radius R with step angle dθ is
        //   R * (1 - cos(dθ/2)) = 2 * R * sin²(dθ/4) <= tolerance
        //   => dθ <= 4 * asin(sqrt(tolerance / (2 * R)))
        // Half-angle form avoids catastrophic cancellation in `1 - tol/R` as `tol/R -> 0`,
        // and `0.5 * (tol / max_radius)` avoids `2.0 * max_radius` overflow near `f64::MAX`.
        let min_step = 4.0 * (0.5 * (tol / max_radius)).sqrt().clamp(0.0, 1.0).asin();

        // Hoist `x_rotation.sin_cos()` out of the vertex loop.
        let (sin_phi, cos_phi) = arc.x_rotation.sin_cos();
        let point_from_sc = |sin_a: f64, cos_a: f64| {
            let x = arc.radii.x * cos_a;
            let y = arc.radii.y * sin_a;
            Point::new(
                arc.center.x + diff_of_products(cos_phi, x, sin_phi, y),
                arc.center.y + sum_of_products(sin_phi, x, cos_phi, y),
            )
        };
        let sample_angle = |angle: f64| {
            let (sin_a, cos_a) = angle.sin_cos();
            point_from_sc(sin_a, cos_a)
        };

        if arc.is_circular() {
            let steps = finite_step_count(sweep.abs() / min_step);
            let inv_steps = 1.0 / f64::from(steps);
            out.extend(
                (1..steps)
                    .map(|i| {
                        sample_angle(arc.start_angle.radians + sweep * f64::from(i) * inv_steps)
                    })
                    .chain(core::iter::once(arc.end())),
            );
            return;
        }

        // Eccentric ellipse: march from `start_angle` with local curvature-predicted `dθ`,
        // certifying every emitted chord against `ellipse_chord_error_bound <= tol`.
        // Since `min_step` is certified globally on the ellipse and `tol >= √ε * max_radius`,
        // step count is strictly bounded by `sweep.abs() / min_step = O(ε^-1/4)`.
        let total_sweep = sweep.abs();
        let dir = sweep.signum();
        let max_single_step = core::f64::consts::FRAC_PI_2;
        let min_step = min_step.min(max_single_step);
        let mut walked = 0.0;
        let mut theta = arc.start_angle.radians;
        let (mut sin_t, mut cos_t) = theta.sin_cos();
        while walked < total_sweep {
            let remaining = total_sweep - walked;
            if remaining <= min_step {
                break;
            }
            let v_len = (rx * sin_t).hypot(ry * cos_t);
            let r_eff = if v_len > 0.0 {
                (min_radius / v_len) * max_radius
            } else {
                max_radius
            };
            let predicted = if r_eff > 0.5 * tol {
                4.0 * (0.5 * (tol / r_eff)).sqrt().clamp(0.0, 1.0).asin()
            } else {
                max_single_step
            };
            let max_step = remaining.min(max_single_step);
            let mut step = predicted.clamp(min_step, max_step);
            while step > min_step
                && ellipse_chord_error_bound(rx, ry, theta + 0.5 * dir * step, step) > tol
            {
                step = (0.5 * step).max(min_step);
            }
            // Absorb a tiny trailing sliver into this step if it still certifies within `tol`.
            if remaining - step < 0.25 * step
                && remaining <= max_single_step
                && ellipse_chord_error_bound(rx, ry, theta + 0.5 * dir * remaining, remaining)
                    <= tol
            {
                break;
            }
            let next_walked = walked + step;
            if next_walked <= walked || next_walked >= total_sweep {
                break;
            }
            walked = next_walked;
            theta = arc.start_angle.radians + dir * walked;
            (sin_t, cos_t) = theta.sin_cos();
            out.push(point_from_sc(sin_t, cos_t));
        }
        out.push(arc.end());
    }
}

impl Flatten for SvgArc {
    fn flatten_into(&self, tolerance: f64, out: &mut Vec<Point>) {
        if let Some(exact) = self.to_curved_double_double_arc() {
            let start_len = out.len();
            Flatten::flatten_into(&exact.to_arc(), tolerance, out);
            if out.len() > start_len
                && let Some(last) = out.last_mut()
            {
                *last = self.to;
            }
        } else {
            out.push(self.to);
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
        let mut best = f64::INFINITY;
        let mut ref_span = 0.0_f64;
        let chord_dists: Vec<f64> = ref_pts
            .array_windows::<2>()
            .map(|&[(_, p0), (_, p1)]| {
                ref_span = ref_span.max((p1 - p0).length());
                let seg = LineSegment { from: p0, to: p1 };
                let d = (seg.closest_point(query) - query).length();
                best = best.min(d);
                d
            })
            .collect();
        const INV_PHI: f64 = 0.618_033_988_749_894_9;
        let threshold = best * 2.0 + 1e-6 * ref_span;
        let mut min_dist = f64::INFINITY;
        let last_idx = ref_pts.len().saturating_sub(2);
        for (best_idx, &d) in chord_dists.iter().enumerate() {
            // Refine every local minimum of chord distance in addition to global near-best
            // chords so a straighter branch of a self-intersecting curve cannot prune a
            // higher-sagitta reference chord on the true branch.
            let is_local_min = (best_idx == 0
                || chord_dists.get(best_idx - 1).is_none_or(|&prev| d <= prev))
                && (best_idx == last_idx
                    || chord_dists.get(best_idx + 1).is_none_or(|&next| d <= next));
            if d > threshold && !is_local_min {
                continue;
            }
            let start = best_idx.saturating_sub(1);
            let end = (best_idx + 1).min(last_idx);
            let Some(window_slice) = ref_pts.get(start..=end + 1) else {
                continue;
            };
            for &[(mut lo, _), (mut hi, _)] in window_slice.array_windows::<2>() {
                let mut left = hi - INV_PHI * (hi - lo);
                let mut right = lo + INV_PHI * (hi - lo);
                let mut f_left = (curve.sample(left) - query).length();
                let mut f_right = (curve.sample(right) - query).length();
                for _ in 0..40 {
                    if f_left < f_right {
                        hi = right;
                        right = left;
                        f_right = f_left;
                        left = hi - INV_PHI * (hi - lo);
                        f_left = (curve.sample(left) - query).length();
                    } else {
                        lo = left;
                        left = right;
                        f_left = f_right;
                        right = lo + INV_PHI * (hi - lo);
                        f_right = (curve.sample(right) - query).length();
                    }
                }
                let mid_d = (curve.sample(f64::midpoint(lo, hi)) - query).length();
                min_dist = min_dist.min(f_left).min(f_right).min(mid_d);
            }
        }
        min_dist
    }

    /// Two-sided Hausdorff distance between `curve` and the flattened polyline `pts`,
    /// always including any caller-supplied critical parameters `extra_ts` (e.g., ellipse tip
    /// angles or cubic overhang extrema) so narrow sharp features are never stepped over.
    pub(in crate::geom) fn max_polyline_deviation_with_ts(
        curve: &impl ParamCurve,
        pts: &[Point],
        extra_ts: &[f64],
    ) -> f64 {
        const MIN_SAMPLES: usize = 200;
        const MAX_REVERSE_CHECKS: usize = 256;
        let ref_samples =
            u32::try_from(pts.len().clamp(MIN_SAMPLES, 1000)).expect("clamped <= 1000 fits in u32");
        let mut ts: Vec<f64> = (0..=ref_samples)
            .map(|step| f64::from(step) / f64::from(ref_samples))
            .chain(extra_ts.iter().copied().filter(|t| (0.0..=1.0).contains(t)))
            .collect();
        ts.sort_by(f64::total_cmp);
        ts.dedup();
        let ref_pts: Vec<(f64, Point)> = ts.into_iter().map(|t| (t, curve.sample(t))).collect();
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

    /// Two-sided Hausdorff distance between `curve` and the flattened polyline `pts`.
    pub(in crate::geom) fn max_polyline_deviation(curve: &impl ParamCurve, pts: &[Point]) -> f64 {
        max_polyline_deviation_with_ts(curve, pts, &[])
    }

    /// Returns all parameters `t ∈ (0, 1)` where `arc` crosses a principal axis (`k · π/2`).
    pub(super) fn arc_axis_ts(arc: &super::Arc) -> Vec<f64> {
        let sweep = arc.sweep_angle.radians;
        if sweep == 0.0 || !sweep.is_finite() {
            return Vec::new();
        }
        let start = arc.start_angle.radians;
        let end = start + sweep;
        let (lo, hi) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        #[expect(
            clippy::cast_possible_truncation,
            reason = "test arc angles stay within a few turns, so k_min/k_max fit easily in i32"
        )]
        let k_min = (lo / core::f64::consts::FRAC_PI_2).ceil() as i32;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "test arc angles stay within a few turns, so k_min/k_max fit easily in i32"
        )]
        let k_max = (hi / core::f64::consts::FRAC_PI_2).floor() as i32;
        (k_min..=k_max)
            .map(|k| (f64::from(k) * core::f64::consts::FRAC_PI_2 - start) / sweep)
            .filter(|&t| t > 0.0 && t < 1.0)
            .collect()
    }

    /// Returns the parabola apex parameter `t ∈ (0, 1)` for a quadratic Bézier (if any),
    /// ensuring `ref_pts` never steps over a skinny hairpin apex or turns a golden-section
    /// bracket bimodal.
    pub(super) fn qbs_apex_ts(qbs: &super::QuadraticBezierSegment) -> Vec<f64> {
        let d0 = qbs.ctrl - qbs.from;
        let d2 = (qbs.to - qbs.ctrl) - d0;
        let d2_len = d2.length();
        if d2_len > 0.0 && d2_len.is_finite() {
            let t = -(d0 / d2_len).dot(d2.normalize());
            if t > 0.0 && t < 1.0 {
                return vec![t];
            }
        }
        Vec::new()
    }

    /// Returns critical parameters `t ∈ (0, 1)` (inflections and coordinate extrema) for a CBS.
    pub(super) fn cbs_critical_ts(cbs: &super::CubicBezierSegment) -> Vec<f64> {
        cbs.inflections()
            .into_iter()
            .chain(
                [
                    (cbs.from.x, cbs.ctrl1.x, cbs.ctrl2.x, cbs.to.x),
                    (cbs.from.y, cbs.ctrl1.y, cbs.ctrl2.y, cbs.to.y),
                ]
                .into_iter()
                .flat_map(|(p0, p1, p2, p3)| {
                    let d0 = p1 - p0;
                    let d1 = p2 - p1;
                    let d2 = p3 - p2;
                    crate::geom::curves::roots::solve_quadratic(
                        (d2 - d1) - (d1 - d0),
                        2.0 * (d1 - d0),
                        d0,
                    )
                })
                .filter(|&t| t > 0.0 && t < 1.0),
            )
            .collect()
    }

    #[hegel::test]
    fn flattened_curves_stay_within_tolerance(tc: TestCase) {
        // Log-spaced tolerance covering tight (`1e-4`), typical, and coarse (`100`) regimes.
        let tolerance = 10.0_f64.powf(tc.draw(coord(-4.0, 2.0)));

        let qbs = tc.draw(quadratic_bezier(BOUNDS));
        let q_pts = Flatten::flattened(&qbs, tolerance);
        tc.event_value(
            "flatten/quad_pts",
            f64::from(u32::try_from(q_pts.len()).expect("test polyline length fits in u32")),
        );
        assert_eq!(q_pts.last().copied(), Some(qbs.to));
        let q_err = max_polyline_deviation_with_ts(&qbs, &q_pts, &qbs_apex_ts(&qbs));
        assert!(
            q_err <= tolerance + 1e-12,
            "quadratic flattened error {q_err} > tolerance {tolerance} for {qbs:?}"
        );

        let cbs = tc.draw(cubic_bezier(BOUNDS));
        let c_pts = Flatten::flattened(&cbs, tolerance);
        tc.event_value(
            "flatten/cubic_pts",
            f64::from(u32::try_from(c_pts.len()).expect("test polyline length fits in u32")),
        );
        assert_eq!(c_pts.last().copied(), Some(cbs.to));
        let c_err = max_polyline_deviation_with_ts(&cbs, &c_pts, &cbs_critical_ts(&cbs));
        assert!(
            c_err <= tolerance + 1e-12,
            "cubic flattened error {c_err} > tolerance {tolerance} for {cbs:?}"
        );

        let line = tc.draw(crate::geom::test_generators::line_segment(BOUNDS));
        assert_eq!(Flatten::flattened(&line, tolerance), vec![line.to]);

        let svg_a = tc.draw(svg_arc(BOUNDS));
        let arc = svg_a.to_arc();
        let a_pts = Flatten::flattened(&arc, tolerance);
        let svg_pts = Flatten::flattened(&svg_a, tolerance);
        let (Some((&svg_last, svg_init)), Some((_, a_init))) =
            (svg_pts.split_last(), a_pts.split_last())
        else {
            panic!("arc flattening must emit at least one point");
        };
        assert_eq!(svg_last, svg_a.to);
        assert_eq!(svg_init, a_init);
        assert!(a_pts.len() < 50_000 && q_pts.len() < 50_000 && c_pts.len() < 50_000);
        tc.event_value(
            "flatten/arc_pts",
            f64::from(u32::try_from(a_pts.len()).expect("test polyline length fits in u32")),
        );
        assert_eq!(a_pts.last().copied(), Some(arc.end()));
        let axis_ts = arc_axis_ts(&arc);
        let a_err = max_polyline_deviation_with_ts(&arc, &a_pts, &axis_ts);
        assert!(
            a_err <= tolerance + 1e-12,
            "arc flattened error {a_err} > tolerance {tolerance} for {arc:?}"
        );
        // Hoist `SvgArc::to_curved_double_double_arc` outside the dense Hausdorff oracle loop
        // while still evaluating the exact same `DoubleDoubleArc::sample` path.
        struct ResolvedSvgArc {
            svg: super::SvgArc,
            exact: Option<crate::geom::curves::DoubleDoubleArc>,
        }
        impl ParamCurve for ResolvedSvgArc {
            fn start(&self) -> Point {
                self.svg.from
            }
            fn end(&self) -> Point {
                self.svg.to
            }
            #[expect(
                clippy::float_cmp,
                reason = "exact boundary check for t == 1.0 mirrors SvgArc::sample endpoint preservation"
            )]
            fn sample(&self, t: f64) -> Point {
                if t == 0.0 {
                    self.svg.from
                } else if t == 1.0 {
                    self.svg.to
                } else if let Some(exact) = self.exact {
                    exact
                        .sample(crate::geom::primitives::DoubleDouble::from_f64(t))
                        .to_point()
                } else {
                    self.svg.baseline().sample(t)
                }
            }
            fn derivative(&self, t: f64) -> crate::geom::primitives::Vector {
                self.svg.derivative(t)
            }
            fn split_range(&self, _t_range: std::ops::Range<f64>) -> Self {
                unreachable!()
            }
            fn reversed(&self) -> Self {
                unreachable!()
            }
        }
        let resolved_svg = ResolvedSvgArc {
            svg: svg_a,
            exact: svg_a.to_curved_double_double_arc(),
        };
        assert_eq!(svg_a.sample(0.5), resolved_svg.sample(0.5));
        let svg_err = max_polyline_deviation_with_ts(&resolved_svg, &svg_pts, &axis_ts);
        assert!(
            svg_err <= tolerance + 1e-10,
            "svg_arc flattened error {svg_err} > tolerance {tolerance} for {svg_a:?}"
        );
    }

    #[hegel::test]
    fn adaptive_arc_and_linear_cubic_flattening_edge_regimes(tc: TestCase) {
        use core::f64::consts::{PI, TAU};

        use hegel::generators as gs;

        use crate::geom::{
            curves::{Arc, CubicBezierSegment},
            primitives::{Angle, vector},
            test_generators::{line_segment, point_in, straight_line_svg_arc},
        };

        let regime = tc.draw(gs::integers::<u8>().min_value(0).max_value(2));
        match regime {
            0 => {
                // Direct `Arc` edge regimes: multi-turn, negative radii, ultra-skinny (1e6:1),
                // exact flat (`ry == 0`), and coarse tolerance (`tol >= 0.5 * max_r`).
                let sub = tc.draw(gs::integers::<u8>().min_value(0).max_value(3));
                let center = tc.draw(point_in(BOUNDS));
                let x_rotation = Angle::radians(tc.draw(coord(0.0, TAU)));
                let sign = if tc.draw(gs::booleans()) { 1.0 } else { -1.0 };
                let rx_sign = if tc.draw(gs::booleans()) { 1.0 } else { -1.0 };
                let ry_sign = if tc.draw(gs::booleans()) { 1.0 } else { -1.0 };
                let (rx, ry, start, sweep, tolerance) = match sub {
                    0 => {
                        tc.event("flatten_edge/multi_turn_arc");
                        let major = tc.draw(coord(0.5, 100.0));
                        let ratio = 10.0_f64.powf(tc.draw(coord(-4.0, 0.0)));
                        let minor = major * ratio;
                        let start = tc.draw(coord(-4.0 * TAU, 4.0 * TAU));
                        let mag = if tc.draw(gs::booleans()) {
                            TAU
                        } else {
                            tc.draw(coord(TAU, 4.0 * TAU))
                        };
                        let tol = 10.0_f64.powf(tc.draw(coord(-3.0, 1.0)));
                        (major, minor, start, sign * mag, tol)
                    }
                    1 => {
                        tc.event("flatten_edge/ultra_skinny_arc");
                        let major = tc.draw(coord(1.0, 100.0));
                        let ratio = 10.0_f64.powf(tc.draw(coord(-6.0, -2.0)));
                        let minor = major * ratio;
                        let start = tc.draw(coord(0.0, TAU));
                        let sweep = sign * tc.draw(coord(0.05, TAU));
                        let tol = 10.0_f64.powf(tc.draw(coord(-4.0, 0.0)));
                        (major, minor, start, sweep, tol)
                    }
                    2 => {
                        tc.event("flatten_edge/flat_zero_minor_arc");
                        let major = tc.draw(coord(0.5, 100.0));
                        let start = tc.draw(coord(0.0, TAU));
                        let sweep = sign * tc.draw(coord(0.05, TAU));
                        let tol = 10.0_f64.powf(tc.draw(coord(-4.0, 1.0)));
                        if tc.draw(gs::booleans()) {
                            (major, 0.0, start, sweep, tol)
                        } else {
                            (0.0, major, start, sweep, tol)
                        }
                    }
                    _ => {
                        tc.event("flatten_edge/coarse_tol_arc");
                        let major = tc.draw(coord(0.5, 100.0));
                        let minor = major * tc.draw(coord(0.01, 0.99));
                        let start = tc.draw(coord(0.0, TAU));
                        let sweep = sign * tc.draw(coord(0.05, 2.0 * TAU));
                        let tol = major * tc.draw(coord(0.25, 4.0));
                        (major, minor, start, sweep, tol)
                    }
                };
                let (rx, ry) = if tc.draw(gs::booleans()) {
                    (rx * rx_sign, ry * ry_sign)
                } else {
                    (ry * ry_sign, rx * rx_sign)
                };
                let arc = Arc {
                    center,
                    radii: vector(rx, ry),
                    start_angle: Angle::radians(start),
                    sweep_angle: Angle::radians(sweep),
                    x_rotation,
                };
                let pts = Flatten::flattened(&arc, tolerance);
                assert!(pts.iter().all(|p| p.x.is_finite() && p.y.is_finite()));

                let norm = arc.with_normalized_angles();
                assert_eq!(pts.last().copied(), Some(norm.end()));
                let max_r = rx.abs().max(ry.abs());
                let min_r = rx.abs().min(ry.abs());
                let coord_scale = center.x.abs().max(center.y.abs()).max(max_r);
                let eff_tol = tolerance
                    .max(crate::geom::SQRT_EPSILON * max_r)
                    .max(crate::geom::PAIR_ROUNDOFF_EPSILON * coord_scale);
                let axis_ts = arc_axis_ts(&norm);
                let err = max_polyline_deviation_with_ts(&norm, &pts, &axis_ts);
                assert!(
                    err <= eff_tol + 1e-9 * coord_scale.max(1.0),
                    "edge arc error {err} > tol {eff_tol} for {arc:?} (pts={})",
                    pts.len()
                );

                // Adaptive dθ efficiency check: on genuinely eccentric ellipses with tight
                // tolerance, adaptive marching must never emit more segments than uniform
                // `max_radius` stepping (and must emit strictly fewer at >= 50:1 eccentricity).
                if min_r > 0.0 && max_r >= 10.0 * min_r && eff_tol < 0.05 * max_r {
                    let min_step = 4.0 * (0.5 * (eff_tol / max_r)).sqrt().clamp(0.0, 1.0).asin();
                    let uniform_steps = usize::try_from(super::finite_step_count(
                        norm.sweep_angle.radians.abs() / min_step,
                    ))
                    .expect("u32 step count fits in usize");
                    assert!(
                        pts.len() <= uniform_steps + 2,
                        "adaptive marching ({}) exceeded uniform steps ({uniform_steps}) on {arc:?}",
                        pts.len()
                    );
                    if max_r >= 50.0 * min_r && norm.sweep_angle.radians.abs() >= PI {
                        tc.event("flatten_edge/eccentric_beats_uniform");
                        assert!(
                            pts.len() < uniform_steps,
                            "expected adaptive ({}) < uniform ({uniform_steps}) on 50:1+ ellipse {arc:?}",
                            pts.len()
                        );
                    }
                }
            }
            1 => {
                // Linear / reparameterized / overhanging / closed-spike CBS regimes testing
                // the `approx_linear` fast path in `Flatten for CubicBezierSegment`.
                let seg = tc.draw(line_segment(BOUNDS));
                let tol = 10.0_f64.powf(tc.draw(coord(-4.0, 1.0)));
                let sub = tc.draw(gs::integers::<u8>().min_value(0).max_value(2));
                match sub {
                    0 => {
                        tc.event("flatten_edge/collinear_interior_cbs");
                        let s1 = tc.draw(coord(0.0, 1.0));
                        let s2 = tc.draw(coord(0.0, 1.0));
                        let cbs = CubicBezierSegment {
                            from: seg.from,
                            ctrl1: seg.from.lerp(seg.to, s1),
                            ctrl2: seg.from.lerp(seg.to, s2),
                            to: seg.to,
                        };
                        let pts = Flatten::flattened(&cbs, tol);
                        assert_eq!(
                            pts,
                            vec![cbs.to],
                            "collinear interior CBS over-split into {} points",
                            pts.len()
                        );
                    }
                    1 => {
                        tc.event("flatten_edge/collinear_overhang_cbs");
                        let s1 = if tc.draw(gs::booleans()) {
                            tc.draw(coord(-3.0, -0.2))
                        } else {
                            tc.draw(coord(1.2, 4.0))
                        };
                        let s2 = tc.draw(coord(-2.0, 3.0));
                        let cbs = CubicBezierSegment {
                            from: seg.from,
                            ctrl1: seg.from.lerp(seg.to, s1),
                            ctrl2: seg.from.lerp(seg.to, s2),
                            to: seg.to,
                        };
                        let pts = Flatten::flattened(&cbs, tol);
                        assert_eq!(pts.last().copied(), Some(cbs.to));
                        // Inject exact 1D extrema of `s(t)` so overhang reversal apices are checked.
                        let d0 = s1;
                        let d1 = s2 - s1;
                        let d2 = 1.0 - s2;
                        let ext_ts: Vec<f64> = crate::geom::curves::roots::solve_quadratic(
                            (d2 - d1) - (d1 - d0),
                            2.0 * (d1 - d0),
                            d0,
                        )
                        .into_iter()
                        .filter(|&t| t > 0.0 && t < 1.0)
                        .collect();
                        let err = max_polyline_deviation_with_ts(&cbs, &pts, &ext_ts);
                        assert!(
                            err <= tol + 1e-10,
                            "overhang CBS error {err} > tol {tol} for {cbs:?}"
                        );
                    }
                    _ => {
                        tc.event("flatten_edge/closed_spike_cbs");
                        let cbs = CubicBezierSegment {
                            from: seg.from,
                            ctrl1: seg.to,
                            ctrl2: seg.from.lerp(seg.to, tc.draw(coord(0.0, 1.0))),
                            to: seg.from,
                        };
                        let pts = Flatten::flattened(&cbs, tol);
                        assert_eq!(pts.last().copied(), Some(cbs.to));
                        let err = max_polyline_deviation_with_ts(&cbs, &pts, &[0.5]);
                        assert!(
                            err <= tol + 1e-10,
                            "closed spike CBS error {err} > tol {tol} for {cbs:?}"
                        );
                    }
                }
            }
            _ => {
                tc.event("flatten_edge/straight_and_extreme_degenerate");
                let arc = tc.draw(straight_line_svg_arc(BOUNDS));
                let tol = 10.0_f64.powf(tc.draw(coord(-4.0, 1.0)));
                assert_eq!(Flatten::flattened(&arc, tol), vec![arc.to]);
                // Zero-minor-axis elliptical `Arc` (`ry = 0`, both starting at `theta = 0` where
                // `v_len == 0` in `Arc::flattened` and symmetric across `0` where `mid_angle = 0`
                // has `v_len == 0` inside `ellipse_chord_error_bound`), plus a finite-`d2_sq`
                // quadratic whose `perp * perp` overflows `f64::MAX`.
                let flat_rx = tc.draw(coord(2.0, 40.0));
                let flat_sw = tc.draw(coord(0.3, 2.5));
                for start_rad in [0.0, -0.5 * flat_sw] {
                    let flat_arc = crate::geom::curves::Arc {
                        center: Point::new(0.0, 0.0),
                        radii: crate::geom::primitives::vector(flat_rx, 0.0),
                        start_angle: crate::geom::primitives::Angle::radians(start_rad),
                        sweep_angle: crate::geom::primitives::Angle::radians(flat_sw),
                        x_rotation: crate::geom::primitives::Angle::zero(),
                    };
                    let flat_pts = Flatten::flattened(&flat_arc, tol);
                    assert_eq!(flat_pts.last().copied(), Some(flat_arc.end()));
                    assert!(flat_pts.iter().all(|p| p.x.is_finite() && p.y.is_finite()));
                }
                let big_x = flat_rx * 1e153;
                let big_y = flat_rx * 1e149;
                let q_scale_overflow = super::QuadraticBezierSegment {
                    from: Point::new(0.0, 0.0),
                    ctrl: Point::new(big_x, 0.0),
                    to: Point::new(2.0 * big_x, big_y),
                };
                let hpts = Flatten::flattened(&q_scale_overflow, big_y * 1e-10);
                assert_eq!(hpts.last().copied(), Some(q_scale_overflow.to));
                assert!(hpts.iter().all(|p| p.x.is_finite() && p.y.is_finite()));
            }
        }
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
