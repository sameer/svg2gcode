//! Approximate Bézier curves and elliptical arcs with circular arcs and line segments.

use std::f64::consts::{PI, TAU};

use smallvec::SmallVec;

use crate::geom::{
    CROSS_ROUNDOFF_EPSILON, EPS_POW_3_4, SAMPLE_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{
        Arc, ArcFlags, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc,
        roots::{solve_quadratic, solve_quartic_on},
    },
    primitives::{Angle, Point, Vector, diff_of_products, vector},
    traits::ParamCurve,
};

/// Coordinate-quantization tolerance floor for `split_range` + `sample` (`10·ε`).
const FLATTEN_COORD_ROUNDOFF: f64 = 2.0 * SAMPLE_ROUNDOFF_EPSILON;

/// A single output primitive produced by [`FlattenWithArcs`].
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum ArcOrLineSegment {
    /// A circular [`SvgArc`] approximation segment.
    Arc(SvgArc),
    /// A straight [`LineSegment`] approximation segment.
    Line(LineSegment),
}

impl Arc {
    /// Calculates the distance from `p` to the nearest point on this *circular* arc
    /// (assumes `self.radii.x.abs() == self.radii.y.abs()`).
    fn circular_distance_to_point(&self, p: Point) -> f64 {
        let from_center = p - self.center;
        let angle = from_center.y.atan2(from_center.x);
        let sweep = self.sweep_angle.radians;
        let delta = (angle - self.x_rotation.radians - self.start_angle.radians).rem_euclid(TAU);
        let projected_t = if sweep >= 0.0 {
            delta / sweep
        } else {
            (delta - TAU) / sweep
        };
        [0.0, 1.0, projected_t.clamp(0.0, 1.0)]
            .into_iter()
            .map(|t| (self.sample(t) - p).length())
            .fold(f64::INFINITY, f64::min)
    }
}

impl SvgArc {
    /// Constructs the unique circular [`SvgArc`] passing through `from`, `mid`, and `to`
    /// (3-point circumcircle), or `None` if the three points are collinear or degenerate.
    fn from_three_points(from: Point, mid: Point, to: Point) -> Option<Self> {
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
        if cross.abs() <= CROSS_ROUNDOFF_EPSILON * (u_len * inv_scale) * (v_len * inv_scale) {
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

        Some(Self {
            from,
            to,
            radii: Vector::splat(radius),
            x_rotation: Angle::zero(),
            flags,
        })
    }
}

/// Approximates a 2D curve by a continuous sequence of circular arcs and line segments
/// whose Hausdorff distance from the true curve is at most the effective tolerance
/// `max(tolerance, √ε · extent, 16ε · coord_scale)` (the IEEE-754 conditioning floor).
/// Non-positive or non-finite tolerances fall back to the direct chord/baseline.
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

/// Result of attempting to approximate a curve sub-span by a single line or circular arc.
#[derive(Copy, Clone)]
enum FitResult {
    /// Span fits within tolerance and emits a non-degenerate segment.
    Emit(ArcOrLineSegment),
    /// Span fits within tolerance and collapsed to a single point (`from == to`).
    ZeroLength,
    /// Span exceeds tolerance and must be subdivided.
    NeedsSplit,
}

impl FitResult {
    #[inline]
    const fn fits(self) -> bool {
        !matches!(self, Self::NeedsSplit)
    }

