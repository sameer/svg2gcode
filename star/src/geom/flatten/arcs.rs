//! Approximate Bézier curves and elliptical arcs with circular arcs and line segments.

use std::f64::consts::{PI, TAU};

use smallvec::SmallVec;

use crate::geom::{
    EPSILON_THREE_QUARTERS, POLY_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{
        Arc, ArcFlags, CubicBezierSegment, LineSegment, SvgArc,
        roots::{solve_quadratic, solve_quartic},
    },
    primitives::{Angle, Point, Vector, diff_of_products, vector},
    traits::ParamCurve,
};

/// A single output primitive produced by [`FlattenWithArcs`].
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum ArcOrLineSegment {
    /// A circular [`SvgArc`] approximation segment.
    Arc(SvgArc),
    /// A straight [`LineSegment`] approximation segment.
    Line(LineSegment),
}

/// Calculates the distance from `p` to the nearest point on `arc`.
fn point_to_arc_dist(p: Point, arc: &Arc) -> f64 {
    let from_center = p - arc.center;
    let angle = from_center.y.atan2(from_center.x);
    let t_raw =
        (angle - arc.x_rotation.radians - arc.start_angle.radians) / arc.sweep_angle.radians;
    let full_rev = TAU / arc.sweep_angle.radians.abs();
    let calc_dist = |t: f64| (arc.sample(t.clamp(0.0, 1.0)) - p).length();

    calc_dist(t_raw)
        .min(calc_dist(t_raw + full_rev))
        .min(calc_dist(t_raw - full_rev))
}

/// Constructs the unique circular [`SvgArc`] passing through `from`, `mid`, and `to`
/// (3-point circumcircle), or `None` if the three points are collinear or degenerate.
fn arc_from_three_points(from: Point, mid: Point, to: Point) -> Option<SvgArc> {
    let u = mid - from;
    let v = to - from;
    let u_len = u.length();
    let v_len = v.length();
    let scale = u_len.max(v_len);
    if scale == 0.0 || !scale.is_finite() {
        return None;
    }
    // Normalize by `scale` so `u_sq`, `v_sq`, `cross`, and `dot` never overflow or underflow.
    let inv_scale = 1.0 / scale;
    let un = u * inv_scale;
    let vn = v * inv_scale;
    let cross = un.cross(vn);
    if cross.abs() <= POLY_ROUNDOFF_EPSILON * (u_len * inv_scale) * (v_len * inv_scale) {
        return None;
    }

    let d = 2.0 * cross;
    let u_sq = un.square_length();
    let v_sq = vn.square_length();
    let center_offset_n = vector(
        diff_of_products(u_sq, vn.y, v_sq, un.y) / d,
        diff_of_products(v_sq, un.x, u_sq, vn.x) / d,
    );
    let radius = center_offset_n.length() * scale;
    if radius == 0.0 || !radius.is_finite() {
        return None;
    }

    // By the inscribed angle theorem, `mid` lies on the major arc iff `(from - mid)·(to - mid) > 0`.
    let flags = ArcFlags {
        large_arc: (-un).dot(vn - un) > 0.0,
        sweep: cross > 0.0,
    };

    Some(SvgArc {
        from,
        to,
        radii: Vector::splat(radius),
        x_rotation: Angle::zero(),
        flags,
    })
}

/// Approximates a 2D curve by a continuous sequence of circular arcs and line segments
/// whose Hausdorff distance from the true curve is at most `tolerance`.
///
/// <https://en.wikipedia.org/wiki/Hausdorff_distance>
pub trait FlattenWithArcs {
    /// Returns a newly allocated sequence of circular arcs and line segments within `tolerance`.
    fn flattened(&self, tolerance: f64) -> Vec<ArcOrLineSegment> {
        let mut acc = vec![];
        self.flatten_into(tolerance, &mut acc);
        acc
    }

