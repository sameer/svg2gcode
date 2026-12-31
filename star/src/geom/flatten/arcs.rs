//! Approximate Bézier curves and elliptical arcs with circular arcs and line segments.

use std::f64::consts::PI;

use smallvec::SmallVec;

use crate::geom::{
    CROSS_ROUNDOFF_EPSILON, EPS_POW_3_4, NORMAL_SQUARE_FLOOR, PAIR_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{
        Arc, ArcFlags, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc,
        roots::{de_casteljau_step, solve_quartic_on},
    },
    primitives::{Angle, Point, Vector, diff_of_products, sum_of_products, vector},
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
        let (un, vn, u_len_n, v_len_n) = if inv_scale.is_finite() {
            (
                u * inv_scale,
                v * inv_scale,
                u_len * inv_scale,
                v_len * inv_scale,
            )
        } else {
            (u / scale, v / scale, u_len / scale, v_len / scale)
        };
        let cross = un.cross(vn);
        if cross.abs() <= CROSS_ROUNDOFF_EPSILON * u_len_n * v_len_n {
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
/// `max(tolerance, √ε · extent, 8ε · coord_scale)` (the IEEE-754 conditioning floor).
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

/// Returns whether every point in `pts` lies within `limit` of finite segment `baseline`
/// (overflow- and underflow-safe).
fn points_within_baseline_limit(baseline: LineSegment, pts: &[Point], limit: f64) -> bool {
    if limit.is_infinite() {
        return true;
    }
    let limit_sq = limit * limit;
    let use_sq = limit_sq >= NORMAL_SQUARE_FLOOR && limit_sq.is_finite();
    pts.iter().all(|&p| {
        let delta = baseline.closest_point(p) - p;
        if use_sq {
            let d_sq = delta.square_length();
            if d_sq.is_finite() {
                return d_sq <= limit_sq;
            }
        }
        delta.length() <= limit
    })
}

/// Checks whether a degree-`(N - 1)` Bernstein polynomial stays within `[min_sq, max_sq]` on
/// `[0, 1]`, tightening the convex-hull certificate via up to `depth` scalar de Casteljau
/// halvings (`4^depth` tighter bounds with zero extra geometric splits).
fn bernstein_in_range<const N: usize>(c: [f64; N], min_sq: f64, max_sq: f64, depth: u8) -> bool {
    if c.into_iter().all(|bk| bk >= min_sq && bk <= max_sq) {
        return true;
    }
    let (&first, &last) = match c.as_slice() {
        [] => return true,
        [only] => (only, only),
        [first, .., last] => (first, last),
    };
    // Endpoint values are exact polynomial values: if either exceeds bounds, fail early.
    if depth == 0 || first < min_sq || first > max_sq || last < min_sq || last > max_sq {
        return false;
    }
    let mut work = c;
    let mut left = [0.0; N];
    let mut right = [0.0; N];
    let mut active = work.as_mut_slice();
    for (l_slot, r_slot) in left.iter_mut().zip(right.iter_mut().rev()) {
        let (w0, wn) = match *active {
            [only] => (only, only),
            [first, .., last] => (first, last),
            [] => break,
        };
        *l_slot = w0;
        *r_slot = wn;
        active = de_casteljau_step(active, f64::midpoint);
    }
    bernstein_in_range(left, min_sq, max_sq, depth - 1)
        && bernstein_in_range(right, min_sq, max_sq, depth - 1)
}

struct NormalizedCircularArc<const N: usize> {
    q: [Vector; N],
    min_sq: f64,
    max_sq: f64,
}

/// Validates circular `svg_arc` (finite center, `|sweep| < π`, non-near-straight radius) and
/// normalizes Bézier control points `pts` into unit-radius center-relative vectors, verifying
/// every interior control point lies inside the arc's angular sector.
fn normalize_bezier_to_circular_arc<const N: usize>(
    pts: [Point; N],
    svg_arc: &SvgArc,
    tolerance: f64,
) -> Option<NormalizedCircularArc<N>> {
    // Reject major arcs and near-straight radii (where `r * ε^(3/4) > tolerance`, leaving `ε^(1/4)`
    // headroom above `r² * ε` roundoff in `q·q`) before running `DoubleDouble` F.6.5 center math.
    let r_in = svg_arc.radii.x.abs();
    if svg_arc.flags.large_arc || r_in == 0.0 || !r_in.is_finite() || r_in * EPS_POW_3_4 > tolerance
    {
        return None;
    }
    // Reconstruct the exact SVG F.6.5 circular center in `DoubleDouble` without computing `atan2`
    // angles (`minor_circular_center` guarantees `!large_arc && scale < 1`, i.e. `|sweep| < π`).
    let (center, r) = svg_arc.minor_circular_center()?;
    // Normalize vectors by `r` so `q_i · q_j` and `q_0 × q_i` are O(1) and never overflow/underflow.
    let inv_r = 1.0 / r;
    let q = if inv_r.is_finite() {
        pts.map(|p| (p - center) * inv_r)
    } else {
        pts.map(|p| (p - center) / r)
    };
    if !q.iter().all(|v| v.x.is_finite() && v.y.is_finite()) {
        return None;
    }

    let sign = if svg_arc.flags.sweep { 1.0 } else { -1.0 };
    let &[q_first, ref interior @ .., q_last] = q.as_slice() else {
        return None;
    };
    if !interior
        .iter()
        .all(|&qi| sign * q_first.cross(qi) >= 0.0 && sign * qi.cross(q_last) >= 0.0)
    {
        return None;
    }

    let rel_tol = if inv_r.is_finite() {
        tolerance * inv_r
    } else {
        tolerance / r
    };
    let r_min = (1.0 - rel_tol).max(0.0);
    let r_max = 1.0 + rel_tol;
    Some(NormalizedCircularArc {
        q,
        min_sq: r_min * r_min,
        max_sq: r_max * r_max,
    })
}

/// Shared single-span line/circular-arc fitter for quadratic and cubic Bézier segments.
fn try_fit_bezier<C: ParamCurve>(
    curve: &C,
    from: Point,
    to: Point,
    is_degenerate: bool,
    is_linear: bool,
    within_arc_tolerance: impl FnOnce(&SvgArc) -> bool,
) -> FitResult {
    if is_degenerate {
        return FitResult::ZeroLength;
    }
    if is_linear {
        return if to == from {
            FitResult::ZeroLength
        } else {
            FitResult::Emit(ArcOrLineSegment::Line(LineSegment { from, to }))
        };
    }
    if let Some(svg_arc) =
        SvgArc::from_three_points(from, curve.sample(0.5), to).filter(within_arc_tolerance)
    {
        FitResult::Emit(ArcOrLineSegment::Arc(svg_arc))
    } else {
        FitResult::NeedsSplit
    }
}

impl QuadraticBezierSegment {
    /// Returns whether this QBS lies within `tolerance` of its finite baseline.
    ///
    /// For `Q(t) = (1-t)²·from + 2t(1-t)·ctrl + t²·to`, letting `x` be the closest point on the
    /// baseline to `ctrl`, `dist(Q(t), baseline) <= 2t(1-t)·||ctrl - x|| <= 0.5·||ctrl - x||`
    /// (sharp at `t = 0.5`).
    fn approx_linear(&self, tolerance: f64) -> bool {
        tolerance.is_finite()
            && tolerance > 0.0
            && points_within_baseline_limit(self.baseline(), &[self.ctrl], tolerance * 2.0)
    }

    /// Verifies that this QBS lies within `tolerance` of circular `svg_arc` using an exact
    /// degree-4 Bernstein radial certificate tightened by 2-level scalar de Casteljau halving.
    fn within_arc_tolerance(&self, svg_arc: &SvgArc, tolerance: f64) -> bool {
        let Some(NormalizedCircularArc {
            q: [q0, q1, q2],
            min_sq,
            max_sq,
        }) = normalize_bezier_to_circular_arc([self.from, self.ctrl, self.to], svg_arc, tolerance)
        else {
            return false;
        };
        let b = [
            q0.dot(q0),
            q0.dot(q1),
            (q0.dot(q2) + 2.0 * q1.dot(q1)) / 3.0,
            q1.dot(q2),
            q2.dot(q2),
        ];
        bernstein_in_range(b, min_sq, max_sq, 2)
    }

    fn is_degenerate(&self) -> bool {
        self.to == self.from && self.ctrl == self.from
    }

    fn try_fit(&self, tolerance: f64) -> FitResult {
        try_fit_bezier(
            self,
            self.from,
            self.to,
            self.is_degenerate(),
            self.approx_linear(tolerance),
            |svg_arc| self.within_arc_tolerance(svg_arc, tolerance),
        )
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
            .max(PAIR_ROUNDOFF_EPSILON * coord_scale);
        outside_in_flatten(self, tolerance, Self::try_fit, acc);
    }
}

impl CubicBezierSegment {
    /// Returns whether this CBS lies within `tolerance` of its baseline.
    pub(super) fn approx_linear(&self, tolerance: f64) -> bool {
        // For `B(t) = (1-t)³·from + 3(1-t)²t·ctrl1 + 3(1-t)t²·ctrl2 + t³·to`, letting `x, y` be
        // the closest points on the baseline to `ctrl1, ctrl2`:
        //   dist(B(t), baseline) <= 3t(1-t)·max(||ctrl1 - x||, ||ctrl2 - y||)
        //                        <= 0.75·max(||ctrl1 - x||, ||ctrl2 - y||)
        // (attaining 0.75 at t = 0.5), so both distances <= (4/3)·tolerance is sufficient.
        tolerance.is_finite()
            && tolerance > 0.0
            && points_within_baseline_limit(
                self.baseline(),
                &[self.ctrl1, self.ctrl2],
                tolerance * (4.0 / 3.0),
            )
    }

    /// Verifies that this CBS lies within `tolerance` of `svg_arc` using an exact degree-6
    /// Bernstein radial certificate tightened by 2-level scalar de Casteljau halving.
    fn within_arc_tolerance(&self, svg_arc: &SvgArc, tolerance: f64) -> bool {
        let Some(NormalizedCircularArc {
            q: [q0, q1, q2, q3],
            min_sq,
            max_sq,
        }) = normalize_bezier_to_circular_arc(
            [self.from, self.ctrl1, self.ctrl2, self.to],
            svg_arc,
            tolerance,
        )
        else {
            return false;
        };
        let b = [
            q0.dot(q0),
            q0.dot(q1),
            (2.0 * q0.dot(q2) + 3.0 * q1.dot(q1)) / 5.0,
            (q0.dot(q3) + 9.0 * q1.dot(q2)) / 10.0,
            (2.0 * q1.dot(q3) + 3.0 * q2.dot(q2)) / 5.0,
            q2.dot(q3),
            q3.dot(q3),
        ];
        bernstein_in_range(b, min_sq, max_sq, 2)
    }

    /// Checks if all control points of this CBS are equal.
    fn is_degenerate(&self) -> bool {
        self.to == self.from && self.ctrl1 == self.from && self.ctrl2 == self.from
    }

    fn try_fit(&self, tolerance: f64) -> FitResult {
        try_fit_bezier(
            self,
            self.from,
            self.to,
            self.is_degenerate(),
            self.approx_linear(tolerance),
            |svg_arc| self.within_arc_tolerance(svg_arc, tolerance),
        )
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
        // `8ε * coord_scale` (absorbs coordinate ULP quantization noise in `split_range()`).
        let tolerance = tolerance
            .max(SQRT_EPSILON * extent)
            .max(PAIR_ROUNDOFF_EPSILON * coord_scale);
        if self.approx_linear(tolerance) {
            if self.to != self.from {
                acc.push(ArcOrLineSegment::Line(self.baseline()));
            }
            return;
        }

        let splits: SmallVec<[f64; 4]> = core::iter::once(0.0)
            .chain(self.inflections())
            .chain(core::iter::once(1.0))
            .collect();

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
            acc.push(ArcOrLineSegment::Line(self.baseline()));
            return;
        }
        let arc = self.to_arc();
        if arc.radii.x == 0.0 || arc.radii.y == 0.0 {
            acc.push(ArcOrLineSegment::Line(self.baseline()));
            return;
        }
        if arc.is_circular() {
            acc.push(ArcOrLineSegment::Arc(*self));
            return;
        }

        let start_idx = acc.len();
        arc.flatten_into(tolerance, acc);
        let set_from = |seg: &mut ArcOrLineSegment| match seg {
            ArcOrLineSegment::Arc(a) => a.from = self.from,
            ArcOrLineSegment::Line(l) => l.from = self.from,
        };
        let set_to = |seg: &mut ArcOrLineSegment| match seg {
            ArcOrLineSegment::Arc(a) => a.to = self.to,
            ArcOrLineSegment::Line(l) => l.to = self.to,
        };
        match acc.get_mut(start_idx..) {
            Some([only]) => {
                set_from(only);
                set_to(only);
            }
            Some([first, .., last]) => {
                set_from(first);
                set_to(last);
            }
            _ => {}
        }
    }
}

/// Precomputed rotated-ellipse evaluator and midpoint tangent frame for a `< π` elliptical arc,
/// shared across sampling and stationary-point solves against multiple target points.
struct EllipseMidpointFrame {
    center: Point,
    start_angle: f64,
    sweep: f64,
    radii: Vector,
    axis_aligned: bool,
    sin_phi: f64,
    cos_phi: f64,
    u_m: Vector,
    v_m: Vector,
    sin_m: f64,
    cos_m: f64,
    s_bound: f64,
}

impl EllipseMidpointFrame {
    fn new(arc: &Arc) -> Self {
        let sweep = arc.sweep_angle.radians;
        let axis_aligned = arc.x_rotation.radians == 0.0;
        let (sin_phi, cos_phi) = if axis_aligned {
            (0.0, 1.0)
        } else {
            arc.x_rotation.sin_cos()
        };
        let theta_mid = arc.start_angle.radians + 0.5 * sweep;
        let (sin_m, cos_m) = theta_mid.sin_cos();
        let rx_cos_m = arc.radii.x * cos_m;
        let ry_sin_m = arc.radii.y * sin_m;
        let neg_rx_sin_m = -arc.radii.x * sin_m;
        let ry_cos_m = arc.radii.y * cos_m;
        let (u_m, v_m) = if axis_aligned {
            (vector(rx_cos_m, ry_sin_m), vector(neg_rx_sin_m, ry_cos_m))
        } else {
            (
                vector(
                    diff_of_products(cos_phi, rx_cos_m, sin_phi, ry_sin_m),
                    sum_of_products(sin_phi, rx_cos_m, cos_phi, ry_sin_m),
                ),
                vector(
                    diff_of_products(cos_phi, neg_rx_sin_m, sin_phi, ry_cos_m),
                    sum_of_products(sin_phi, neg_rx_sin_m, cos_phi, ry_cos_m),
                ),
            )
        };
        let s_bound = (0.25 * sweep.abs()).tan() + SQRT_EPSILON;
        Self {
            center: arc.center,
            start_angle: arc.start_angle.radians,
            sweep,
            radii: arc.radii,
            axis_aligned,
            sin_phi,
            cos_phi,
            u_m,
            v_m,
            sin_m,
            cos_m,
            s_bound,
        }
    }

    fn sample(&self, t: f64) -> Point {
        let angle = self.start_angle + self.sweep * t;
        let (sin_a, cos_a) = angle.sin_cos();
        let rx_cos = self.radii.x * cos_a;
        let ry_sin = self.radii.y * sin_a;
        if self.axis_aligned {
            self.center + vector(rx_cos, ry_sin)
        } else {
            self.center
                + vector(
                    diff_of_products(self.cos_phi, rx_cos, self.sin_phi, ry_sin),
                    sum_of_products(self.sin_phi, rx_cos, self.cos_phi, ry_sin),
                )
        }
    }

    /// Returns all parameters `t ∈ [0, 1]` where `|E(t) - target|²` has a stationary point on
    /// this `< π` elliptical arc.
    fn distance_extrema_params(&self, target: Point) -> SmallVec<[f64; 4]> {
        let d = self.center - target;
        let rx = self.radii.x.abs();
        let ry = self.radii.y.abs();
        // Rescale `(u_m, v_m, d, rx, ry)` by their maximum coordinate magnitude so the degree-2
        // homogeneous dot/square coefficients never overflow or underflow outside `[1e-154, 1e154]`.
        let scale = self
            .u_m
            .x
            .abs()
            .max(self.u_m.y.abs())
            .max(self.v_m.x.abs())
            .max(self.v_m.y.abs())
            .max(d.x.abs())
            .max(d.y.abs())
            .max(rx)
            .max(ry);
        if scale == 0.0 || !scale.is_finite() {
            return SmallVec::new();
        }
        let inv_scale = 1.0 / scale;
        let (u_m, v_m, d, rx_s, ry_s) = if inv_scale.is_finite() {
            (
                self.u_m * inv_scale,
                self.v_m * inv_scale,
                d * inv_scale,
                rx * inv_scale,
                ry * inv_scale,
            )
        } else {
            (
                self.u_m / scale,
                self.v_m / scale,
                d / scale,
                rx / scale,
                ry / scale,
            )
        };

        // Extrema of |E(theta_mid + alpha) - target|^2 satisfy:
        //   a_c * cos(alpha) + b_s * sin(alpha) + d_c * (cos^2 - sin^2) + e_s * sin*cos = 0
        // Under s = tan(alpha / 2), multiplying by (1 + s^2)^2 yields an exact quartic in s.
        // Factored analytical forms for `u_m · v_m` and `|v_m|² - |u_m|²` eliminate near-circle
        // (`rx ≈ ry`) cancellation completely (`ry_s - rx_s` is exact by Sterbenz's lemma).
        let a_c = d.dot(v_m);
        let b_s = -d.dot(u_m);
        let delta_r_sq = (ry_s - rx_s) * (ry_s + rx_s);
        let d_c = delta_r_sq * (self.sin_m * self.cos_m);
        let e_s = delta_r_sq * ((self.cos_m - self.sin_m) * (self.cos_m + self.sin_m));

        let q0 = a_c + d_c;
        let q1 = 2.0 * (b_s + e_s);
        let q2 = -6.0 * d_c;
        let q3 = 2.0 * (b_s - e_s);
        let q4 = -a_c + d_c;

        solve_quartic_on(q4, q3, q2, q1, q0, -self.s_bound, self.s_bound)
            .into_iter()
            .map(|s| 0.5 + (2.0 * s.atan()) / self.sweep)
            .filter(|t| (0.0..=1.0).contains(t))
            .collect()
    }
}

impl Arc {
    /// Checks whether this elliptical arc (with `|sweep| < π`) stays within `tolerance` of a
    /// minor circular [`SvgArc`] approximation `approx_svg` by checking all exact stationary
    /// points of the circular-arc distance (radial extrema to `center`, plus endpoint-clamped
    /// extrema to `from` and `to`) using the exact minor-sector distance without `atan2`.
    fn within_arc_tolerance(&self, approx_svg: &SvgArc, tolerance: f64) -> bool {
        let r_in = approx_svg.radii.x.abs();
        let approx_sign = if approx_svg.flags.sweep { 1.0 } else { -1.0 };
        // Account for reflection when `rx` and `ry` have opposite signs: traversing `+dθ` then
        // winds in the opposite geometric direction from `self.sweep_angle`.
        let expected_sign =
            self.sweep_angle.radians * self.radii.x.signum() * self.radii.y.signum();
        if approx_svg.flags.large_arc
            || !r_in.is_finite()
            || r_in * EPS_POW_3_4 > tolerance
            || approx_sign * expected_sign <= 0.0
        {
            return false;
        }
        let Some((center, r)) = approx_svg.minor_circular_center() else {
            return false;
        };
        if r * EPS_POW_3_4 > tolerance {
            return false;
        }

        let from = approx_svg.from;
        let to = approx_svg.to;
        let inv_r = 1.0 / r;
        let (q0, q1) = if inv_r.is_finite() {
            ((from - center) * inv_r, (to - center) * inv_r)
        } else {
            ((from - center) / r, (to - center) / r)
        };
        let circular_dist = |p: Point| {
            let vp = p - center;
            let ep_dist = (p - from).length().min((p - to).length());
            let vp_len = vp.length();
            if vp_len > 0.0 && vp_len.is_finite() {
                let vn = vp / vp_len;
                if approx_sign * q0.cross(vn) >= 0.0 && approx_sign * vn.cross(q1) >= 0.0 {
                    return (vp_len - r).abs().min(ep_dist);
                }
            }
            ep_dist
        };

        // Hoist the ellipse midpoint frame and Weierstrass bound once across all three
        // stationary-point targets `{center, from, to}`.
        let frame = EllipseMidpointFrame::new(self);

        // Smooth stationary points of `|E(t) - target|²` over `{center, from, to}` are
        // sufficient for `< π` elliptical arcs: the circular-arc distance is C¹-smooth across
        // both positive boundary rays `(C → from)` and `(C → to)` (matching values and
        // gradients), passing through `C` is a smooth minimum of `|E(t) - C|²`, and strict
        // convexity keeps `E((0, 1))` on the midpoint side of chord `from..to`, never crossing
        // the perpendicular bisector inside the endpoint-clamped region.
        for target in [center, from, to] {
            for t in frame.distance_extrema_params(target) {
                let dist = circular_dist(frame.sample(t));
                if !dist.is_finite() || dist >= tolerance {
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
                let chord = arc.baseline();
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
            if let Some(emitted) = acc.get_mut(left_start..)
                && let Some(([.., prev], [next, ..])) =
                    emitted.split_at_mut_checked(right_start - left_start)
            {
                let join = arc.sample(0.5);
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
            return;
        }
        let chord = arc.baseline();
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
            .max(PAIR_ROUNDOFF_EPSILON * coord_scale);
        outside_in_flatten(arc, tolerance, Self::try_fit, acc);
    }
}

impl Arc {
    /// Attempts to fit this finite, non-circular `< π` elliptical arc span with a single chord
    /// or circular arc certified within `tolerance` (preconditions enforced by `Arc::flatten_into`).
    fn try_fit(&self, tolerance: f64) -> FitResult {
        let chord = self.baseline();
        if chord.from == chord.to {
            return FitResult::ZeroLength;
        }
        if self.sweep_angle.radians.abs() < SQRT_EPSILON || self.chord_error_bound() < tolerance {
            return FitResult::Emit(ArcOrLineSegment::Line(chord));
        }
        if let Some(svg_arc) = SvgArc::from_three_points(chord.from, self.sample(0.5), chord.to)
            .filter(|approx_svg_arc| self.within_arc_tolerance(approx_svg_arc, tolerance))
        {
            FitResult::Emit(ArcOrLineSegment::Arc(svg_arc))
        } else {
            FitResult::NeedsSplit
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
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
        fn start(&self) -> Point {
            match self {
                Self::Arc(svg_arc) => svg_arc.start(),
                Self::Line(line_segment) => line_segment.start(),
            }
        }

        fn end(&self) -> Point {
            match self {
                Self::Arc(svg_arc) => svg_arc.end(),
                Self::Line(line_segment) => line_segment.end(),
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
    pub(in crate::geom) fn approx_max_deviation_with_ts(
        curve: &impl ParamCurve,
        segments: &[ArcOrLineSegment],
        extra_ts: &[f64],
    ) -> f64 {
        const MAX_SAMPLES: u32 = 400;
        let mut ts: Vec<f64> = (0..=MAX_SAMPLES)
            .map(|step| f64::from(step) / f64::from(MAX_SAMPLES))
            .chain(extra_ts.iter().copied().filter(|t| (0.0..=1.0).contains(t)))
            .collect();
        ts.sort_by(f64::total_cmp);
        ts.dedup();
        let ref_pts: Vec<(f64, Point)> = ts.into_iter().map(|t| (t, curve.sample(t))).collect();

        // Pre-resolve `SvgArc::to_arc()` once per segment instead of repeating ~106-bit
        // endpoint-to-center reconstruction inside the `MAX_SAMPLES` inner loop.
        enum ResolvedSeg {
            Arc(super::Arc),
            Line(super::LineSegment),
        }
        let resolved: Vec<ResolvedSeg> = segments
            .iter()
            .map(|seg| match seg {
                ArcOrLineSegment::Arc(svg_arc) => ResolvedSeg::Arc(svg_arc.to_arc()),
                ArcOrLineSegment::Line(line) => ResolvedSeg::Line(*line),
            })
            .collect();

        // Forward direction: curve -> emitted segments.
        let forward = ref_pts
            .iter()
            .map(|&(_, sample_point)| {
                resolved
                    .iter()
                    .map(|segment| match segment {
                        ResolvedSeg::Arc(arc) => {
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
                        ResolvedSeg::Line(line) => {
                            (line.closest_point(sample_point) - sample_point).length()
                        }
                    })
                    .fold(f64::INFINITY, f64::min)
            })
            .fold(0.0_f64, f64::max);

        // Reverse direction: emitted segments -> curve (catches flipped large_arc/sweep flags,
        // stray bulges outside tolerance, and non-monotonic arc midpoints).
        let stride = (resolved.len() / 256).max(1);
        let mut reverse = 0.0_f64;
        for (idx, segment) in resolved.iter().enumerate() {
            if idx % stride != 0 {
                continue;
            }
            match segment {
                ResolvedSeg::Arc(arc) => {
                    for t in [0.25, 0.5, 0.75] {
                        reverse = reverse.max(point_to_curve_dist(curve, &ref_pts, arc.sample(t)));
                    }
                }
                ResolvedSeg::Line(line) => {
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
        tc.event_value(
            "flatten_arcs/segment_count",
            f64::from(u32::try_from(segments.len()).expect("test segment count fits in u32")),
        );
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

        let first_start = first.start();
        let last_end = segments.last().unwrap().end();
        assert_eq!(first_start, cbs.from);
        assert_eq!(last_end, cbs.to);

        for [a, b] in segments.array_windows::<2>() {
            let prev_end = a.end();
            let next_start = b.start();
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
            dist <= tolerance + crate::geom::PAIR_ROUNDOFF_EPSILON * coord_scale,
            "Hausdorff distance {dist} exceeds tolerance {tolerance} for {cbs:?}"
        );

        // Exercise direct `FlattenWithArcs for QuadraticBezierSegment` across general, collinear,
        // and hairpin quadratics.
        let qbs = tc.draw(quadratic_bezier(BOUNDS));
        let q_segments = FlattenWithArcs::flattened(&qbs, tolerance);
        tc.event_value(
            "flatten_arcs/qbs_segment_count",
            f64::from(u32::try_from(q_segments.len()).expect("test segment count fits in u32")),
        );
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
                .max(crate::geom::PAIR_ROUNDOFF_EPSILON * q_scale);
            assert!(
                0.5 * q_extent <= eff_tol + crate::geom::PAIR_ROUNDOFF_EPSILON * q_scale,
                "empty QBS arc flattening exceeded tolerance: qbs={qbs:?}, tol={tolerance}"
            );
        } else {
            assert_eq!(q_segments.first().unwrap().start(), qbs.from);
            assert_eq!(q_segments.last().unwrap().end(), qbs.to);
            for [a, b] in q_segments.array_windows::<2>() {
                assert_eq!(a.end(), b.start());
            }
            let q_dist = approx_max_deviation_with_ts(&qbs, &q_segments, &qbs_apex_ts(&qbs));
            assert!(
                q_dist <= tolerance + crate::geom::PAIR_ROUNDOFF_EPSILON * q_scale,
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
                // Circular curved `SvgArc` must emit itself as a single circular arc (never over-split).
                let resolved = arc.to_arc();
                if resolved.is_circular() && resolved.radii.x != 0.0 && resolved.radii.y != 0.0 {
                    assert_eq!(
                        segments,
                        vec![ArcOrLineSegment::Arc(arc)],
                        "circular SvgArc was not preserved as a single arc: {arc:?}"
                    );
                }
                (resolved, arc.from, arc.to, segments)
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
                (raw, raw.start(), raw.end(), segments)
            };

        tc.event_value(
            "flatten_svg_arc/segment_count",
            f64::from(u32::try_from(segments.len()).expect("test segment count fits in u32")),
        );
        assert_segments_sane(&segments);
        let [first, ..] = segments.as_slice() else {
            panic!("arc flattening must emit at least one segment");
        };

        let first_start = first.start();
        let last_end = segments.last().unwrap().end();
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
            assert_eq!(a.end(), b.start(), "arc join discontinuity");
        }

        let dist = approx_max_deviation_with_ts(&raw_arc, &segments, &arc_axis_ts(&raw_arc));
        assert!(
            dist <= tolerance + crate::geom::PAIR_ROUNDOFF_EPSILON * coord_scale,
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

        let tolerance = 10.0_f64.powf(tc.draw(coord(-6.5, 0.5)));
        match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(4),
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
                    .max(crate::geom::PAIR_ROUNDOFF_EPSILON * scale);
                for [a, b] in segs.array_windows::<2>() {
                    assert_eq!(a.end(), b.start(), "high-eccentricity join discontinuity");
                }
                let err = approx_max_deviation_with_ts(&arc, &segs, &arc_axis_ts(&arc));
                assert!(
                    err <= eff_tol + crate::geom::PAIR_ROUNDOFF_EPSILON * scale,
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
                    .max(crate::geom::PAIR_ROUNDOFF_EPSILON * scale);
                if segs.is_empty() {
                    assert_eq!(cbs.from, cbs.to);
                    assert!(cbs.approx_linear(eff_tol));
                } else {
                    assert_eq!(segs.first().unwrap().start(), cbs.from);
                    assert_eq!(segs.last().unwrap().end(), cbs.to);
                    for [a, b] in segs.array_windows::<2>() {
                        assert_eq!(a.end(), b.start());
                    }
                    let err = approx_max_deviation_with_ts(&cbs, &segs, &cbs_critical_ts(&cbs));
                    assert!(
                        err <= eff_tol + crate::geom::PAIR_ROUNDOFF_EPSILON * scale,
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
                    .max(crate::geom::PAIR_ROUNDOFF_EPSILON * scale);
                if segs.is_empty() {
                    assert_eq!(qbs.from, qbs.to);
                    assert!(qbs.approx_linear(eff_tol));
                } else {
                    assert_eq!(segs.first().unwrap().start(), qbs.from);
                    assert_eq!(segs.last().unwrap().end(), qbs.to);
                    for [a, b] in segs.array_windows::<2>() {
                        assert_eq!(a.end(), b.start());
                    }
                    let err = approx_max_deviation_with_ts(&qbs, &segs, &qbs_apex_ts(&qbs));
                    assert!(
                        err <= eff_tol + crate::geom::PAIR_ROUNDOFF_EPSILON * scale,
                        "far qbs err={err} > eff_tol={eff_tol} for {qbs:?}"
                    );
                }
            }
            3 => {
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
                            (a.start() - b.end()).length() <= 1e-10 * scale
                                && (a.end() - b.start()).length() <= 1e-10 * scale,
                            "symmetric cubic reversal mismatch: fwd={a:?}, rev={b:?}"
                        );
                    }
                    // Mirror symmetry across x = 0: `fwd[i]` mirrors `rev[i]` via `(x, y) <-> (-x, y)`.
                    for (a, m) in fwd.iter().zip(rev.iter()) {
                        assert!(
                            (a.start().x + m.start().x).abs() <= 1e-10 * scale
                                && (a.start().y - m.start().y).abs() <= 1e-10 * scale
                                && (a.end().x + m.end().x).abs() <= 1e-10 * scale
                                && (a.end().y - m.end().y).abs() <= 1e-10 * scale,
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
                            (a.start() - b.end()).length() <= 1e-10 * scale
                                && (a.end() - b.start()).length() <= 1e-10 * scale,
                            "symmetric ellipse reversal mismatch: fwd={a:?}, rev={b:?}"
                        );
                    }
                    // Mirror symmetry across y = 0: `fwd[i]` mirrors `rev[i]` via `(x, y) <-> (x, -y)`.
                    for (a, m) in fwd.iter().zip(rev.iter()) {
                        assert!(
                            (a.start().x - m.start().x).abs() <= 1e-10 * scale
                                && (a.start().y + m.start().y).abs() <= 1e-10 * scale
                                && (a.end().x - m.end().x).abs() <= 1e-10 * scale
                                && (a.end().y + m.end().y).abs() <= 1e-10 * scale,
                            "symmetric ellipse mirror mismatch: fwd={a:?}, mirror={m:?}"
                        );
                    }
                }
            }
            // Strongly asymmetric quarter-ellipse (major-axis sharp tip to minor-axis flat side)
            // and extreme-scale `1e160` cubic (exercises asymmetric outside-in steps & overflow-safe
            // `points_within_baseline_limit`).
            _ => {
                tc.event("arcs_edge/asymmetric_and_huge_scale");
                let rx = tc.draw(coord(5.0, 50.0));
                let ry = rx / 10.0_f64.powf(tc.draw(coord(2.5, 4.0)));
                let flip = tc.draw(hegel::generators::booleans());
                let arc = Arc {
                    center: Point::new(0.0, 0.0),
                    radii: vector(rx, ry),
                    start_angle: Angle::radians(if flip { consts::FRAC_PI_2 } else { 0.0 }),
                    sweep_angle: Angle::radians(if flip {
                        -consts::FRAC_PI_2
                    } else {
                        consts::FRAC_PI_2
                    }),
                    x_rotation: Angle::zero(),
                };
                let tight_tol = tolerance.min(1e-5);
                let segs = FlattenWithArcs::flattened(&arc, tight_tol);
                assert_segments_sane(&segs);
                assert!(segs.len() < 10_000);
                let eff_tol = tight_tol.max(crate::geom::SQRT_EPSILON * rx);
                let err = approx_max_deviation_with_ts(&arc, &segs, &arc_axis_ts(&arc));
                assert!(
                    err <= eff_tol + crate::geom::PAIR_ROUNDOFF_EPSILON * rx,
                    "asymmetric ellipse err={err} > eff_tol={eff_tol}"
                );
                // Extreme `1e160` scale where `delta.square_length()` overflows `f64::MAX`,
                // near-`f64::MAX` tolerance overflowing `tolerance * 2.0`, closed zero-chord
                // hairpin quadratic within tolerance, and extreme `1e9:1` eccentric ellipse.
                let huge = Transform::scale(1e160, 1e160);
                let c_huge = tc.draw(cubic_bezier(BOUNDS)).transformed(&huge);
                let hsegs = FlattenWithArcs::flattened(&c_huge, 1e158);
                assert_segments_sane(&hsegs);
                let q_any = tc.draw(quadratic_bezier(BOUNDS));
                let max_tol_segs = FlattenWithArcs::flattened(&q_any, f64::MAX * 0.75);
                assert_segments_sane(&max_tol_segs);
                let hairpin_q = crate::geom::curves::QuadraticBezierSegment {
                    from: q_any.from,
                    ctrl: q_any.from + vector(tolerance * 0.25, -tolerance * 0.25),
                    to: q_any.from,
                };
                assert_eq!(
                    FlattenWithArcs::flattened(&hairpin_q, tolerance),
                    Vec::new()
                );
                let needle_arc = Arc {
                    center: Point::new(0.0, 0.0),
                    radii: vector(rx, rx * 1e-9),
                    start_angle: Angle::radians(0.0),
                    sweep_angle: Angle::radians(consts::FRAC_PI_2),
                    x_rotation: Angle::zero(),
                };
                let nsegs = FlattenWithArcs::flattened(&needle_arc, 1e-5 * rx);
                assert_segments_sane(&nsegs);
                // Far-offset sub-ULP chord collapse on a curved arc (`center ~ 1e15`, tiny sweep
                // sub-spans where `chord.from == chord.to`), subnormal `1e-308` quadratic
                // (`inv_r` overflow in `normalize_bezier_to_circular_arc`), and `±1e308`
                // chord-overflow arc (`!scale.is_finite()` in `from_three_points`).
                let far_arc = Arc {
                    center: Point::new(1e15, -1e15),
                    radii: vector(rx * 100.0, rx * 25.0),
                    start_angle: Angle::radians(0.2),
                    sweep_angle: Angle::radians(1.0),
                    x_rotation: Angle::zero(),
                };
                let fsegs = FlattenWithArcs::flattened(&far_arc, 1e-4);
                assert_segments_sane(&fsegs);
                let tiny_q = crate::geom::curves::QuadraticBezierSegment {
                    from: Point::new(0.0, 0.0),
                    ctrl: Point::new(rx * 1e-309, rx * 1e-309),
                    to: Point::new(2.0 * rx * 1e-309, 0.0),
                };
                let tsegs = FlattenWithArcs::flattened(&tiny_q, 1e-312);
                assert_segments_sane(&tsegs);
                let chord_ovf_arc = Arc {
                    center: Point::new(0.0, 0.0),
                    radii: vector(1e308, 0.5e308),
                    start_angle: Angle::radians(-1.25),
                    sweep_angle: Angle::radians(2.5),
                    x_rotation: Angle::zero(),
                };
                let covf_segs = FlattenWithArcs::flattened(&chord_ovf_arc, 1e306);
                assert!(covf_segs.len() < 10_000);
                assert!(covf_segs.iter().all(|s| match s {
                    ArcOrLineSegment::Arc(a) =>
                        a.from.x.is_finite() && a.to.x.is_finite() && a.radii.x.is_finite(),
                    ArcOrLineSegment::Line(l) => l.from.x.is_finite() && l.to.x.is_finite(),
                }));
            }
        }
    }

    /// Direct contract test on `outside_in_flatten` under arbitrary/adversarial `try_fit` oracles
    /// (always-fail ULP fallback, left-only/right-only asymmetric progress, non-monotone fitters
    /// where Case 1 midpoint split fails, and zero-length snapped endpoints): verifies bounded
    /// termination, exact endpoint preservation, continuity, and zero-length suppression.
    #[hegel::test]
    fn outside_in_flatten_terminates_and_preserves_continuity_under_arbitrary_fitters(
        tc: TestCase,
    ) {
        let q = tc.draw(quadratic_bezier(BOUNDS));
        let regime = tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(4),
        );
        let chord_len = (q.to - q.from).length();
        tc.assume(chord_len >= 1e-2);

        let mut acc = Vec::new();
        match regime {
            // 0: Always-fail fitter -> exercises Phase A ULP stops and ULP direct-chord fallback.
            0 => {
                tc.event("outside_in/always_fail_ulp");
                super::outside_in_flatten(&q, 1e-3, |_, _| super::FitResult::NeedsSplit, &mut acc);
                assert_eq!(acc.len(), 1);
                assert_eq!(acc.first().map(ArcOrLineSegment::start), Some(q.from));
                assert_eq!(acc.first().map(ArcOrLineSegment::end), Some(q.to));
            }
            // 1: Left-only asymmetric fitter (only fits spans anchored at `q.from` up to threshold,
            //    failing on the right side) -> exercises Case 3 `best_left` & Phase B ULP refine.
            1 => {
                tc.event("outside_in/left_only_asymmetric");
                let cap = if tc.draw(hegel::generators::booleans()) {
                    chord_len * 0.4
                } else {
                    chord_len * 1e-13
                };
                super::outside_in_flatten(
                    &q,
                    cap,
                    |sub, limit| {
                        let span_len = (sub.to - sub.from).length();
                        if sub.from == q.from && span_len <= limit && span_len > 0.0 {
                            super::FitResult::Emit(ArcOrLineSegment::Line(sub.baseline()))
                        } else {
                            super::FitResult::NeedsSplit
                        }
                    },
                    &mut acc,
                );
                assert_segments_sane(&acc);
                assert_eq!(acc.first().map(ArcOrLineSegment::start), Some(q.from));
                assert_eq!(acc.last().map(ArcOrLineSegment::end), Some(q.to));
            }
            // 2: Right-only asymmetric fitter -> mirror of regime 1 exercising Case 3 `best_right`
            //    and backward Phase B ULP refinement.
            2 => {
                tc.event("outside_in/right_only_asymmetric");
                let cap = if tc.draw(hegel::generators::booleans()) {
                    chord_len * 0.4
                } else {
                    chord_len * 1e-13
                };
                super::outside_in_flatten(
                    &q,
                    cap,
                    |sub, limit| {
                        let span_len = (sub.to - sub.from).length();
                        if sub.to == q.to && span_len <= limit && span_len > 0.0 {
                            super::FitResult::Emit(ArcOrLineSegment::Line(sub.baseline()))
                        } else {
                            super::FitResult::NeedsSplit
                        }
                    },
                    &mut acc,
                );
                assert_segments_sane(&acc);
                assert_eq!(acc.first().map(ArcOrLineSegment::start), Some(q.from));
                assert_eq!(acc.last().map(ArcOrLineSegment::end), Some(q.to));
            }
            // 3: Non-monotone length-band fitter where `[0.55, 0.80] * chord` fits on both sides
            //    (`l_ok >= r_ok`), while the midpoint split (`~0.50 * chord`) fails Case 1 -> falls
            //    through to Case 3 advancing `best_left`.
            3 => {
                tc.event("outside_in/non_monotone_case1_fallback");
                super::outside_in_flatten(
                    &q,
                    chord_len,
                    |sub, total| {
                        let len = (sub.to - sub.from).length();
                        if (0.55 * total..=0.80 * total).contains(&len) || len <= 0.25 * total {
                            super::FitResult::Emit(ArcOrLineSegment::Line(sub.baseline()))
                        } else {
                            super::FitResult::NeedsSplit
                        }
                    },
                    &mut acc,
                );
                assert_segments_sane(&acc);
                assert_eq!(acc.first().map(ArcOrLineSegment::start), Some(q.from));
                assert_eq!(acc.last().map(ArcOrLineSegment::end), Some(q.to));
            }
            // 4: Closed curve (`from == to`) with `Emit` returning a line -> exercises
            //    `FitResult::push_snapped_into` dropping zero-length snapped segments.
            _ => {
                tc.event("outside_in/closed_snap_zero_length");
                let closed = crate::geom::curves::QuadraticBezierSegment {
                    from: q.from,
                    ctrl: q.ctrl,
                    to: q.from,
                };
                super::outside_in_flatten(
                    &closed,
                    1.0,
                    |sub, _| super::FitResult::Emit(ArcOrLineSegment::Line(sub.baseline())),
                    &mut acc,
                );
                assert_eq!(acc, Vec::new());
            }
        }
    }
}