    #[inline]
    fn push_snapped_into(self, from: Point, to: Point, out: &mut Vec<ArcOrLineSegment>) {
        if let Self::Emit(mut seg) = self {
            if from == to {
                return;
            }
            match &mut seg {
                ArcOrLineSegment::Arc(a) => {
                    a.from = from;
                    a.to = to;
                }
                ArcOrLineSegment::Line(l) => {
                    l.from = from;
                    l.to = to;
                }
            }
            out.push(seg);
        }
    }
}

/// Flattens a single inflection-free / `< π` curve span using symmetric outside-in bidirectional
/// greedy marching with certified `try_fit`:
/// - Advances inward from both `t_lo = 0` and `t_hi = 1` simultaneously via a two-phase search
///   (exponential shrink until first fit, then 8-step bisection refinement for ~0.4% relative step
///   accuracy even on ultra-sharp `10⁶:1` tips).
/// - When left and right steps overlap, splits symmetrically at `midpoint(r_ok, l_ok)` into 2
///   balanced segments; when they leave a narrow centered gap, tries 3 equal thirds to avoid
///   pinched middle slivers.
/// - Preserves exact reversal symmetry (`flatten(C.reversed()) ≈ flatten(C).reversed()`) and
///   mirror symmetry while matching greedy forward marching's segment count.
fn outside_in_flatten<C: ParamCurve>(
    curve: &C,
    tolerance: f64,
    try_fit: impl Fn(&C, f64) -> FitResult,
    acc: &mut Vec<ArcOrLineSegment>,
) {
    const REFINE_ITERS: usize = 8;

    let mut left_segs = Vec::new();
    let mut right_segs = Vec::new();
    let mut t_lo = 0.0_f64;
    let mut t_hi = 1.0_f64;

    while t_lo < t_hi {
        let rem = curve.split_range(t_lo..t_hi);
        let whole = try_fit(&rem, tolerance);
        if whole.fits() {
            whole.push_snapped_into(curve.sample(t_lo), curve.sample(t_hi), &mut left_segs);
            break;
        }

        // Forward search from `t_lo`: Phase A shrinks until a fitting step is found;
        // Phase B refines `[l_ok, l_bad]` for 0.4% relative step accuracy.
        let mut l_ok = t_lo;
        let mut l_bad = t_hi;
        let mut best_left = FitResult::NeedsSplit;
        let mut probe = t_hi;
        loop {
            let mid = f64::midpoint(t_lo, probe);
            if mid <= t_lo || mid >= probe {
                break;
            }
            let fit = try_fit(&curve.split_range(t_lo..mid), tolerance);
            if fit.fits() {
                l_ok = mid;
                l_bad = probe;
                best_left = fit;
                break;
            }
            probe = mid;
        }
        if best_left.fits() {
            for _ in 0..REFINE_ITERS {
                let mid = f64::midpoint(l_ok, l_bad);
                if mid <= l_ok || mid >= l_bad {
                    break;
                }
                let fit = try_fit(&curve.split_range(t_lo..mid), tolerance);
                if fit.fits() {
                    l_ok = mid;
                    best_left = fit;
                } else {
                    l_bad = mid;
                }
            }
        }

        // Backward search from `t_hi` (exact mirror of the forward search).
        let mut r_ok = t_hi;
        let mut r_bad = t_lo;
        let mut best_right = FitResult::NeedsSplit;
        let mut r_probe = t_lo;
        loop {
            let mid = f64::midpoint(r_probe, t_hi);
            if mid <= r_probe || mid >= t_hi {
                break;
            }
            let fit = try_fit(&curve.split_range(mid..t_hi), tolerance);
            if fit.fits() {
                r_ok = mid;
                r_bad = r_probe;
                best_right = fit;
                break;
            }
            r_probe = mid;
        }
        if best_right.fits() {
            for _ in 0..REFINE_ITERS {
                let mid = f64::midpoint(r_bad, r_ok);
                if mid <= r_bad || mid >= r_ok {
                    break;
                }
                let fit = try_fit(&curve.split_range(mid..t_hi), tolerance);
                if fit.fits() {
                    r_ok = mid;
                    best_right = fit;
                } else {
                    r_bad = mid;
                }
            }
        }

        // Case 1: Left and right steps overlap -> split symmetrically into 2 balanced segments.
        if best_left.fits() && best_right.fits() && l_ok >= r_ok {
            let split = f64::midpoint(r_ok, l_ok);
            let f1 = try_fit(&curve.split_range(t_lo..split), tolerance);
            let f2 = try_fit(&curve.split_range(split..t_hi), tolerance);
            if f1.fits() && f2.fits() {
                let p_split = curve.sample(split);
                f1.push_snapped_into(curve.sample(t_lo), p_split, &mut left_segs);
                f2.push_snapped_into(p_split, curve.sample(t_hi), &mut right_segs);
                break;
            }
        }

        // Case 2: Narrow centered gap -> try 3 equal thirds to avoid a pinched middle sliver.
        if best_left.fits() && best_right.fits() && l_ok < r_ok {
            let gap = r_ok - l_ok;
            let min_side = (l_ok - t_lo).min(t_hi - r_ok);
            if gap < 0.25 * min_side {
                let third = (t_hi - t_lo) / 3.0;
                let m1 = t_lo + third;
                let m2 = t_hi - third;
                if m1 > t_lo && m2 > m1 && m2 < t_hi {
                    let f1 = try_fit(&curve.split_range(t_lo..m1), tolerance);
                    let f2 = try_fit(&curve.split_range(m1..m2), tolerance);
                    let f3 = try_fit(&curve.split_range(m2..t_hi), tolerance);
                    if f1.fits() && f2.fits() && f3.fits() {
                        let p1 = curve.sample(m1);
                        let p2 = curve.sample(m2);
                        f1.push_snapped_into(curve.sample(t_lo), p1, &mut left_segs);
                        f2.push_snapped_into(p1, p2, &mut left_segs);
                        f3.push_snapped_into(p2, curve.sample(t_hi), &mut right_segs);
                        break;
                    }
                }
            }
        }

        // Case 3: Advance inward symmetrically (or whichever side made progress).
        if best_left.fits() && best_right.fits() && l_ok < r_ok {
            best_left.push_snapped_into(curve.sample(t_lo), curve.sample(l_ok), &mut left_segs);
            best_right.push_snapped_into(curve.sample(r_ok), curve.sample(t_hi), &mut right_segs);
            t_lo = l_ok;
            t_hi = r_ok;
        } else if best_left.fits() && l_ok > t_lo {
            best_left.push_snapped_into(curve.sample(t_lo), curve.sample(l_ok), &mut left_segs);
            t_lo = l_ok;
        } else if best_right.fits() && r_ok < t_hi {
            best_right.push_snapped_into(curve.sample(r_ok), curve.sample(t_hi), &mut right_segs);
            t_hi = r_ok;
        } else {
            // ULP floor fallback: emit direct chord on remaining un-splittable span.
            let from = curve.sample(t_lo);
            let to = curve.sample(t_hi);
            if from != to {
                left_segs.push(ArcOrLineSegment::Line(LineSegment { from, to }));
            }
            break;
        }
    }

    acc.extend(left_segs);
    acc.extend(right_segs.into_iter().rev());
}

impl QuadraticBezierSegment {
    /// Returns whether this QBS lies within `tolerance` of its finite baseline.
    ///
    /// For `Q(t) = (1-t)²·from + 2t(1-t)·ctrl + t²·to`, letting `x` be the closest point on the
    /// baseline to `ctrl`, `dist(Q(t), baseline) <= 2t(1-t)·||ctrl - x|| <= 0.5·||ctrl - x||`
    /// (sharp at `t = 0.5`).
    fn approx_linear(&self, tolerance: f64) -> bool {
        if !tolerance.is_finite() || tolerance <= 0.0 {
            return false;
        }
        let baseline = self.baseline();
        let limit = tolerance * 2.0;
        if limit.is_infinite() {
            return true;
        }
        let limit_sq = limit * limit;
        let base_sq = baseline.square_length();
        if !base_sq.is_finite() || !limit_sq.is_finite() {
            let base_vec = baseline.to_vector();
            let base_len = base_vec.length();
            let dist = if base_len == 0.0 {
                (self.ctrl - self.from).length()
            } else {
                let dir = base_vec / base_len;
                let proj = (self.ctrl - self.from).dot(dir).clamp(0.0, base_len);
                (self.from + dir * proj - self.ctrl).length()
            };
            return dist <= limit;
        }
        let dist_sq = if base_sq == 0.0 {
            (self.ctrl - self.from).square_length()
        } else {
            (baseline.closest_point(self.ctrl) - self.ctrl).square_length()
        };
        dist_sq <= limit_sq
    }

    /// Verifies that this QBS lies within `tolerance` of circular `svg_arc` using an exact
    /// degree-4 Bernstein radial certificate tightened by 2-level scalar de Casteljau halving.
    fn within_arc_tolerance(&self, svg_arc: &SvgArc, tolerance: f64) -> bool {
        let arc = svg_arc.to_arc();
        let sweep = arc.sweep_angle.radians;
        if !arc.center.x.is_finite() || !arc.center.y.is_finite() || sweep.abs() >= PI {
            return false;
        }

        let r = arc.radii.x.abs();
        if r == 0.0 || !r.is_finite() || r * EPS_POW_3_4 > tolerance {
            return false;
        }
        let inv_r = 1.0 / r;
        let q0 = (self.from - arc.center) * inv_r;
        let q1 = (self.ctrl - arc.center) * inv_r;
        let q2 = (self.to - arc.center) * inv_r;
        if !q0.x.is_finite()
            || !q0.y.is_finite()
            || !q1.x.is_finite()
            || !q1.y.is_finite()
            || !q2.x.is_finite()
            || !q2.y.is_finite()
        {
            return false;
        }

        let sign = if sweep >= 0.0 { 1.0 } else { -1.0 };
        if sign * q0.cross(q1) < 0.0 || sign * q1.cross(q2) < 0.0 {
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
            (q0.dot(q2) + 2.0 * q1.dot(q1)) / 3.0,
            q1.dot(q2),
            q2.dot(q2),
        ];
        fn bernstein4_in_range(c: [f64; 5], min_sq: f64, max_sq: f64, depth: u8) -> bool {
            if c.into_iter().all(|bk| bk >= min_sq && bk <= max_sq) {
                return true;
            }
            let [b0, b1, b2, b3, b4] = c;
            if depth == 0 || b0 < min_sq || b0 > max_sq || b4 < min_sq || b4 > max_sq {
                return false;
            }
            let m = f64::midpoint;
            let c0 = m(b0, b1);
            let c1 = m(b1, b2);
            let c2 = m(b2, b3);
            let c3 = m(b3, b4);

            let d0 = m(c0, c1);
            let d1 = m(c1, c2);
            let d2 = m(c2, c3);

            let e0 = m(d0, d1);
            let e1 = m(d1, d2);

            let mid = m(e0, e1);

            let left = [b0, c0, d0, e0, mid];
            let right = [mid, e1, d2, c3, b4];
            bernstein4_in_range(left, min_sq, max_sq, depth - 1)
                && bernstein4_in_range(right, min_sq, max_sq, depth - 1)
        }
        bernstein4_in_range(b, min_sq, max_sq, 2)
    }