    /// Appends circular arcs and line segments approximating `self` within `tolerance` into `acc`.
    fn flatten_into(&self, tolerance: f64, acc: &mut Vec<ArcOrLineSegment>);
}

/// Returns whether the cubic Bézier segment lies within `tolerance` of its baseline.
fn cbs_approx_linear(cbs: &CubicBezierSegment, tolerance: f64) -> bool {
    // Some helpful math:
    //
    // Take each point in the Bezier's equation and find the closest point to it
    // on the baseline:
    //
    // from --> from (0)
    // ctrl1 --> x (d1)
    // ctrl2 --> y (d2)
    // to --> to (0)
    //
    // Can construct a parameterized equation using these points:
    // f(t) = w1*to + w2*x + w3*y + w4*from
    // where the weights are the same as those in the Bezier sample function B(t):
    // w1 = (1-t)^3, w2 = 3(1-t)^2t, w3 = 3(1-t)t^2, w4 = t^3
    //
    // To calculate dist(B(t), baseline) we use f(t):
    // ||B(t) - f(t)|| = ||w1 (from - from) + w2(ctrl1 - x) + w3(ctrl2 - y) + w4(to - to)||
    //                 = ||w2(ctrl1 - x) + w3(ctrl2 - y)||
    //
    // Set an upper bound on the error by inequality:
    // ||w2(ctrl1 - x) + w3(ctrl2 - y)|| <= ||w2(ctrl1 - x)|| + ||w3(ctrl2 - y)||
    //                                   <= w2 ||ctrl1 - x|| + w3 ||ctrl2 - y||
    //
    // A more conservative upper bound allows us to factor:
    //                                   <= (w2 + w3) * max(||ctrl1 - x||, ||ctrl2 - y||)
    // Substituting, we get:
    // w2 + w3 = 3(1-t)^2 * t + 3(1-t)t^2 = 3t(1-t)((1 - t) + t) = 3t(1 - t)
    //
    // The maximum value of 3t(1 - t) with t in [0, 1] is 0.75 at t = 0.5.
    // So we can use this as yet another more conservative bound to arrive at:
    // dist(B(t), baseline) <= 0.75 * max(||ctrl1 - x||, ||ctrl2 - y||)
    //                      <= 0.75 * ||ctrl1 - x||
    //                  AND <= 0.75 * ||ctrl2 - y||
    if !tolerance.is_finite() || tolerance <= 0.0 {
        return false;
    }
    let baseline = cbs.baseline();
    let limit = tolerance * (4.0 / 3.0);
    if limit.is_infinite() {
        // `tolerance > 0.75 * f64::MAX`: any finite cubic is within tolerance of its baseline.
        return true;
    }
    let limit_sq = limit * limit;
    let base_sq = baseline.square_length();
    if !base_sq.is_finite() || !limit_sq.is_finite() {
        // Overflow-free projection onto the baseline via unit direction and `hypot`.
        let base_vec = baseline.to_vector();
        let base_len = base_vec.length();
        let dist = |p: Point| {
            if base_len == 0.0 {
                (p - cbs.from).length()
            } else {
                let dir = base_vec / base_len;
                let proj = (p - cbs.from).dot(dir).clamp(0.0, base_len);
                (cbs.from + dir * proj - p).length()
            }
        };
        return dist(cbs.ctrl1) <= limit && dist(cbs.ctrl2) <= limit;
    }

    let dist_sq = |p: Point| {
        if base_sq == 0.0 {
            // Chord is actually a single point
            (p - cbs.from).square_length()
        } else {
            (baseline.closest_point(p) - p).square_length()
        }
    };

    dist_sq(cbs.ctrl1) <= limit_sq && dist_sq(cbs.ctrl2) <= limit_sq
}