    fn is_degenerate(&self) -> bool {
        self.to == self.from && self.ctrl == self.from
    }

    fn try_fit(&self, tolerance: f64) -> FitResult {
        if self.is_degenerate() {
            return FitResult::ZeroLength;
        }
        if self.approx_linear(tolerance) {
            return if self.to == self.from {
                FitResult::ZeroLength
            } else {
                FitResult::Emit(ArcOrLineSegment::Line(self.baseline()))
            };
        }
        if let Some(svg_arc) = SvgArc::from_three_points(self.from, self.sample(0.5), self.to)
            .filter(|svg_arc| self.within_arc_tolerance(svg_arc, tolerance))
        {
            FitResult::Emit(ArcOrLineSegment::Arc(svg_arc))
        } else {
            FitResult::NeedsSplit
        }
    }
}

impl FlattenWithArcs for QuadraticBezierSegment {
    /// Flattens a quadratic Bézier segment into circular arcs and line segments using exact
    /// degree-4 Bernstein radial certification and symmetric outside-in marching.
    fn flatten_into(&self, tolerance: f64, acc: &mut Vec<ArcOrLineSegment>) {
        let is_finite = |p: Point| p.x.is_finite() && p.y.is_finite();
        if !is_finite(self.from)
            || !is_finite(self.ctrl)
            || !is_finite(self.to)
            || self.is_degenerate()
        {
            return;
        }
        if tolerance <= 0.0 || !tolerance.is_finite() {
            if self.to != self.from {
                acc.push(ArcOrLineSegment::Line(self.baseline()));
            }
            return;
        }
        let extent = (self.ctrl - self.from)
            .length()
            .max((self.to - self.ctrl).length());
        let coord_scale = self
            .from
            .x
            .abs()
            .max(self.from.y.abs())
            .max(self.ctrl.x.abs())
            .max(self.ctrl.y.abs())
            .max(self.to.x.abs())
            .max(self.to.y.abs());
        if !extent.is_finite() {
            return;
        }
        let tolerance = tolerance
            .max(SQRT_EPSILON * extent)
            .max(FLATTEN_COORD_ROUNDOFF * coord_scale);
        outside_in_flatten(self, tolerance, Self::try_fit, acc);
    }
}

impl CubicBezierSegment {
    /// Returns whether this CBS lies within `tolerance` of its baseline.
    pub(super) fn approx_linear(&self, tolerance: f64) -> bool {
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
        // So we arrive at the conservative upper bound:
        // dist(B(t), baseline) <= 0.75 * max(||ctrl1 - x||, ||ctrl2 - y||)
        // which is satisfied whenever both ||ctrl1 - x|| <= (4/3)*tol and ||ctrl2 - y|| <= (4/3)*tol.
        if !tolerance.is_finite() || tolerance <= 0.0 {
            return false;
        }
        let baseline = self.baseline();
        let limit = tolerance * (4.0 / 3.0);
        if limit.is_infinite() {
            // `tolerance > 0.75 * f64::MAX`: any finite CBS is within tolerance of its baseline.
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
                    (p - self.from).length()
                } else {
                    let dir = base_vec / base_len;
                    let proj = (p - self.from).dot(dir).clamp(0.0, base_len);
                    (self.from + dir * proj - p).length()
                }
            };
            return dist(self.ctrl1) <= limit && dist(self.ctrl2) <= limit;
        }

        let dist_sq = |p: Point| {
            if base_sq == 0.0 {
                // Chord is actually a single point
                (p - self.from).square_length()
            } else {
                (baseline.closest_point(p) - p).square_length()
            }
        };