/// Verifies that `cbs` lies within `tolerance` of `svg_arc`.
fn cubic_within_arc_tolerance(cbs: &CubicBezierSegment, svg_arc: &SvgArc, tolerance: f64) -> bool {
    let arc = svg_arc.to_arc();
    let sweep = arc.sweep_angle.radians;
    if !arc.center.x.is_finite() || !arc.center.y.is_finite() || sweep.abs() >= PI {
        return false;
    }

    let r = arc.radii.x.abs();
    // Reject near-straight arcs where `r * ε^(3/4)` exceeds `tolerance` (leaving `ε^(1/4)`
    // headroom above `r² * ε` roundoff in `q·q`, so they split and emit as line segments instead).
    if r == 0.0 || !r.is_finite() || r * EPSILON_THREE_QUARTERS > tolerance {
        return false;
    }
    // Normalize vectors by `r` so `q_i · q_j` and `q_0 × q_i` are O(1) and never overflow/underflow.
    let inv_r = 1.0 / r;
    let q0 = (cbs.from - arc.center) * inv_r;
    let q1 = (cbs.ctrl1 - arc.center) * inv_r;
    let q2 = (cbs.ctrl2 - arc.center) * inv_r;
    let q3 = (cbs.to - arc.center) * inv_r;
    if !q0.x.is_finite()
        || !q0.y.is_finite()
        || !q1.x.is_finite()
        || !q1.y.is_finite()
        || !q2.x.is_finite()
        || !q2.y.is_finite()
        || !q3.x.is_finite()
        || !q3.y.is_finite()
    {
        return false;
    }

    let sign = if sweep >= 0.0 { 1.0 } else { -1.0 };
    let in_sector = |q: Vector| sign * q0.cross(q) >= 0.0 && sign * q.cross(q3) >= 0.0;
    if !in_sector(q1) || !in_sector(q2) {
        return false;
    }

    let rel_tol = tolerance * inv_r;
    let r_min = (1.0 - rel_tol).max(0.0);
    let r_max = 1.0 + rel_tol;
    let min_sq = r_min * r_min;
    let max_sq = r_max * r_max;

    let b = [
        q0.dot(q0),
        q0.dot(q1),
        (2.0 * q0.dot(q2) + 3.0 * q1.dot(q1)) / 5.0,
        (q0.dot(q3) + 9.0 * q1.dot(q2)) / 10.0,
        (2.0 * q1.dot(q3) + 3.0 * q2.dot(q2)) / 5.0,
        q2.dot(q3),
        q3.dot(q3),
    ];
    b.into_iter().all(|bk| bk >= min_sq && bk <= max_sq)
}

/// Checks if `cbs` points are all equal.
fn cbs_is_degenerate(cbs: &CubicBezierSegment) -> bool {
    cbs.to == cbs.from && cbs.ctrl1 == cbs.from && cbs.ctrl2 == cbs.from
}

impl FlattenWithArcs for CubicBezierSegment {
    /// Flattens a cubic Bézier segment into a series of arcs and line segments.
    ///
    /// Uses the splitting algorithm from Kaewsaiha & Dejdumrong, checking Bézier flatness and
    /// Bézier-arc tolerance analytically.
    ///
    /// <https://sci-hub.st/https://doi.org/10.1109/CGIV.2012.20>
    fn flatten_into(&self, tolerance: f64, acc: &mut Vec<ArcOrLineSegment>) {
        let is_finite = |p: Point| p.x.is_finite() && p.y.is_finite();
        if !is_finite(self.from)
            || !is_finite(self.ctrl1)
            || !is_finite(self.ctrl2)
            || !is_finite(self.to)
            || cbs_is_degenerate(self)
        {
            return;
        }
        if tolerance <= 0.0 || !tolerance.is_finite() {
            if self.to != self.from {
                acc.push(ArcOrLineSegment::Line(self.baseline()));
            }
            return;
        }
        let extent = (self.ctrl1 - self.from)
            .length()
            .max((self.ctrl2 - self.ctrl1).length())
            .max((self.to - self.ctrl2).length());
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
        if !extent.is_finite() {
            return;
        }
        // Floor tolerance at `√ε * extent` (caps subdivision at O(ε^-1/4)) and at
        // `16ε * coord_scale` (absorbs coordinate ULP quantization noise in `split()`).
        let tolerance = tolerance
            .max(SQRT_EPSILON * extent)
            .max(crate::geom::EVAL_ROUNDOFF_EPSILON * coord_scale);
        if cbs_approx_linear(self, tolerance) {
            if self.to != self.from {
                acc.push(ArcOrLineSegment::Line(self.baseline()));
            }
            return;
        }

        let mut splits: SmallVec<[f64; 4]> = SmallVec::from_slice(&[0.0]);
        splits.extend(self.inflections());
        splits.push(1.0);

        for window in splits.array_windows::<2>() {
            let inner_bezier = self.split_range(window[0]..window[1]);

            if cbs_is_degenerate(&inner_bezier) {
                continue;
            }
            if cbs_approx_linear(&inner_bezier, tolerance) {
                if inner_bezier.to != inner_bezier.from {
                    acc.push(ArcOrLineSegment::Line(inner_bezier.baseline()));
                }
                continue;
            }

            if let Some(svg_arc) =
                arc_from_three_points(inner_bezier.from, inner_bezier.sample(0.5), inner_bezier.to)
                    .filter(|svg_arc| cubic_within_arc_tolerance(&inner_bezier, svg_arc, tolerance))
            {
                acc.push(ArcOrLineSegment::Arc(svg_arc));
            } else {
                let (left, right) = inner_bezier.split(0.5);
                if left == inner_bezier || right == inner_bezier {
                    if inner_bezier.to != inner_bezier.from {
                        acc.push(ArcOrLineSegment::Line(inner_bezier.baseline()));
                    }
                    continue;
                }
                left.flatten_into(tolerance, acc);
                right.flatten_into(tolerance, acc);
            }
        }
    }
}

impl FlattenWithArcs for SvgArc {
    fn flatten_into(&self, tolerance: f64, acc: &mut Vec<ArcOrLineSegment>) {
        if !self.from.x.is_finite()
            || !self.from.y.is_finite()
            || !self.to.x.is_finite()
            || !self.to.y.is_finite()
            || !self.radii.x.is_finite()
            || !self.radii.y.is_finite()
            || !self.x_rotation.radians.is_finite()
            || self.to == self.from
        {
            return;
        } else if self.is_straight_line() {
            acc.push(ArcOrLineSegment::Line(LineSegment {
                from: self.from,
                to: self.to,
            }));
            return;
        }
        let arc = self.to_arc();
        if arc.radii.x == 0.0 || arc.radii.y == 0.0 {
            acc.push(ArcOrLineSegment::Line(LineSegment {
                from: self.from,
                to: self.to,
            }));
            return;
        }
        if arc.is_circular() {
            acc.push(ArcOrLineSegment::Arc(*self));
            return;
        }

        arc.flatten_into(tolerance, acc);
    }
}

/// Returns all parameters `t ∈ [0, 1]` where `|E(t) - target|²` has a stationary point on
/// `elliptical` (with `|sweep| < π`) via exact Weierstrass substitution `s = tan(α / 2)`.
fn distance_extrema_ts(elliptical: &Arc, target: Point) -> SmallVec<[f64; 4]> {
    let sweep = elliptical.sweep_angle.radians;
    let (sin_phi, cos_phi) = elliptical.x_rotation.sin_cos();
    let u_axis = vector(elliptical.radii.x * cos_phi, elliptical.radii.x * sin_phi);
    let v_axis = vector(-elliptical.radii.y * sin_phi, elliptical.radii.y * cos_phi);

    let theta_mid = elliptical.start_angle.radians + 0.5 * sweep;
    let (sin_m, cos_m) = theta_mid.sin_cos();
    let u_m = u_axis * cos_m + v_axis * sin_m;
    let v_m = v_axis * cos_m - u_axis * sin_m;
    let d = elliptical.center - target;

    // Extrema of |E(theta_mid + alpha) - target|^2 satisfy:
    //   a_c * cos(alpha) + b_s * sin(alpha) + d_c * (cos^2 - sin^2) + e_s * sin*cos = 0
    // Under s = tan(alpha / 2), multiplying by (1 + s^2)^2 yields an exact quartic in s.
    let a_c = d.dot(v_m);
    let b_s = -d.dot(u_m);
    let d_c = u_m.dot(v_m);
    let e_s = v_m.square_length() - u_m.square_length();

    let q0 = a_c + d_c;
    let q1 = 2.0 * (b_s + e_s);
    let q2 = -6.0 * d_c;
    let q3 = 2.0 * (b_s - e_s);
    let q4 = -a_c + d_c;

    let mut ts = SmallVec::new();
    for s in solve_quartic(q4, q3, q2, q1, q0) {
        let alpha = 2.0 * s.atan();
        let t = 0.5 + alpha / sweep;
        if (0.0..=1.0).contains(&t) {
            ts.push(t);
        }
    }
    ts
}