        dist_sq(self.ctrl1) <= limit_sq && dist_sq(self.ctrl2) <= limit_sq
    }

    /// Verifies that this CBS lies within `tolerance` of `svg_arc`.
    fn within_arc_tolerance(&self, svg_arc: &SvgArc, tolerance: f64) -> bool {
        let arc = svg_arc.to_arc();
        let sweep = arc.sweep_angle.radians;
        if !arc.center.x.is_finite() || !arc.center.y.is_finite() || sweep.abs() >= PI {
            return false;
        }

        let r = arc.radii.x.abs();
        // Reject near-straight arcs where `r * ε^(3/4)` exceeds `tolerance` (leaving `ε^(1/4)`
        // headroom above `r² * ε` roundoff in `q·q`, so they split and emit as line segments instead).
        if r == 0.0 || !r.is_finite() || r * EPS_POW_3_4 > tolerance {
            return false;
        }
        // Normalize vectors by `r` so `q_i · q_j` and `q_0 × q_i` are O(1) and never overflow/underflow.
        let inv_r = 1.0 / r;
        let q0 = (self.from - arc.center) * inv_r;
        let q1 = (self.ctrl1 - arc.center) * inv_r;
        let q2 = (self.ctrl2 - arc.center) * inv_r;
        let q3 = (self.to - arc.center) * inv_r;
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
        // Tighten the degree-6 Bernstein convex-hull certificate via up to 2 scalar de Casteljau
        // halvings (4×–16× tighter bounds with zero extra geometric splits).
        fn bernstein6_in_range(c: [f64; 7], min_sq: f64, max_sq: f64, depth: u8) -> bool {
            if c.into_iter().all(|bk| bk >= min_sq && bk <= max_sq) {
                return true;
            }
            let [b0, b1, b2, b3, b4, b5, b6] = c;
            // Endpoint values are exact polynomial values: if either exceeds bounds, fail early.
            if depth == 0 || b0 < min_sq || b0 > max_sq || b6 < min_sq || b6 > max_sq {
                return false;
            }
            let m = f64::midpoint;
            let c0 = m(b0, b1);
            let c1 = m(b1, b2);
            let c2 = m(b2, b3);
            let c3 = m(b3, b4);
            let c4 = m(b4, b5);
            let c5 = m(b5, b6);

            let d0 = m(c0, c1);
            let d1 = m(c1, c2);
            let d2 = m(c2, c3);
            let d3 = m(c3, c4);
            let d4 = m(c4, c5);

            let e0 = m(d0, d1);
            let e1 = m(d1, d2);
            let e2 = m(d2, d3);
            let e3 = m(d3, d4);

            let f0 = m(e0, e1);
            let f1 = m(e1, e2);
            let f2 = m(e2, e3);

            let g0 = m(f0, f1);
            let g1 = m(f1, f2);

            let mid = m(g0, g1);

            let left = [b0, c0, d0, e0, f0, g0, mid];
            let right = [mid, g1, f2, e3, d4, c5, b6];
            bernstein6_in_range(left, min_sq, max_sq, depth - 1)
                && bernstein6_in_range(right, min_sq, max_sq, depth - 1)
        }
        bernstein6_in_range(b, min_sq, max_sq, 2)
    }

    /// Checks if all control points of this CBS are equal.
    fn is_degenerate(&self) -> bool {
        self.to == self.from && self.ctrl1 == self.from && self.ctrl2 == self.from
    }

    fn try_fit(&self, tolerance: f64) -> FitResult {
        if self.is_degenerate() {
            return FitResult::ZeroLength;
        }
        if self.approx_linear(tolerance) {
            return if self.to == self.from {
                FitResult::ZeroLength
            } else {
                FitResult::Emit(ArcOrLineSegment::Line(self.baseline()))
            };
        }
        if let Some(svg_arc) = SvgArc::from_three_points(self.from, self.sample(0.5), self.to)
            .filter(|svg_arc| self.within_arc_tolerance(svg_arc, tolerance))
        {
            FitResult::Emit(ArcOrLineSegment::Arc(svg_arc))
        } else {
            FitResult::NeedsSplit
        }
    }
}

impl FlattenWithArcs for CubicBezierSegment {
    /// Flattens a cubic Bézier segment into circular arcs and line segments, splitting at
    /// inflection points and marching each monotone sub-span symmetrically outside-in using
    /// certified linearity and degree-6 Bernstein radial bounds.
    fn flatten_into(&self, tolerance: f64, acc: &mut Vec<ArcOrLineSegment>) {
        let is_finite = |p: Point| p.x.is_finite() && p.y.is_finite();
        if !is_finite(self.from)
            || !is_finite(self.ctrl1)
            || !is_finite(self.ctrl2)
            || !is_finite(self.to)
            || self.is_degenerate()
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
        // `16ε * coord_scale` (absorbs coordinate ULP quantization noise in `split_range()`).
        let tolerance = tolerance
            .max(SQRT_EPSILON * extent)
            .max(FLATTEN_COORD_ROUNDOFF * coord_scale);
        if self.approx_linear(tolerance) {
            if self.to != self.from {
                acc.push(ArcOrLineSegment::Line(self.baseline()));
            }
            return;
        }

        let mut splits: SmallVec<[f64; 4]> = SmallVec::from_slice(&[0.0]);
        splits.extend(self.inflections());
        splits.push(1.0);

        for window in splits.array_windows::<2>() {
            let inner_cbs = self.split_range(window[0]..window[1]);
            outside_in_flatten(&inner_cbs, tolerance, Self::try_fit, acc);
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

        let start_idx = acc.len();
        arc.flatten_into(tolerance, acc);
        if acc.len() > start_idx {
            if let Some(first) = acc.get_mut(start_idx) {
                match first {
                    ArcOrLineSegment::Arc(a) => a.from = self.from,
                    ArcOrLineSegment::Line(l) => l.from = self.from,
                }
            }
            if let Some(last) = acc.last_mut() {
                match last {
                    ArcOrLineSegment::Arc(a) => a.to = self.to,
                    ArcOrLineSegment::Line(l) => l.to = self.to,
                }
            }
        }
    }
}

impl Arc {
    /// Returns all parameters `t ∈ [0, 1]` where `|E(t) - target|²` has a stationary point on
    /// this arc (with `|sweep| < π`) via exact Weierstrass substitution `s = tan(α / 2)`.
    fn distance_extrema_params(&self, target: Point) -> SmallVec<[f64; 4]> {
        let sweep = self.sweep_angle.radians;
        let (sin_phi, cos_phi) = self.x_rotation.sin_cos();
        let u_axis = vector(self.radii.x * cos_phi, self.radii.x * sin_phi);
        let v_axis = vector(-self.radii.y * sin_phi, self.radii.y * cos_phi);

        let theta_mid = self.start_angle.radians + 0.5 * sweep;
        let (sin_m, cos_m) = theta_mid.sin_cos();
        let u_m = u_axis * cos_m + v_axis * sin_m;
        let v_m = v_axis * cos_m - u_axis * sin_m;
        let d = self.center - target;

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

        let s_bound = (0.25 * sweep.abs()).tan() + SQRT_EPSILON;
        let mut ts = SmallVec::new();
        for s in solve_quartic_on(q4, q3, q2, q1, q0, -s_bound, s_bound) {
            let alpha = 2.0 * s.atan();
            let t = 0.5 + alpha / sweep;
            if (0.0..=1.0).contains(&t) {
                ts.push(t);
            }
        }
        ts
    }

    /// Checks whether this elliptical arc (with `|sweep| < π`) stays within `tolerance` of a
    /// circular approximation `approx` by checking all exact stationary points of
    /// [`Self::circular_distance_to_point`] (radial extrema to `approx.center`, plus endpoint-clamped
    /// extrema to `approx.from()` and `approx.to()`).
    fn within_arc_tolerance(&self, approx: &Self, tolerance: f64) -> bool {
        let r = approx.radii.x.abs();
        // Account for reflection when `rx` and `ry` have opposite signs: traversing `+dθ` then
        // winds in the opposite geometric direction from `self.sweep_angle`.
        let expected_sign =
            self.sweep_angle.radians * self.radii.x.signum() * self.radii.y.signum();
        if !r.is_finite()
            || r * EPS_POW_3_4 > tolerance
            || approx.sweep_angle.radians.abs() >= PI
            || approx.sweep_angle.radians * expected_sign <= 0.0
        {
            return false;
        }

        let exceeds_tol = |p: Point| {
            let dist = approx.circular_distance_to_point(p);
            !dist.is_finite() || dist >= tolerance
        };

        // Check midpoint first (catches complementary-arc orientation flips in O(1)).
        if exceeds_tol(self.sample(0.5)) {
            return false;
        }

        for target in [approx.center, approx.from(), approx.to()] {
            for t in self.distance_extrema_params(target) {
                if exceeds_tol(self.sample(t)) {
                    return false;
                }
            }
        }

        // Also check the non-smooth kink points where `E(t)` crosses the radial rays from
        // `approx.center` through `from` or `to` (where `circular_distance_to_point` switches
        // between radial distance and endpoint-clamped distance): `(E(α) - C) × ray = 0` is
        // quadratic in s.
        let sweep = self.sweep_angle.radians;
        let (sin_phi, cos_phi) = self.x_rotation.sin_cos();
        let u_axis = vector(self.radii.x * cos_phi, self.radii.x * sin_phi);
        let v_axis = vector(-self.radii.y * sin_phi, self.radii.y * cos_phi);
        let theta_mid = self.start_angle.radians + 0.5 * sweep;
        let (sin_m, cos_m) = theta_mid.sin_cos();
        let u_m = u_axis * cos_m + v_axis * sin_m;
        let v_m = v_axis * cos_m - u_axis * sin_m;
        let d = self.center - approx.center;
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
                if (0.0..=1.0).contains(&t) && exceeds_tol(self.sample(t)) {
                    return false;
                }
            }
        }
        true
    }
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
        // terminates in at most 3 levels (for folded sweeps `< 4π`).
        let arc = self.with_normalized_angles();
        let arc = &arc;
        // Split sweeps >= π before checking `chord.from == chord.to`, so full-turn `2π` arcs
        // (whose start and end points coincide) are split rather than dropped, and so the
        // Weierstrass parameter `s = tan(alpha / 2)` stays in `(-1, 1)`.
        if arc.sweep_angle.radians.abs() >= PI {
            if tolerance <= 0.0 || !tolerance.is_finite() {
                let chord = LineSegment {
                    from: arc.sample(0.0),
                    to: arc.sample(1.0),
                };
                if chord.from.x.is_finite()
                    && chord.from.y.is_finite()
                    && chord.to.x.is_finite()
                    && chord.to.y.is_finite()
                    && chord.from != chord.to
                {
                    acc.push(ArcOrLineSegment::Line(chord));
                }
                return;
            }
            let (left, right) = arc.split(0.5);
            let left_start = acc.len();
            left.flatten_into(tolerance, acc);
            let right_start = acc.len();
            right.flatten_into(tolerance, acc);
            if right_start > left_start && acc.len() > right_start {
                let join = arc.sample(0.5);
                let (left_slice, right_slice) = acc.split_at_mut(right_start);
                if let (Some(prev), Some(next)) = (left_slice.last_mut(), right_slice.first_mut()) {
                    let (prev_from, next_to) = (
                        match *prev {
                            ArcOrLineSegment::Arc(a) => a.from,
                            ArcOrLineSegment::Line(l) => l.from,
                        },
                        match *next {
                            ArcOrLineSegment::Arc(a) => a.to,
                            ArcOrLineSegment::Line(l) => l.to,
                        },
                    );
                    if prev_from != join && next_to != join {
                        match prev {
                            ArcOrLineSegment::Arc(a) => a.to = join,
                            ArcOrLineSegment::Line(l) => l.to = join,
                        }
                        match next {
                            ArcOrLineSegment::Arc(a) => a.from = join,
                            ArcOrLineSegment::Line(l) => l.from = join,
                        }
                    }
                }
            }
            return;
        }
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
        if arc.is_circular() {
            acc.push(ArcOrLineSegment::Arc(arc.to_svg_arc()));
            return;
        }
        let max_radius = arc.radii.x.abs().max(arc.radii.y.abs());
        let coord_scale = arc.center.x.abs().max(arc.center.y.abs()).max(max_radius);
        let tolerance = tolerance
            .max(SQRT_EPSILON * max_radius)
            .max(FLATTEN_COORD_ROUNDOFF * coord_scale);
        outside_in_flatten(arc, tolerance, Self::try_fit, acc);
    }
}