/// Checks whether an elliptical arc `elliptical` (with `|sweep| < π`) stays within `tolerance`
/// of a circular approximation `approx` by checking all exact stationary points of
/// `point_to_arc_dist` (radial extrema to `approx.center`, plus endpoint-clamped extrema to
/// `approx.from()` and `approx.to()`).
fn arc_within_arc_tolerance(elliptical: &Arc, approx: &Arc, tolerance: f64) -> bool {
    let r = approx.radii.x.abs();
    // Account for reflection when `rx` and `ry` have opposite signs: traversing `+dθ` then
    // winds in the opposite geometric direction from `elliptical.sweep_angle`.
    let expected_sign =
        elliptical.sweep_angle.radians * elliptical.radii.x.signum() * elliptical.radii.y.signum();
    if !r.is_finite()
        || r * EPSILON_THREE_QUARTERS > tolerance
        || approx.sweep_angle.radians.abs() >= PI
        || approx.sweep_angle.radians * expected_sign <= 0.0
    {
        return false;
    }

    let exceeds_tol = |p: Point| {
        let dist = point_to_arc_dist(p, approx);
        !dist.is_finite() || dist >= tolerance
    };

    // Check midpoint first (catches complementary-arc orientation flips in O(1)).
    if exceeds_tol(elliptical.sample(0.5)) {
        return false;
    }

    for target in [approx.center, approx.from(), approx.to()] {
        for t in distance_extrema_ts(elliptical, target) {
            if exceeds_tol(elliptical.sample(t)) {
                return false;
            }
        }
    }

    // Also check the non-smooth kink points where `E(t)` crosses the radial rays from
    // `approx.center` through `from` or `to` (where `point_to_arc_dist` switches between
    // radial distance and endpoint-clamped distance): `(E(α) - C) × ray = 0` is quadratic in s.
    let sweep = elliptical.sweep_angle.radians;
    let (sin_phi, cos_phi) = elliptical.x_rotation.sin_cos();
    let u_axis = vector(elliptical.radii.x * cos_phi, elliptical.radii.x * sin_phi);
    let v_axis = vector(-elliptical.radii.y * sin_phi, elliptical.radii.y * cos_phi);
    let theta_mid = elliptical.start_angle.radians + 0.5 * sweep;
    let (sin_m, cos_m) = theta_mid.sin_cos();
    let u_m = u_axis * cos_m + v_axis * sin_m;
    let v_m = v_axis * cos_m - u_axis * sin_m;
    let d = elliptical.center - approx.center;
    for ray in [
        approx.from() - approx.center,
        approx.to() - approx.center,
        (approx.to() - approx.from()).perp(),
    ] {
        let c0 = d.cross(ray);
        let c_cos = u_m.cross(ray);
        let c_sin = v_m.cross(ray);
        for s in solve_quadratic(c0 - c_cos, 2.0 * c_sin, c0 + c_cos) {
            let t = 0.5 + (2.0 * s.atan()) / sweep;
            if (0.0..=1.0).contains(&t) && exceeds_tol(elliptical.sample(t)) {
                return false;
            }
        }
    }
    true
}