impl Arc {
    /// Attempts to fit this `< π` elliptical arc span with a single chord or circular arc
    /// certified within `tolerance`.
    fn try_fit(&self, tolerance: f64) -> FitResult {
        if self.sweep_angle.radians.abs() >= PI {
            return FitResult::NeedsSplit;
        }
        let chord = LineSegment {
            from: self.sample(0.0),
            to: self.sample(1.0),
        };
        if !chord.from.x.is_finite()
            || !chord.from.y.is_finite()
            || !chord.to.x.is_finite()
            || !chord.to.y.is_finite()
        {
            return FitResult::ZeroLength;
        }
        if self.sweep_angle.radians.abs() < SQRT_EPSILON || self.chord_error_bound() < tolerance {
            return if chord.from == chord.to {
                FitResult::ZeroLength
            } else {
                FitResult::Emit(ArcOrLineSegment::Line(chord))
            };
        }
        if chord.from == chord.to {
            return FitResult::NeedsSplit;
        }
        if self.is_circular() {
            return FitResult::Emit(ArcOrLineSegment::Arc(self.to_svg_arc()));
        }
        if let Some(svg_arc) = SvgArc::from_three_points(chord.from, self.sample(0.5), chord.to)
            .filter(|approx_svg_arc| self.within_arc_tolerance(&approx_svg_arc.to_arc(), tolerance))
        {
            FitResult::Emit(ArcOrLineSegment::Arc(svg_arc))
        } else {
            FitResult::NeedsSplit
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
        test_generators::{coord, open_cubic_bezier, quadratic_bezier, svg_arc},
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

    use super::super::tests::{arc_axis_ts, cbs_critical_ts, point_to_curve_dist, qbs_apex_ts};

    /// Verifies structural sanity on every emitted arc/line segment: finite coordinates,
    /// non-zero chord, and valid positive finite radii with sweep `< π` on circular arcs.
    fn assert_segments_sane(segments: &[ArcOrLineSegment]) {
        for seg in segments {
            match seg {
                ArcOrLineSegment::Arc(a) => {
                    assert!(
                        a.from.x.is_finite()
                            && a.from.y.is_finite()
                            && a.to.x.is_finite()
                            && a.to.y.is_finite()
                            && a.radii.x.is_finite()
                            && a.radii.y.is_finite()
                            && a.radii.x > 0.0
                            && a.radii.y > 0.0,
                        "degenerate or non-finite emitted arc: {a:?}"
                    );
                    assert_ne!(a.from, a.to, "zero-chord emitted arc: {a:?}");
                    let resolved = a.to_arc();
                    assert!(
                        resolved.center.x.is_finite()
                            && resolved.center.y.is_finite()
                            && resolved.sweep_angle.radians.is_finite(),
                        "ill-conditioned emitted arc (non-finite resolved center/sweep): {a:?} -> {resolved:?}"
                    );
                }
                ArcOrLineSegment::Line(l) => {
                    assert!(
                        l.from.x.is_finite()
                            && l.from.y.is_finite()
                            && l.to.x.is_finite()
                            && l.to.y.is_finite(),
                        "non-finite emitted line: {l:?}"
                    );
                    assert_ne!(l.from, l.to, "zero-length emitted line: {l:?}");
                }
            }
        }
    }

    /// Two-sided Hausdorff distance between `curve` and the flattened arc/line `segments`,
    /// always including caller-supplied critical parameters `extra_ts` (ellipse axis tips,
    /// parabola apices, cubic inflections/extrema) so sharp features are never stepped over.
    fn approx_max_deviation_with_ts(
        curve: &impl ParamCurve,
        segments: &[ArcOrLineSegment],
        extra_ts: &[f64],
    ) -> f64 {
        const MAX_SAMPLES: usize = 400;
        let mut ts: Vec<f64> = (0..=MAX_SAMPLES)
            .map(|step| step as f64 / MAX_SAMPLES as f64)
            .collect();
        for &t in extra_ts {
            if (0.0..=1.0).contains(&t) {
                ts.push(t);
            }
        }
        ts.sort_by(f64::total_cmp);
        ts.dedup();
        let ref_pts: Vec<(f64, Point)> = ts.into_iter().map(|t| (t, curve.sample(t))).collect();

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

        // Reverse direction: emitted segments -> curve (catches flipped large_arc/sweep flags,
        // stray bulges outside tolerance, and non-monotonic arc midpoints).
        let stride = (segments.len() / 256).max(1);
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

        // Log-spaced tolerance covering tight CNC tolerances (`1e-4`) through coarse (`1.0`).
        let tolerance = 10.0_f64.powf(tc.draw(coord(-4.0, 0.0)));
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
        assert_segments_sane(&segments);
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

        let coord_scale = cbs
            .from
            .x
            .abs()
            .max(cbs.from.y.abs())
            .max(cbs.ctrl1.x.abs())
            .max(cbs.ctrl1.y.abs())
            .max(cbs.ctrl2.x.abs())
            .max(cbs.ctrl2.y.abs())
            .max(cbs.to.x.abs())
            .max(cbs.to.y.abs())
            .max(1.0);
        let dist = approx_max_deviation_with_ts(&cbs, &segments, &cbs_critical_ts(&cbs));
        assert!(
            dist <= tolerance + super::FLATTEN_COORD_ROUNDOFF * coord_scale,
            "Hausdorff distance {dist} exceeds tolerance {tolerance} for {cbs:?}"
        );

        // Exercise direct `FlattenWithArcs for QuadraticBezierSegment` across general, collinear,
        // and hairpin quadratics.
        let qbs = tc.draw(quadratic_bezier(BOUNDS));
        let q_segments = FlattenWithArcs::flattened(&qbs, tolerance);
        tc.event_value("flatten_arcs/qbs_segment_count", q_segments.len() as f64);
        assert_segments_sane(&q_segments);
        let q_scale = qbs
            .from
            .x
            .abs()
            .max(qbs.from.y.abs())
            .max(qbs.ctrl.x.abs())
            .max(qbs.ctrl.y.abs())
            .max(qbs.to.x.abs())
            .max(qbs.to.y.abs())
            .max(1.0);
        if q_segments.is_empty() {
            assert_eq!(qbs.from, qbs.to);
            let q_extent = (qbs.ctrl - qbs.from).length();
            let eff_tol = tolerance
                .max(crate::geom::SQRT_EPSILON * q_extent)
                .max(super::FLATTEN_COORD_ROUNDOFF * q_scale);
            assert!(
                0.5 * q_extent <= eff_tol + super::FLATTEN_COORD_ROUNDOFF * q_scale,
                "empty QBS arc flattening exceeded tolerance: qbs={qbs:?}, tol={tolerance}"
            );
        } else {
            assert_eq!(q_segments.first().unwrap().from(), qbs.from);
            assert_eq!(q_segments.last().unwrap().to(), qbs.to);
            for [a, b] in q_segments.array_windows::<2>() {
                assert_eq!(a.to(), b.from());
            }
            let q_dist = approx_max_deviation_with_ts(&qbs, &q_segments, &qbs_apex_ts(&qbs));
            assert!(
                q_dist <= tolerance + super::FLATTEN_COORD_ROUNDOFF * q_scale,
                "QBS Hausdorff distance {q_dist} exceeds tolerance {tolerance} for {qbs:?}"
            );
        }
    }

    #[hegel::test]
    fn flattened_svg_arc_preserves_endpoints_and_continuity(tc: TestCase) {
        let tolerance = 10.0_f64.powf(tc.draw(coord(-4.0, 0.0)));
        // Exercise general SvgArcs, zero-radius straight-line SvgArcs, and full-turn `±2π` Arcs.
        if tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(2),
        ) == 0
        {
            let arc = tc.draw(crate::geom::test_generators::straight_line_svg_arc(BOUNDS));
            let segments = FlattenWithArcs::flattened(&arc, tolerance);
            assert_eq!(
                segments,
                vec![ArcOrLineSegment::Line(super::LineSegment {
                    from: arc.from,
                    to: arc.to,
                })]
            );
            return;
        }
        let (raw_arc, expected_from, expected_to, segments) =
            if tc.draw(hegel::generators::booleans()) {
                let arc = tc.draw(svg_arc(BOUNDS));
                let segments = FlattenWithArcs::flattened(&arc, tolerance);
                (arc.to_arc(), arc.from, arc.to, segments)
            } else {
                let mut raw = tc.draw(svg_arc(BOUNDS)).to_arc();
                let sign = if tc.draw(hegel::generators::booleans()) {
                    1.0
                } else {
                    -1.0
                };
                // Mix exact full-turn `±2π` with arbitrary multi-turn sweeps up to `±4π`.
                let mag = if tc.draw(hegel::generators::booleans()) {
                    consts::TAU
                } else {
                    tc.draw(coord(consts::TAU, 2.0 * consts::TAU))
                };
                raw.sweep_angle = crate::geom::primitives::Angle::radians(sign * mag);
                let segments = FlattenWithArcs::flattened(&raw, tolerance);
                (raw, raw.from(), raw.to(), segments)
            };

        tc.event_value("flatten_svg_arc/segment_count", segments.len() as f64);
        assert_segments_sane(&segments);
        let [first, ..] = segments.as_slice() else {
            panic!("arc flattening must emit at least one segment");
        };

        let first_start = first.from();
        let last_end = segments.last().unwrap().to();
        assert!(
            (first_start - expected_from).length() < 1e-8,
            "start mismatch: got {first_start:?}, expected {expected_from:?}"
        );
        assert!(
            (last_end - expected_to).length() < 1e-8,
            "end mismatch: got {last_end:?}, expected {expected_to:?}"
        );

        let coord_scale = raw_arc
            .radii
            .x
            .abs()
            .max(raw_arc.radii.y.abs())
            .max(raw_arc.center.x.abs())
            .max(raw_arc.center.y.abs())
            .max(1.0);
        for [a, b] in segments.array_windows::<2>() {
            assert_eq!(a.to(), b.from(), "arc join discontinuity");
        }

        let dist = approx_max_deviation_with_ts(&raw_arc, &segments, &arc_axis_ts(&raw_arc));
        assert!(
            dist <= tolerance + super::FLATTEN_COORD_ROUNDOFF * coord_scale,
            "Hausdorff distance {dist} exceeds tolerance {tolerance}; raw_arc={raw_arc:?}, segments={segments:?}"
        );
    }

    /// Targeted edge-regime & symmetry oracle for `FlattenWithArcs`:
    /// 1. High-eccentricity ellipses (`10:1..1000:1`) across tight-to-coarse tolerances.
    /// 2. Far-from-origin (`±1e4`) shifted cubics, quadratics, and ellipses.
    /// 3. General cubics including closed loops, self-intersections, cusps, and collinear overhangs.
    /// 4. Exact reversal symmetry on symmetric ellipses and cubics.
    #[hegel::test]
    fn flatten_with_arcs_edge_regimes_and_symmetry(tc: TestCase) {
        use super::{Arc, CubicBezierSegment};
        use crate::geom::{
            primitives::{Angle, Transform, vector},
            test_generators::{cubic_bezier, point_in},
            traits::Transformable,
        };

        let tolerance = 10.0_f64.powf(tc.draw(coord(-4.0, 0.5)));
        match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(3),
        ) {
            0 => {
                // High-eccentricity ellipse (10:1..1000:1), optionally reflected and/or far from origin.
                tc.event("arcs_edge/high_eccentricity");
                let rx_mag = tc.draw(coord(1.0, 50.0));
                let aspect = 10.0_f64.powf(tc.draw(coord(1.0, 3.0)));
                let ry_mag = rx_mag / aspect;
                let rx = if tc.draw(hegel::generators::booleans()) {
                    rx_mag
                } else {
                    -rx_mag
                };
                let ry = if tc.draw(hegel::generators::booleans()) {
                    ry_mag
                } else {
                    -ry_mag
                };
                let center = if tc.draw(hegel::generators::booleans()) {
                    point_in(Box2D::new(Point::new(-1e4, -1e4), Point::new(1e4, 1e4)))
                } else {
                    point_in(BOUNDS)
                };
                let center = tc.draw(center);
                let arc = Arc {
                    center,
                    radii: vector(rx, ry),
                    start_angle: Angle::radians(tc.draw(coord(0.0, consts::TAU))),
                    sweep_angle: Angle::radians(
                        (if tc.draw(hegel::generators::booleans()) {
                            1.0
                        } else {
                            -1.0
                        }) * tc.draw(coord(0.05, consts::TAU)),
                    ),
                    x_rotation: Angle::radians(tc.draw(coord(0.0, consts::PI))),
                };
                let segs = FlattenWithArcs::flattened(&arc, tolerance);
                assert_segments_sane(&segs);
                assert!(segs.len() < 10_000, "arc count exploded: {}", segs.len());
                let scale = center.x.abs().max(center.y.abs()).max(rx_mag).max(1.0);
                let eff_tol = tolerance
                    .max(crate::geom::SQRT_EPSILON * rx_mag)
                    .max(super::FLATTEN_COORD_ROUNDOFF * scale);
                for [a, b] in segs.array_windows::<2>() {
                    assert_eq!(a.to(), b.from(), "high-eccentricity join discontinuity");
                }
                let err = approx_max_deviation_with_ts(&arc, &segs, &arc_axis_ts(&arc));
                assert!(
                    err <= eff_tol + super::FLATTEN_COORD_ROUNDOFF * scale,
                    "high-eccentricity ellipse err={err} > eff_tol={eff_tol} for {arc:?}"
                );
            }
            1 => {
                // Arbitrary cubics including closed loops, cusps, self-intersections, overhangs,
                // optionally shifted far from the origin (`±1e4`).
                tc.event("arcs_edge/general_and_far_cubic");
                let mut cbs = tc.draw(cubic_bezier(BOUNDS));
                if tc.draw(hegel::generators::booleans()) {
                    let tx = tc.draw(coord(-1e4, 1e4));
                    let ty = tc.draw(coord(-1e4, 1e4));
                    cbs = cbs.transformed(&Transform::translation(tx, ty));
                }
                let segs = FlattenWithArcs::flattened(&cbs, tolerance);
                assert_segments_sane(&segs);
                assert!(
                    segs.len() < 10_000,
                    "cubic arc count exploded: {}",
                    segs.len()
                );
                let scale = cbs
                    .from
                    .x
                    .abs()
                    .max(cbs.from.y.abs())
                    .max(cbs.ctrl1.x.abs())
                    .max(cbs.ctrl1.y.abs())
                    .max(cbs.ctrl2.x.abs())
                    .max(cbs.ctrl2.y.abs())
                    .max(cbs.to.x.abs())
                    .max(cbs.to.y.abs())
                    .max(1.0);
                let ext = (cbs.ctrl1 - cbs.from)
                    .length()
                    .max((cbs.ctrl2 - cbs.ctrl1).length())
                    .max((cbs.to - cbs.ctrl2).length());
                let eff_tol = tolerance
                    .max(crate::geom::SQRT_EPSILON * ext)
                    .max(super::FLATTEN_COORD_ROUNDOFF * scale);
                if segs.is_empty() {
                    assert_eq!(cbs.from, cbs.to);
                    assert!(cbs.approx_linear(eff_tol));
                } else {
                    assert_eq!(segs.first().unwrap().from(), cbs.from);
                    assert_eq!(segs.last().unwrap().to(), cbs.to);
                    for [a, b] in segs.array_windows::<2>() {
                        assert_eq!(a.to(), b.from());
                    }
                    let err = approx_max_deviation_with_ts(&cbs, &segs, &cbs_critical_ts(&cbs));
                    assert!(
                        err <= eff_tol + super::FLATTEN_COORD_ROUNDOFF * scale,
                        "edge cubic err={err} > eff_tol={eff_tol} for {cbs:?}"
                    );
                }
            }
            2 => {
                // Far-from-origin (`±1e4`) quadratic Bézier including hairpins and foldbacks.
                tc.event("arcs_edge/far_qbs");
                let tx = tc.draw(coord(-1e4, 1e4));
                let ty = tc.draw(coord(-1e4, 1e4));
                let qbs = tc
                    .draw(quadratic_bezier(BOUNDS))
                    .transformed(&Transform::translation(tx, ty));
                let segs = FlattenWithArcs::flattened(&qbs, tolerance);
                assert_segments_sane(&segs);
                assert!(
                    segs.len() < 10_000,
                    "qbs arc count exploded: {}",
                    segs.len()
                );
                let scale = qbs
                    .from
                    .x
                    .abs()
                    .max(qbs.from.y.abs())
                    .max(qbs.ctrl.x.abs())
                    .max(qbs.ctrl.y.abs())
                    .max(qbs.to.x.abs())
                    .max(qbs.to.y.abs())
                    .max(1.0);
                let ext = (qbs.ctrl - qbs.from)
                    .length()
                    .max((qbs.to - qbs.ctrl).length());
                let eff_tol = tolerance
                    .max(crate::geom::SQRT_EPSILON * ext)
                    .max(super::FLATTEN_COORD_ROUNDOFF * scale);
                if segs.is_empty() {
                    assert_eq!(qbs.from, qbs.to);
                    assert!(qbs.approx_linear(eff_tol));
                } else {
                    assert_eq!(segs.first().unwrap().from(), qbs.from);
                    assert_eq!(segs.last().unwrap().to(), qbs.to);
                    for [a, b] in segs.array_windows::<2>() {
                        assert_eq!(a.to(), b.from());
                    }
                    let err = approx_max_deviation_with_ts(&qbs, &segs, &qbs_apex_ts(&qbs));
                    assert!(
                        err <= eff_tol + super::FLATTEN_COORD_ROUNDOFF * scale,
                        "far qbs err={err} > eff_tol={eff_tol} for {qbs:?}"
                    );
                }
            }
            _ => {
                // Reversal & mirror symmetry oracle on symmetric cubics and axis-aligned ellipses:
                // outside-in marching must emit identical reversed segment endpoints and mirror
                // across the symmetry axis.
                if tc.draw(hegel::generators::booleans()) {
                    tc.event("arcs_edge/reversal_symmetry_cubic");
                    let half_w = tc.draw(coord(1.0, 20.0));
                    let ctrl_dx = tc.draw(coord(0.0, 15.0));
                    let h = tc.draw(coord(1.0, 25.0));
                    let sym_cbs = CubicBezierSegment {
                        from: Point::new(-half_w, 0.0),
                        ctrl1: Point::new(-half_w + ctrl_dx, h),
                        ctrl2: Point::new(half_w - ctrl_dx, h),
                        to: Point::new(half_w, 0.0),
                    };
                    let fwd = FlattenWithArcs::flattened(&sym_cbs, tolerance);
                    let rev = FlattenWithArcs::flattened(&sym_cbs.reversed(), tolerance);
                    assert_segments_sane(&fwd);
                    assert_segments_sane(&rev);
                    assert_eq!(
                        fwd.len(),
                        rev.len(),
                        "symmetric cubic reversal count mismatch: fwd={}, rev={} for {sym_cbs:?}",
                        fwd.len(),
                        rev.len()
                    );
                    let scale = half_w.max(h).max(1.0);
                    for (a, b) in fwd.iter().zip(rev.iter().rev()) {
                        assert!(
                            (a.from() - b.to()).length() <= 1e-10 * scale
                                && (a.to() - b.from()).length() <= 1e-10 * scale,
                            "symmetric cubic reversal mismatch: fwd={a:?}, rev={b:?}"
                        );
                    }
                    // Mirror symmetry across x = 0: `fwd[i]` mirrors `rev[i]` via `(x, y) <-> (-x, y)`.
                    for (a, m) in fwd.iter().zip(rev.iter()) {
                        assert!(
                            (a.from().x + m.from().x).abs() <= 1e-10 * scale
                                && (a.from().y - m.from().y).abs() <= 1e-10 * scale
                                && (a.to().x + m.to().x).abs() <= 1e-10 * scale
                                && (a.to().y - m.to().y).abs() <= 1e-10 * scale,
                            "symmetric cubic mirror mismatch: fwd={a:?}, mirror={m:?}"
                        );
                    }
                } else {
                    tc.event("arcs_edge/reversal_symmetry_ellipse");
                    let rx = tc.draw(coord(2.0, 30.0));
                    let ry = tc.draw(coord(0.5, 30.0));
                    let half_sweep = tc.draw(coord(0.2, consts::FRAC_PI_2));
                    let arc = Arc {
                        center: Point::new(0.0, 0.0),
                        radii: vector(rx, ry),
                        start_angle: Angle::radians(-half_sweep),
                        sweep_angle: Angle::radians(2.0 * half_sweep),
                        x_rotation: Angle::zero(),
                    };
                    let rev_arc = Arc {
                        start_angle: Angle::radians(half_sweep),
                        sweep_angle: Angle::radians(-2.0 * half_sweep),
                        ..arc
                    };
                    let fwd = FlattenWithArcs::flattened(&arc, tolerance);
                    let rev = FlattenWithArcs::flattened(&rev_arc, tolerance);
                    assert_segments_sane(&fwd);
                    assert_segments_sane(&rev);
                    assert_eq!(
                        fwd.len(),
                        rev.len(),
                        "symmetric ellipse reversal count mismatch: fwd={}, rev={} for {arc:?}",
                        fwd.len(),
                        rev.len()
                    );
                    let scale = rx.max(ry).max(1.0);
                    for (a, b) in fwd.iter().zip(rev.iter().rev()) {
                        assert!(
                            (a.from() - b.to()).length() <= 1e-10 * scale
                                && (a.to() - b.from()).length() <= 1e-10 * scale,
                            "symmetric ellipse reversal mismatch: fwd={a:?}, rev={b:?}"
                        );
                    }
                    // Mirror symmetry across y = 0: `fwd[i]` mirrors `rev[i]` via `(x, y) <-> (x, -y)`.
                    for (a, m) in fwd.iter().zip(rev.iter()) {
                        assert!(
                            (a.from().x - m.from().x).abs() <= 1e-10 * scale
                                && (a.from().y + m.from().y).abs() <= 1e-10 * scale
                                && (a.to().x - m.to().x).abs() <= 1e-10 * scale
                                && (a.to().y + m.to().y).abs() <= 1e-10 * scale,
                            "symmetric ellipse mirror mismatch: fwd={a:?}, mirror={m:?}"
                        );
                    }
                }
            }
        }
    }
}