impl FlattenWithArcs for Arc {
    fn flatten_into(&self, tolerance: f64, acc: &mut Vec<ArcOrLineSegment>) {
        if !self.center.x.is_finite()
            || !self.center.y.is_finite()
            || !self.radii.x.is_finite()
            || !self.radii.y.is_finite()
            || !self.start_angle.radians.is_finite()
            || !self.sweep_angle.radians.is_finite()
            || !self.x_rotation.radians.is_finite()
        {
            return;
        }
        // Reduce start/sweep modulo 2π so `start + sweep` cannot overflow and splitting `>= π`
        // terminates in at most 2 levels.
        let arc = super::normalize_arc_angles(self);
        let arc = &arc;
        let chord = LineSegment {
            from: arc.sample(0.0),
            to: arc.sample(1.0),
        };
        if !chord.from.x.is_finite()
            || !chord.from.y.is_finite()
            || !chord.to.x.is_finite()
            || !chord.to.y.is_finite()
            || chord.from == chord.to
        {
            return;
        }

        // Below `√ε`, `1 - cos(sweep) ≈ sweep²/2 < ε/2`, so the arc is indistinguishable from its chord.
        if tolerance <= 0.0
            || !tolerance.is_finite()
            || arc.sweep_angle.radians.abs() < SQRT_EPSILON
        {
            acc.push(ArcOrLineSegment::Line(chord));
            return;
        }
        // Split sweeps >= π before attempting a single circular fit (both for tangent
        // conditioning and so the Weierstrass parameter s = tan(alpha / 2) stays in (-1, 1)).
        if arc.sweep_angle.radians.abs() >= PI {
            let (left, right) = arc.split(0.5);
            left.flatten_into(tolerance, acc);
            right.flatten_into(tolerance, acc);
            return;
        }
        if arc.is_circular() {
            acc.push(ArcOrLineSegment::Arc(arc.to_svg_arc()));
            return;
        }
        // Exact Hausdorff distance from the elliptical arc E(θ_m + δ) = C + u_m cos(δ) + v_m sin(δ)
        // on [-α, α] (α = sweep / 2) to its chord (which is parallel to v_m):
        // - If both endpoint tangents project forward onto the chord (`|u_m·v_m| |sin α| <= |v_m|² cos α`),
        //   every point projects inside the finite chord, so the exact max distance is purely
        //   perpendicular: `2 sin²(α/2) · |u_m × v_m| / |v_m| = 2 sin²(α/2) · |rx·ry| / |v_m|`.
        // - Otherwise the arc overhangs a chord endpoint (near a skinny-ellipse tip), and we fall
        //   back to the conservative radial bound `2 sin²(α/2) · |u_m|`.
        let max_radius = arc.radii.x.abs().max(arc.radii.y.abs());
        let coord_scale = arc.center.x.abs().max(arc.center.y.abs()).max(max_radius);
        let tolerance = tolerance
            .max(SQRT_EPSILON * max_radius)
            .max(crate::geom::EVAL_ROUNDOFF_EPSILON * coord_scale);
        let mid = arc.sample(0.5);
        let (sin_m, cos_m) = (arc.start_angle.radians + 0.5 * arc.sweep_angle.radians).sin_cos();
        let rx = arc.radii.x.abs();
        let ry = arc.radii.y.abs();
        let v_len = (rx * sin_m).hypot(ry * cos_m);
        let (sin_half, cos_half) = (0.5 * arc.sweep_angle.radians).sin_cos();
        let sin_quarter = (arc.sweep_angle.radians * 0.25).sin();
        let sagitta_factor = 2.0 * sin_quarter * sin_quarter;

        // Check `|u_m · v_m| · |sin α| <= |v_m|² · cos α` in overflow-free normalized form.
        let no_overhang = if v_len > 0.0 && cos_half > 0.0 {
            let ux_n = (rx / v_len) * cos_m;
            let uy_n = (ry / v_len) * sin_m;
            let vx_n = -(rx / v_len) * sin_m;
            let vy_n = (ry / v_len) * cos_m;
            let uv_norm = (ux_n * vx_n + uy_n * vy_n).abs();
            uv_norm * sin_half.abs() <= cos_half
        } else {
            false
        };
        let chord_height = if no_overhang {
            let (min_r, max_r) = if rx <= ry { (rx, ry) } else { (ry, rx) };
            min_r * (max_r / v_len)
        } else {
            (rx * cos_m).hypot(ry * sin_m)
        };
        // Group `2.0 * sin²` first (<= 1.0 for |sweep| < π) so `chord_height` near `f64::MAX` cannot overflow.
        let max_chord_error = chord_height * sagitta_factor;
        if max_chord_error < tolerance {
            acc.push(ArcOrLineSegment::Line(chord));
            return;
        }
        if let Some(svg_arc) =
            arc_from_three_points(chord.from, mid, chord.to).filter(|approx_svg_arc| {
                arc_within_arc_tolerance(arc, &approx_svg_arc.to_arc(), tolerance)
            })
        {
            acc.push(ArcOrLineSegment::Arc(svg_arc));
        } else {
            let (left, right) = arc.split(0.5);
            left.flatten_into(tolerance, acc);
            right.flatten_into(tolerance, acc);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts;

    use hegel::TestCase;

    use super::{ArcOrLineSegment, FlattenWithArcs};
    use crate::geom::{
        primitives::{Box2D, Point},
        test_generators::{coord, open_cubic_bezier, svg_arc},
        traits::ParamCurve,
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-100.0, -100.0), Point::new(100.0, 100.0));

    impl ArcOrLineSegment {
        fn from(&self) -> Point {
            match self {
                Self::Arc(svg_arc) => svg_arc.from,
                Self::Line(line_segment) => line_segment.from,
            }
        }

        fn to(&self) -> Point {
            match self {
                Self::Arc(svg_arc) => svg_arc.to,
                Self::Line(line_segment) => line_segment.to,
            }
        }
    }

    use super::super::tests::point_to_curve_dist;

    /// Two-sided Hausdorff distance between `curve` and the flattened arc/line `segments`.
    fn approx_max_deviation(curve: &impl ParamCurve, segments: &[ArcOrLineSegment]) -> f64 {
        const MAX_SAMPLES: usize = 200;
        let ref_pts: Vec<(f64, Point)> = (0..=MAX_SAMPLES)
            .map(|step| {
                let t = step as f64 / MAX_SAMPLES as f64;
                (t, curve.sample(t))
            })
            .collect();

        // Forward direction: curve -> emitted segments.
        let forward = ref_pts
            .iter()
            .map(|&(_, sample_point)| {
                segments
                    .iter()
                    .map(|segment| match segment {
                        ArcOrLineSegment::Arc(svg_arc) => {
                            let arc = svg_arc.to_arc();
                            let from_center = sample_point - arc.center;
                            let sweep_radians = arc.sweep_angle.radians;
                            let angle_from_start = (from_center.y.atan2(from_center.x)
                                - arc.x_rotation.radians
                                - arc.start_angle.radians)
                                .rem_euclid(consts::TAU);
                            let projected_t = if sweep_radians >= 0.0 {
                                angle_from_start / sweep_radians
                            } else {
                                (angle_from_start - consts::TAU) / sweep_radians
                            };
                            [0.0, 1.0, projected_t.clamp(0.0, 1.0)]
                                .map(|arc_t| (sample_point - arc.sample(arc_t)).length())
                                .into_iter()
                                .fold(f64::INFINITY, f64::min)
                        }
                        ArcOrLineSegment::Line(line) => {
                            (line.closest_point(sample_point) - sample_point).length()
                        }
                    })
                    .fold(f64::INFINITY, f64::min)
            })
            .fold(0.0_f64, f64::max);

        // Reverse direction: emitted segments -> curve (catches flipped large_arc/sweep flags
        // and any stray bulge outside tolerance).
        let stride = (segments.len() / MAX_SAMPLES).max(1);
        let mut reverse = 0.0_f64;
        for (idx, segment) in segments.iter().enumerate() {
            if idx % stride != 0 {
                continue;
            }
            match segment {
                ArcOrLineSegment::Arc(svg_arc) => {
                    let arc = svg_arc.to_arc();
                    for t in [0.25, 0.5, 0.75] {
                        reverse = reverse.max(point_to_curve_dist(curve, &ref_pts, arc.sample(t)));
                    }
                }
                ArcOrLineSegment::Line(line) => {
                    reverse = reverse.max(point_to_curve_dist(
                        curve,
                        &ref_pts,
                        line.from.lerp(line.to, 0.5),
                    ));
                }
            }
        }
        forward.max(reverse)
    }

    #[hegel::test]
    fn flattened_arcs_within_tolerance_and_continuous(tc: TestCase) {
        let cbs = tc.draw(open_cubic_bezier(BOUNDS, 1e-3));

        let tolerance = tc.draw(coord(1e-3, 1.0));
        let segments = FlattenWithArcs::flattened(&cbs, tolerance);
        tc.event_value("flatten_arcs/segment_count", segments.len() as f64);
        if segments
            .iter()
            .any(|s| matches!(s, ArcOrLineSegment::Arc(_)))
        {
            tc.event("flatten_arcs/emitted_arc");
        }
        if segments
            .iter()
            .any(|s| matches!(s, ArcOrLineSegment::Line(_)))
        {
            tc.event("flatten_arcs/emitted_line");
        }
        let [first, ..] = segments.as_slice() else {
            panic!("flattening emits at least one segment");
        };

        let first_start = first.from();
        let last_end = segments.last().unwrap().to();
        assert_eq!(first_start, cbs.from);
        assert_eq!(last_end, cbs.to);

        for [a, b] in segments.array_windows::<2>() {
            let prev_end = a.to();
            let next_start = b.from();
            assert_eq!(prev_end, next_start);
        }

        let dist = approx_max_deviation(&cbs, &segments);
        assert!(
            dist <= tolerance,
            "Hausdorff distance {dist} exceeds tolerance {tolerance}"
        );
    }

    #[hegel::test]
    fn flattened_svg_arc_preserves_endpoints_and_continuity(tc: TestCase) {
        let arc = tc.draw(svg_arc(BOUNDS));
        let tolerance = tc.draw(coord(1e-3, 1.0));

        let segments = FlattenWithArcs::flattened(&arc, tolerance);
        tc.event_value("flatten_svg_arc/segment_count", segments.len() as f64);
        let [first, ..] = segments.as_slice() else {
            panic!("arc flattening must emit at least one segment");
        };

        let raw_arc = arc.to_arc();
        let first_start = first.from();
        let last_end = segments.last().unwrap().to();
        assert!(
            (first_start - arc.from).length() < 1e-8,
            "start mismatch: got {first_start:?}, expected {:?}",
            arc.from
        );
        assert!(
            (last_end - arc.to).length() < 1e-8,
            "end mismatch: got {last_end:?}, expected {:?}",
            arc.to
        );

        for [a, b] in segments.array_windows::<2>() {
            let prev_end = a.to();
            let next_start = b.from();
            assert!(
                (prev_end - next_start).length() < 1e-12,
                "discontinuity {prev_end:?} -> {next_start:?}"
            );
        }

        let dist = approx_max_deviation(&raw_arc, &segments);
        assert!(
            dist <= tolerance,
            "Hausdorff distance {dist} exceeds tolerance {tolerance}; raw_arc={raw_arc:?}, segments={segments:?}"
        );
    }
}
