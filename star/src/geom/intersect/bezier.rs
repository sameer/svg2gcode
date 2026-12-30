//! Exact Bézier–Bézier intersections via Bézout resultant implicitization and Bernstein-basis
//! root isolation (Sederberg, Anderson & Goldman 1984; Farouki & Rajan 1987–1988).
//!
//! - `Quad × Quad` → 2×2 Bézout resultant → degree-4 Bernstein polynomial on `[0, 1]`
//! - `Quad × Cubic` → 2×2 Bézout resultant → degree-6 Bernstein polynomial on `[0, 1]`
//! - `Cubic × Cubic` → 3×3 Bézout resultant → degree-9 Bernstein polynomial on `[0, 1]`
//!
//! All curve pairs are normalized into `[-1, 1]²` prior to implicitization, eliminating
//! coordinate-magnitude ULP loss, 2D subdivision, and recursion-budget heuristics.
//!
//! Further reading:
//! - <https://en.wikipedia.org/wiki/B%C3%A9zout_matrix>
//! - <https://en.wikipedia.org/wiki/Resultant>
//! - <https://en.wikipedia.org/wiki/Implicitization>

use smallvec::{SmallVec, smallvec};

use super::{Intersections, clean_intersections};
use crate::geom::{
    EPS_POW_1_4, EPS_POW_2_3, EPS_POW_3_4, PAIR_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{
        CubicBezierSegment, LineSegment, QuadraticBezierSegment, polish_curve_pair,
        roots::{
            bernstein_add, bernstein_elevate, bernstein_mul, bernstein_scale, bernstein_sub,
            solve_bernstein_on_unit_interval, solve_cubic_on, solve_quadratic,
        },
    },
    primitives::{Box2D, DoubleDouble, Point, Scalar, Vec2, Vector},
    traits::{BoundingBox, ParamCurve, Transformable},
};

/// Parameter margin around `[0, 1]` for candidate roots before Levenberg–Marquardt polishing (`ε^(1/4)`).
const CANDIDATE_PARAM_MARGIN: f64 = EPS_POW_1_4;

/// Relative threshold for detecting degenerate (collinear or coincident) Bézout determinants
/// in normalized `[-1, 1]²` coordinates (`ε^(3/4) ≈ 1.8e-12`).
const BEZOUT_DEGENERATE_TOL: f64 = EPS_POW_3_4;

/// Relative threshold below which a normalized cubic's `t^3` term or a single coordinate axis's
/// power-basis polynomial is negligible (`18·ε`, covering `Quad::to_cubic` degree-elevation error).
const NEAR_QUADRATIC_TOL: f64 = 18.0 * f64::EPSILON;

/// Worst-case ~106-bit Bernstein Bézout resultant cancellation noise floor (`256·ε_dd`).
const BEZOUT_RESULTANT_ROUNDOFF: DoubleDouble = DoubleDouble::EPSILON.mul_pow2(256.0);

/// Classifies a normalized Bézier segment as either collinear (with its dominant direction
/// vector for direct line-curve intersection) or curved (with its cross-product conditioning
/// scale for choosing which curve to implicitize).
#[derive(Copy, Clone)]
pub(super) enum CurveShape {
    Collinear(Vector),
    Curved(f64),
}

/// Returns `true` when `rhs` should be the implicitized/collinear curve instead of `lhs`:
/// collinear curves always take the exact line-curve fast path; otherwise the better-conditioned
/// (more strongly curved) segment is implicitized.
fn prefer_rhs_for_implicitization(lhs: CurveShape, rhs: CurveShape) -> bool {
    match (lhs, rhs) {
        (CurveShape::Collinear(_), _) => false,
        (_, CurveShape::Collinear(_)) => true,
        (CurveShape::Curved(k1), CurveShape::Curved(k2)) => k2 > k1,
    }
}

/// Power-basis representation `∑_{k=0}^{N-1} c_k · t^k` of a degree-`(N - 1)` Bézier curve
/// (`N = 3` for quadratic, `N = 4` for cubic) generic over [`Scalar`] (`f64` or [`DoubleDouble`]).
#[derive(Copy, Clone)]
struct MonomialCurve<S, const N: usize>([Vec2<S>; N]);

impl<S: Scalar, const N: usize> MonomialCurve<S, N> {
    #[inline]
    fn eval(&self, t: S) -> Vec2<S> {
        let mut acc = Vec2::<S>::default();
        for &c in self.0.iter().rev() {
            acc = Vec2::new(acc.x.mul_add(t, c.x), acc.y.mul_add(t, c.y));
        }
        acc
    }

    fn params_at_point(&self, target: Vec2<S>) -> SmallVec<[f64; 6]> {
        let Some((&c0_pt, higher)) = self.0.split_first() else {
            return SmallVec::new();
        };
        let c0 = c0_pt - target;
        let x_norm = higher.iter().map(|c| c.x.abs()).fold(S::ZERO, S::max);
        let y_norm = higher.iter().map(|c| c.y.abs()).fold(S::ZERO, S::max);
        let max_norm = x_norm.max(y_norm);
        if max_norm == S::ZERO {
            return SmallVec::new();
        }
        let thresh = S::from_f64(NEAR_QUADRATIC_TOL) * max_norm;
        let lo = S::from_f64(-CANDIDATE_PARAM_MARGIN);
        let hi = S::from_f64(1.0 + CANDIDATE_PARAM_MARGIN);
        let mut raw = SmallVec::<[S; 6]>::new();
        let mut solve_axis = |extract: fn(Vec2<S>) -> S| match higher {
            [c1, c2] => raw.extend(solve_quadratic(extract(*c2), extract(*c1), extract(c0))),
            [c1, c2, c3] => raw.extend(solve_cubic_on(
                extract(*c3),
                extract(*c2),
                extract(*c1),
                extract(c0),
                lo,
                hi,
            )),
            _ => {}
        };
        if x_norm > thresh {
            solve_axis(|v| v.x);
        }
        if y_norm > thresh {
            solve_axis(|v| v.y);
        }
        filter_and_dedup_params(|t| self.eval(t), target, raw)
    }
}

impl<const N: usize> MonomialCurve<f64, N> {
    /// Classifies a normalized `[-1, 1]²` curve as collinear (with its dominant tangent/chord
    /// direction) or curved (with its largest cross-product conditioning scale).
    fn shape(&self) -> CurveShape {
        let Some((_, higher)) = self.0.split_first() else {
            return CurveShape::Collinear(Vector::zero());
        };
        let mut max_cross = 0.0_f64;
        for (i, &ci) in higher.iter().enumerate() {
            for &cj in higher.iter().skip(i + 1) {
                max_cross = max_cross.max(cj.cross(ci).abs());
            }
        }
        let poly_scale = higher.iter().map(|c| c.length()).fold(0.0_f64, f64::max);
        if max_cross <= BEZOUT_DEGENERATE_TOL * poly_scale * poly_scale.max(BEZOUT_DEGENERATE_TOL) {
            let dir = higher
                .iter()
                .copied()
                .max_by(|a, b| a.square_length().total_cmp(&b.square_length()))
                .unwrap_or_default()
                .to_vec();
            CurveShape::Collinear(dir)
        } else {
            CurveShape::Curved(max_cross)
        }
    }
}

impl<S: Scalar> MonomialCurve<S, 3> {
    fn from_ctrl(ctrl: &[Vec2<S>]) -> Self {
        let p0 = ctrl.first().copied().unwrap_or_default();
        let p1 = ctrl.get(1).copied().unwrap_or(p0);
        let p2 = ctrl.get(2).copied().unwrap_or(p1);
        Self([p0, (p1 - p0).scale(S::TWO), (p0 - p1) + (p2 - p1)])
    }

    #[inline]
    fn from_qbs(q: &QuadraticBezierSegment) -> Self {
        let p0 = Vec2::from_point(q.from);
        let p1 = Vec2::from_point(q.ctrl);
        let p2 = Vec2::from_point(q.to);
        Self([p0, (p1 - p0).scale(S::TWO), (p0 - p1) + (p2 - p1)])
    }
}

impl<S: Scalar> MonomialCurve<S, 4> {
    fn from_ctrl(ctrl: &[Vec2<S>]) -> Self {
        let p0 = ctrl.first().copied().unwrap_or_default();
        let p1 = ctrl.get(1).copied().unwrap_or(p0);
        let p2 = ctrl.get(2).copied().unwrap_or(p1);
        let p3 = ctrl.get(3).copied().unwrap_or(p2);
        let three = S::from_f64(3.0);
        Self([
            p0,
            (p1 - p0).scale(three),
            ((p0 - p1) + (p2 - p1)).scale(three),
            (p3 - p0) + (p1 - p2).scale(three),
        ])
    }

    #[inline]
    fn from_cbs(c: &CubicBezierSegment) -> Self {
        let p0 = Vec2::from_point(c.from);
        let p1 = Vec2::from_point(c.ctrl1);
        let p2 = Vec2::from_point(c.ctrl2);
        let p3 = Vec2::from_point(c.to);
        let three = S::from_f64(3.0);
        Self([
            p0,
            (p1 - p0).scale(three),
            ((p0 - p1) + (p2 - p1)).scale(three),
            (p3 - p0) + (p1 - p2).scale(three),
        ])
    }

    #[inline]
    fn truncate_to_quadratic(self) -> MonomialCurve<S, 3> {
        let [c0, c1, c2, _] = self.0;
        MonomialCurve([c0, c1, c2])
    }
}

/// Internal abstraction unifying quadratic (degree 2) and cubic (degree 3) Bézier segments
/// across line, arc, and Bézier–Bézier intersection routines.
pub(super) trait BezierCurve:
    ParamCurve + Transformable + BoundingBox + Intersections<LineSegment> + Sized
{
    /// Polynomial degree (`2` for quadratic, `3` for cubic).
    const DEGREE: usize;

    /// Control polygon points in Bernstein order (`len == DEGREE + 1`).
    fn control_points(&self) -> SmallVec<[Point; 4]>;

    /// Fast (control-polygon or exact) bounding box for quick intersection rejection.
    fn fast_bounds(&self) -> Box2D;

    /// Applies `f` to every control point (preserving exact subtraction-before-scale order).
    fn map_points(&self, f: impl Fn(Point) -> Point) -> Self;

    /// Solves the scalar signed-distance polynomial `(self(t) - origin) · normal = 0`.
    fn solve_signed_distance(&self, origin: Point, normal: Vector) -> SmallVec<[f64; 3]>;

    /// Solves for all parameters `t` where `self(t) == target` (in normalized coordinates).
    fn params_at_point(&self, target: Point) -> SmallVec<[f64; 6]>;

    /// Classifies a normalized curve as collinear (with its line direction) or curved.
    fn shape(&self) -> CurveShape;
}

impl BezierCurve for QuadraticBezierSegment {
    const DEGREE: usize = 2;

    fn control_points(&self) -> SmallVec<[Point; 4]> {
        smallvec![self.from, self.ctrl, self.to]
    }

    fn fast_bounds(&self) -> Box2D {
        self.bounding_box()
    }

    fn map_points(&self, f: impl Fn(Point) -> Point) -> Self {
        Self {
            from: f(self.from),
            ctrl: f(self.ctrl),
            to: f(self.to),
        }
    }

    fn solve_signed_distance(&self, origin: Point, normal: Vector) -> SmallVec<[f64; 3]> {
        let d0 = (self.from - origin).dot(normal);
        let d1 = (self.ctrl - origin).dot(normal);
        let d2 = (self.to - origin).dot(normal);
        // d(t) = ((d2 - d1) - (d1 - d0))*t^2 + 2*(d1 - d0)*t + d0
        let dd0 = d1 - d0;
        let dd1 = d2 - d1;
        solve_quadratic(dd1 - dd0, 2.0 * dd0, d0)
            .into_iter()
            .collect()
    }

    fn params_at_point(&self, target: Point) -> SmallVec<[f64; 6]> {
        MonomialCurve::<f64, 3>::from_qbs(self).params_at_point(Vec2::from_point(target))
    }

    fn shape(&self) -> CurveShape {
        MonomialCurve::<f64, 3>::from_qbs(self).shape()
    }
}

impl BezierCurve for CubicBezierSegment {
    const DEGREE: usize = 3;

    fn control_points(&self) -> SmallVec<[Point; 4]> {
        smallvec![self.from, self.ctrl1, self.ctrl2, self.to]
    }

    fn fast_bounds(&self) -> Box2D {
        self.control_polygon_bounds()
    }

    fn map_points(&self, f: impl Fn(Point) -> Point) -> Self {
        Self {
            from: f(self.from),
            ctrl1: f(self.ctrl1),
            ctrl2: f(self.ctrl2),
            to: f(self.to),
        }
    }

    fn solve_signed_distance(&self, origin: Point, normal: Vector) -> SmallVec<[f64; 3]> {
        let d0 = (self.from - origin).dot(normal);
        let d1 = (self.ctrl1 - origin).dot(normal);
        let d2 = (self.ctrl2 - origin).dot(normal);
        let d3 = (self.to - origin).dot(normal);
        let dd0 = d1 - d0;
        let dd1 = d2 - d1;
        let dd2 = d3 - d2;
        let a = (dd2 - dd1) - (dd1 - dd0);
        let b = 3.0 * (dd1 - dd0);
        let c = 3.0 * dd0;
        solve_cubic_on(
            a,
            b,
            c,
            d0,
            -CANDIDATE_PARAM_MARGIN,
            1.0 + CANDIDATE_PARAM_MARGIN,
        )
    }

    fn params_at_point(&self, target: Point) -> SmallVec<[f64; 6]> {
        MonomialCurve::<f64, 4>::from_cbs(self).params_at_point(Vec2::from_point(target))
    }

    fn shape(&self) -> CurveShape {
        MonomialCurve::<f64, 4>::from_cbs(self).shape()
    }
}

/// Evaluates a degree-2 or degree-3 Bézier curve given by `ctrl` at `t` in ~106-bit [`DoubleDouble`].
pub(super) fn eval_bezier(ctrl: &[Vec2<DoubleDouble>], t: DoubleDouble) -> Vec2<DoubleDouble> {
    let mut work: SmallVec<[Vec2<DoubleDouble>; 4]> = SmallVec::from_slice(ctrl);
    let n = work.len();
    for level in 1..n {
        for i in 0..(n - level) {
            if let (Some(&a), Some(&b)) = (work.get(i), work.get(i + 1))
                && let Some(slot) = work.get_mut(i)
            {
                *slot = a.lerp(b, t);
            }
        }
    }
    work.first().copied().unwrap_or_default()
}

/// Evaluates the derivative of a degree-2 or degree-3 Bézier curve `ctrl` at `t` in ~106-bit [`DoubleDouble`].
pub(super) fn eval_bezier_deriv(
    ctrl: &[Vec2<DoubleDouble>],
    t: DoubleDouble,
) -> Vec2<DoubleDouble> {
    let n = ctrl.len();
    if n <= 1 {
        return Vec2::default();
    }
    let deg = DoubleDouble::from_f64((n - 1) as f64);
    let mut diffs: SmallVec<[Vec2<DoubleDouble>; 3]> = SmallVec::with_capacity(n - 1);
    for pair in ctrl.windows(2) {
        if let [a, b] = *pair {
            diffs.push((b - a).scale(deg));
        }
    }
    eval_bezier(&diffs, t)
}

/// Filters out spurious other-branch roots whose 2D distance to `target` exceeds the pre-polish
/// displacement scale (`CANDIDATE_PARAM_MARGIN` on normalized `[-1, 1]²` curves with `O(1)` speed),
/// and deduplicates remaining candidates from both coordinate axes within `S::UNIT_DEDUP_TOL`.
fn filter_and_dedup_params<S: Scalar>(
    eval: impl Fn(S) -> Vec2<S>,
    target: Vec2<S>,
    raw: SmallVec<[S; 6]>,
) -> SmallVec<[f64; 6]> {
    let max_err_sq = S::from_f64(CANDIDATE_PARAM_MARGIN * CANDIDATE_PARAM_MARGIN);
    let dedup = S::UNIT_DEDUP_TOL;
    let mut out = SmallVec::<[S; 6]>::new();
    for t in raw {
        if !t.is_finite() {
            continue;
        }
        let err_sq = (eval(t) - target).square_length();
        if err_sq > max_err_sq {
            continue;
        }
        if let Some(existing) = out.iter_mut().find(|&&mut e| (e - t).abs() <= dedup) {
            let existing_err_sq = (eval(*existing) - target).square_length();
            if err_sq < existing_err_sq {
                *existing = t;
            }
        } else {
            out.push(t);
        }
    }
    out.into_iter().map(S::to_f64).collect()
}

/// Affine normalization mapping a pair of curves into `[-1, 1]²` (preserving parameter values),
/// supporting `f64` curve mapping and exact ~106-bit [`DoubleDouble`] control-polygon mapping.
struct UnitBoxFrame {
    union_min: Point,
    union_max: Point,
    origin: Point,
    inv_scale: f64,
    /// World-space `8ε · coord_scale` roundoff mapped into normalized `[-1, 1]²` space.
    norm_roundoff: f64,
}

impl UnitBoxFrame {
    fn from_boxes(b1: Box2D, b2: Box2D) -> Option<Self> {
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
        let pad = PAIR_ROUNDOFF_EPSILON * coord_scale;
        if !b1.intersects_with_margin(&b2, pad) {
            return None;
        }
        let union = b1.union(&b2);
        let extent = (union.max.x - union.min.x).max(union.max.y - union.min.y);
        if extent == 0.0 || !extent.is_finite() {
            return None;
        }
        let inv_scale = 2.0 / extent;
        let origin = Point::new(
            f64::midpoint(union.min.x, union.max.x),
            f64::midpoint(union.min.y, union.max.y),
        );
        Some(Self {
            union_min: union.min,
            union_max: union.max,
            origin,
            inv_scale,
            norm_roundoff: (pad * inv_scale).min(SQRT_EPSILON),
        })
    }

    fn map_point(&self, p: Point) -> Point {
        Point::zero() + (p - self.origin) * self.inv_scale
    }

    fn map_curve<C: BezierCurve>(&self, curve: &C) -> C {
        curve.map_points(|p| self.map_point(p))
    }

    fn map_ctrl<C: BezierCurve>(&self, curve: &C) -> SmallVec<[Vec2<DoubleDouble>; 4]> {
        let u_min = Vec2::<DoubleDouble>::from_point(self.union_min);
        let u_max = Vec2::<DoubleDouble>::from_point(self.union_max);
        let extent = (u_max.x - u_min.x).max(u_max.y - u_min.y);
        let inv_scale = DoubleDouble::TWO / extent;
        let origin = u_min.midpoint(u_max);
        curve
            .control_points()
            .into_iter()
            .map(|p| (Vec2::<DoubleDouble>::from_point(p) - origin).scale(inv_scale))
            .collect()
    }
}

/// Refines a candidate intersection `(t1, t2)` on `(c1, c2)` in normalized `[-1, 1]²` space
/// using scale-invariant Levenberg–Marquardt polishing.
fn refine_curve_pair<C1: ParamCurve, C2: ParamCurve>(
    c1: &C1,
    c2: &C2,
    t1: f64,
    t2: f64,
) -> (f64, f64) {
    polish_curve_pair(c1, c2, t1, t2, PAIR_ROUNDOFF_EPSILON, true)
}

/// Enforces Bézout's degree bound (`4` for `Quad×Quad`/`Arc×Quad`, `6` for `Quad×Cubic`/`Arc×Cubic`,
/// `9` for `Cubic×Cubic`): if roundoff duplicates inside a high-order tangent cluster push the count
/// above `max_roots`, iteratively merges the closest pair in `(t, u)` parameter space (keeping the
/// one with smaller 2D residual) so distinct branches at a self-intersection/foldback are preserved.
pub(super) fn enforce_bezout_bound<C1: ParamCurve, C2: ParamCurve>(
    c1: &C1,
    c2: &C2,
    mut out: SmallVec<[(f64, f64); 3]>,
    max_roots: usize,
) -> SmallVec<[(f64, f64); 3]> {
    while out.len() > max_roots {
        let mut best_pair = (0, 1);
        let mut best_dist_sq = f64::INFINITY;
        for i in 0..out.len() {
            let Some(&(ti, ui)) = out.get(i) else {
                continue;
            };
            for j in (i + 1)..out.len() {
                let Some(&(tj, uj)) = out.get(j) else {
                    continue;
                };
                let dt = ti - tj;
                let du = ui - uj;
                let d_sq = dt * dt + du * du;
                if d_sq < best_dist_sq {
                    best_dist_sq = d_sq;
                    best_pair = (i, j);
                }
            }
        }
        let (i, j) = best_pair;
        if let (Some(&(ti, ui)), Some(&(tj, uj))) = (out.get(i), out.get(j)) {
            let res_i = (c1.sample(ti) - c2.sample(ui)).square_length();
            let res_j = (c1.sample(tj) - c2.sample(uj)).square_length();
            if res_j < res_i
                && let Some(slot) = out.get_mut(i)
            {
                *slot = (tj, uj);
            }
            out.remove(j);
        } else {
            break;
        }
    }
    out
}

/// Intersects a normalized collinear Bézier curve `norm1` (lying on the line through `origin`
/// with direction `dir`) with a second normalized Bézier curve `norm2`.
fn intersect_collinear_with_curve<C1: BezierCurve, C2: BezierCurve>(
    norm1: &C1,
    norm2: &C2,
    (line_origin, line_dir): (Point, Vector),
    norm_roundoff: f64,
) -> SmallVec<[(f64, f64); 3]> {
    let d_len = line_dir.length();
    if d_len == 0.0 {
        return smallvec![];
    }
    let normal = line_dir.perp() / d_len;
    let max_dist = norm2
        .control_points()
        .iter()
        .map(|&p| (p - line_origin).dot(normal).abs())
        .fold(0.0_f64, f64::max);
    let eps = EPS_POW_2_3.max(norm_roundoff);
    if max_dist <= eps {
        // Both curves lie on the same line within the solver's residual band (`EPS_POW_2_3`
        // in normalized `[-1, 1]^2` space): reject collinear overlap instead of normalizing noise
        // into spurious isolated roots.
        return smallvec![];
    }
    // If `norm1` is a nearly-straight subcurve of a slightly curved hairpin `norm2`, `norm2` can
    // deviate slightly (> `EPS_POW_2_3`) outside `norm1`'s span while `norm1` still lies
    // wholly on `norm2`. By Bézout's theorem, a line and a non-collinear quadratic/cubic can meet
    // in at most 3 points, so 4 interior points of `norm1` on `norm2` certify coincidence.
    if max_dist <= SQRT_EPSILON
        && is_coincident_overlap(norm2, norm1, eps, |pt| norm2.params_at_point(pt))
    {
        return smallvec![];
    }

    let u_roots = norm2.solve_signed_distance(line_origin, normal);
    let eps_sq = eps * eps;
    let mut results = SmallVec::<[(f64, f64); 3]>::new();
    for u_cand in u_roots {
        if !(-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&u_cand) {
            continue;
        }
        let u_clamped = u_cand.clamp(0.0, 1.0);
        let pt2 = norm2.sample(u_clamped);
        for t_cand in norm1.params_at_point(pt2) {
            if !(-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_cand) {
                continue;
            }
            let (t, u) = refine_curve_pair(norm1, norm2, t_cand, u_clamped);
            if (norm1.sample(t) - norm2.sample(u)).square_length() <= eps_sq {
                results.push((t, u));
            }
        }
    }
    // Check both curves' endpoints directly without 2D polishing so slow-endpoint or grazing
    // contacts at `{0, 1}` are never dropped by polynomial root clipping or sliding.
    for u_end in [0.0, 1.0] {
        let pt2 = norm2.sample(u_end);
        for t_cand in norm1.params_at_point(pt2) {
            if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_cand) {
                let t = t_cand.clamp(0.0, 1.0);
                if (norm1.sample(t) - pt2).square_length() <= eps_sq {
                    results.push((t, u_end));
                }
            }
        }
    }
    for t_end in [0.0, 1.0] {
        let pt1 = norm1.sample(t_end);
        for u_cand in norm2.params_at_point(pt1) {
            if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&u_cand) {
                let u = u_cand.clamp(0.0, 1.0);
                if (pt1 - norm2.sample(u)).square_length() <= eps_sq {
                    results.push((t_end, u));
                }
            }
        }
    }
    enforce_bezout_bound(
        norm1,
        norm2,
        clean_intersections(results),
        C1::DEGREE * C2::DEGREE,
    )
}

/// Checks whether `norm1` and `norm2` share a positive-length overlapping coincident sub-interval
/// inside `[0, 1] × [0, 1]` (covering full coincidence, proper subcurves, and partial overlaps
/// such as those created by `intersect_beziers_with_zoom`), while preserving single-endpoint
/// contacts and rejecting distinct curves via 10 interior samples (> the 3×3 = 9 Bézout bound).
fn is_coincident_overlap<C1: BezierCurve, C2: BezierCurve>(
    norm1: &C1,
    norm2: &C2,
    eps: f64,
    invert_c1: impl Fn(Point) -> SmallVec<[f64; 6]>,
) -> bool {
    let eps_sq = eps * eps;
    let point_on_c1 = |p: Point| {
        invert_c1(p).into_iter().any(|t| {
            (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t)
                && (norm1.sample(t.clamp(0.0, 1.0)) - p).square_length() <= eps_sq
        })
    };

    // Collect all matched boundary parameters on `norm2` (from `norm2`'s own endpoints and
    // `norm1`'s endpoints projected onto `norm2`). Every positive-length coincident overlap
    // between two smooth curves is bounded by endpoints, so sorting the matched parameters and
    // checking each consecutive interval `[u_i, u_{i+1}]` handles folded hairpins where the
    // non-overlapping branch passes back within `eps` of `norm1`.
    let mut bounds = SmallVec::<[f64; 14]>::new();
    for u_end in [0.0, 1.0] {
        if point_on_c1(norm2.sample(u_end)) {
            bounds.push(u_end);
        }
    }
    for t_end in [0.0, 1.0] {
        let p = norm1.sample(t_end);
        for u in norm2.params_at_point(p) {
            if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&u) {
                let uc = u.clamp(0.0, 1.0);
                if (norm2.sample(uc) - p).square_length() <= eps_sq {
                    bounds.push(uc);
                }
            }
        }
    }

    if bounds.len() < 2 {
        return false;
    }
    bounds.sort_by(f64::total_cmp);

    // Verify 10 strictly interior samples across any consecutive interval `[u_lo, u_hi]` of
    // length > `SQRT_EPSILON` (strictly exceeding the 3×3 = 9 Bézout bound so two distinct
    // curves can never pass).
    bounds.windows(2).any(|pair| {
        let [u_lo, u_hi] = *pair else {
            return false;
        };
        if u_hi - u_lo <= SQRT_EPSILON {
            return false;
        }
        (1..=10).all(|k| {
            let u = u_lo + (f64::from(k) / 11.0) * (u_hi - u_lo);
            point_on_c1(norm2.sample(u))
        })
    })
}

/// Bernstein-basis Bézout resultant determinant in ~106-bit [`DoubleDouble`], paired with its
/// forward cancellation and coincidence noise bounds.
struct BezoutResultant {
    coeffs: SmallVec<[DoubleDouble; 10]>,
    term_scale: DoubleDouble,
    coincident_floor: DoubleDouble,
}

impl BezoutResultant {
    /// Builds the 2×2 Bézout resultant determinant `det(M_2(C_2(u)))` in Bernstein basis in
    /// ~106-bit [`DoubleDouble`] for a normalized QBS `p` against `ctrl2` (degree 2 or 3).
    /// Keeping `c2` explicitly factored in Row 0 avoids `O(1 / |c2|)` cancellation on
    /// nearly-straight quadratics.
    fn from_qbs(
        p: &MonomialCurve<DoubleDouble, 3>,
        ctrl2: &[Vec2<DoubleDouble>],
        target_deg: usize,
        norm_roundoff: f64,
    ) -> Self {
        let [c0, c1, c2] = p.0;
        let l21 = c2.cross(c1);
        let qbs_scale = c2.length().max(c1.length());
        let b_l20: SmallVec<[DoubleDouble; 4]> =
            ctrl2.iter().map(|&pt| c2.cross(c0 - pt)).collect();
        let b_l10: SmallVec<[DoubleDouble; 4]> =
            ctrl2.iter().map(|&pt| c1.cross(c0 - pt)).collect();
        let term1 = bernstein_scale(&bernstein_elevate(&b_l10, target_deg), l21);
        let term2 = bernstein_mul(&b_l20, &b_l20);
        let coeffs = bernstein_sub(&term1, &term2);

        let term_scale = term1
            .iter()
            .chain(&term2)
            .map(|v| v.abs())
            .fold(DoubleDouble::ZERO, DoubleDouble::max);
        let eps = DoubleDouble::from_f64(EPS_POW_3_4.max(norm_roundoff));
        // Exact perturbation bound on `det(M_2(p + Δp))` for `|Δp| <= eps`:
        // `|Δ(l21 * l10)| <= eps * |l21| * qbs_scale`, `|Δ(l20^2)| <= eps^2 * qbs_scale^2`.
        let coincident_floor = (eps * l21.abs() * qbs_scale).max(eps * eps * qbs_scale * qbs_scale);
        Self {
            coeffs,
            term_scale,
            coincident_floor,
        }
    }

    /// Shared Bézout-resultant solve pipeline for `QBS×QBS`, `QBS×CBS`, and `CBS×CBS` in ~106-bit
    /// [`DoubleDouble`].
    fn solve<C1: BezierCurve, C2: BezierCurve>(
        mut self,
        c1: &C1,
        c2: &C2,
        ctrl2: &[Vec2<DoubleDouble>],
        norm_roundoff: f64,
        params_c1: impl Fn(Vec2<DoubleDouble>) -> SmallVec<[f64; 6]>,
    ) -> SmallVec<[(f64, f64); 3]> {
        let cancel_floor = BEZOUT_RESULTANT_ROUNDOFF * self.term_scale;
        let eps = EPS_POW_3_4.max(norm_roundoff);
        let eps_s = DoubleDouble::from_f64(eps);

        for c in &mut self.coeffs {
            if c.abs() <= cancel_floor {
                *c = DoubleDouble::ZERO;
            }
        }
        let det_max = self
            .coeffs
            .iter()
            .map(|v| v.abs())
            .fold(DoubleDouble::ZERO, DoubleDouble::max);
        let coincident_tol = (eps_s * self.term_scale).max(self.coincident_floor);
        if det_max <= coincident_tol
            && is_coincident_overlap(c1, c2, eps, |pt| params_c1(Vec2::from_point(pt)))
        {
            return smallvec![];
        }

        let u_roots = solve_bernstein_on_unit_interval(&self.coeffs);

        let eps_sq = eps * eps;
        let mut results = SmallVec::<[(f64, f64); 3]>::new();
        for u_seed in u_roots {
            let pt2_coords = eval_bezier(ctrl2, u_seed);
            let u_seed_f64 = u_seed.to_f64();
            for t_seed in params_c1(pt2_coords) {
                if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_seed) {
                    let (t, u) = refine_curve_pair(c1, c2, t_seed, u_seed_f64);
                    if (c1.sample(t) - c2.sample(u)).square_length() <= eps_sq {
                        results.push((t, u));
                    }
                }
            }
        }
        // Check both curves' endpoints directly without running 2D polishing (which could slide a
        // parameter off the endpoint into the interior along a near-coincident curve).
        for (u_end, pt2_coords) in [
            (0.0, ctrl2.first().copied().unwrap_or_default()),
            (1.0, ctrl2.last().copied().unwrap_or_default()),
        ] {
            let pt2 = pt2_coords.to_point();
            for t_seed in params_c1(pt2_coords) {
                if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_seed) {
                    let t = t_seed.clamp(0.0, 1.0);
                    if (c1.sample(t) - pt2).square_length() <= eps_sq {
                        results.push((t, u_end));
                    }
                }
            }
        }
        for t_end in [0.0, 1.0] {
            let pt1 = c1.sample(t_end);
            for u_seed in c2.params_at_point(pt1) {
                if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&u_seed) {
                    let u = u_seed.clamp(0.0, 1.0);
                    if (pt1 - c2.sample(u)).square_length() <= eps_sq {
                        results.push((t_end, u));
                    }
                }
            }
        }
        enforce_bezout_bound(
            c1,
            c2,
            clean_intersections(results),
            C1::DEGREE * C2::DEGREE,
        )
    }
}

/// Implicitizes a normalized QBS `qbs` via its 2×2 Bézout resultant matrix in ~106-bit
/// [`DoubleDouble`] and intersects it with a normalized Bézier curve `norm2` (degree 2 or 3).
fn implicit_qbs_intersections<C2: BezierCurve>(
    qbs: &QuadraticBezierSegment,
    norm2: &C2,
    ctrl1: &[Vec2<DoubleDouble>],
    ctrl2: &[Vec2<DoubleDouble>],
    norm_roundoff: f64,
) -> SmallVec<[(f64, f64); 3]> {
    if let CurveShape::Collinear(dir) = qbs.shape() {
        return intersect_collinear_with_curve(qbs, norm2, (qbs.from, dir), norm_roundoff);
    }
    let p = MonomialCurve::<DoubleDouble, 3>::from_ctrl(ctrl1);
    BezoutResultant::from_qbs(&p, ctrl2, 2 * C2::DEGREE, norm_roundoff).solve(
        qbs,
        norm2,
        ctrl2,
        norm_roundoff,
        |pt| p.params_at_point(pt),
    )
}

/// Shared scale-ratio zoom-in and `[-1, 1]²` normalization driver for all Bézier–Bézier pairs
/// (`QBS×QBS`, `QBS×CBS`, `CBS×CBS`): when one segment's bounding extent exceeds `16×` the
/// other's, de Casteljau halving zooms into the overlapping half so normalizing into the union
/// box does not compress the smaller curve and degrade Bézout conditioning.
type NormalizedPairSolver<C1, C2> =
    fn(&C1, &C2, &C1, &C2, &UnitBoxFrame) -> SmallVec<[(f64, f64); 3]>;

fn intersect_beziers_with_zoom<C1: BezierCurve, C2: BezierCurve>(
    a: &C1,
    b: &C2,
    depth: u8,
    solve_normalized: NormalizedPairSolver<C1, C2>,
) -> SmallVec<[(f64, f64); 3]> {
    let b1 = a.fast_bounds();
    let b2 = b.fast_bounds();
    let Some(norm) = UnitBoxFrame::from_boxes(b1, b2) else {
        return smallvec![];
    };

    const MAX_ZOOM_DEPTH: u8 = 16;
    let e1 = b1.width().max(b1.height());
    let e2 = b2.width().max(b2.height());
    if depth < MAX_ZOOM_DEPTH && e2 > 0.0 && e1 > 16.0 * e2 {
        let (left, right) = a.split(0.5);
        let mut out = SmallVec::<[(f64, f64); 3]>::new();
        out.extend(
            intersect_beziers_with_zoom(&left, b, depth + 1, solve_normalized)
                .into_iter()
                .map(|(t, u)| (0.5 * t, u)),
        );
        out.extend(
            intersect_beziers_with_zoom(&right, b, depth + 1, solve_normalized)
                .into_iter()
                .map(|(t, u)| (0.5 + 0.5 * t, u)),
        );
        return enforce_bezout_bound(a, b, clean_intersections(out), C1::DEGREE * C2::DEGREE);
    }
    if depth < MAX_ZOOM_DEPTH && e1 > 0.0 && e2 > 16.0 * e1 {
        let (left, right) = b.split(0.5);
        let mut out = SmallVec::<[(f64, f64); 3]>::new();
        out.extend(
            intersect_beziers_with_zoom(a, &left, depth + 1, solve_normalized)
                .into_iter()
                .map(|(t, u)| (t, 0.5 * u)),
        );
        out.extend(
            intersect_beziers_with_zoom(a, &right, depth + 1, solve_normalized)
                .into_iter()
                .map(|(t, u)| (t, 0.5 + 0.5 * u)),
        );
        return enforce_bezout_bound(a, b, clean_intersections(out), C1::DEGREE * C2::DEGREE);
    }

    let n1 = norm.map_curve(a);
    let n2 = norm.map_curve(b);
    solve_normalized(a, b, &n1, &n2, &norm)
}

impl Intersections<QuadraticBezierSegment> for QuadraticBezierSegment {
    fn intersections(&self, rhs: &QuadraticBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        intersect_beziers_with_zoom(self, rhs, 0, |raw1, raw2, n1, n2, norm| {
            let c1 = norm.map_ctrl(raw1);
            let c2 = norm.map_ctrl(raw2);
            if prefer_rhs_for_implicitization(n1.shape(), n2.shape()) {
                implicit_qbs_intersections(n2, n1, &c2, &c1, norm.norm_roundoff)
                    .into_iter()
                    .map(|(u, t)| (t, u))
                    .collect()
            } else {
                implicit_qbs_intersections(n1, n2, &c1, &c2, norm.norm_roundoff)
            }
        })
    }
}

impl Intersections<CubicBezierSegment> for QuadraticBezierSegment {
    fn intersections(&self, rhs: &CubicBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        intersect_beziers_with_zoom(self, rhs, 0, |raw1, raw2, n1, n2, norm| {
            // If the CBS is collinear (lies on a single line), intersect the QBS with that
            // line directly (exact degree-2 solve instead of degree-6 Bézout implicitization).
            if let CurveShape::Collinear(dir) = n2.shape() {
                return intersect_collinear_with_curve(n2, n1, (n2.from, dir), norm.norm_roundoff)
                    .into_iter()
                    .map(|(u, t)| (t, u))
                    .collect();
            }
            let c1 = norm.map_ctrl(raw1);
            let c2 = norm.map_ctrl(raw2);
            implicit_qbs_intersections(n1, n2, &c1, &c2, norm.norm_roundoff)
        })
    }
}

impl Intersections<QuadraticBezierSegment> for CubicBezierSegment {
    fn intersections(&self, rhs: &QuadraticBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        rhs.intersections(self)
            .into_iter()
            .map(|(u, t)| (t, u))
            .collect()
    }
}

/// Implicitizes a normalized CBS `n1` via Sederberg's symmetric 3×3 Bézout resultant matrix
/// in Bernstein basis in ~106-bit [`DoubleDouble`] and intersects it with a normalized CBS `n2`.
fn implicit_cbs_intersections(
    n1: &CubicBezierSegment,
    n2: &CubicBezierSegment,
    ctrl1: &[Vec2<DoubleDouble>],
    ctrl2: &[Vec2<DoubleDouble>],
    norm_roundoff: f64,
) -> SmallVec<[(f64, f64); 3]> {
    // Degenerate case 1: collinear CBS (all control points lie on one straight line).
    if let CurveShape::Collinear(dir) = n1.shape() {
        return intersect_collinear_with_curve(n1, n2, (n1.from, dir), norm_roundoff);
    }

    let p = MonomialCurve::<DoubleDouble, 4>::from_ctrl(ctrl1);
    let [c0, c1, c2, c3] = p.0;
    let l32 = c3.cross(c2);
    let l31 = c3.cross(c1);
    let l21 = c2.cross(c1);

    let lower_scale = c2.length().max(c1.length());
    let c3_len = c3.length();
    let poly_scale = c3_len.max(lower_scale);

    // Degenerate case 2: near-quadratic CBS — drop to exact 2×2 QBS implicitization.
    let near_q = DoubleDouble::from_f64(NEAR_QUADRATIC_TOL);
    let degen = DoubleDouble::from_f64(BEZOUT_DEGENERATE_TOL);
    if c3_len <= near_q * lower_scale.max(degen) && c3_len * lower_scale <= near_q * l21.abs() {
        let qbs_power = p.truncate_to_quadratic();
        return BezoutResultant::from_qbs(&qbs_power, ctrl2, 6, norm_roundoff).solve(
            n1,
            n2,
            ctrl2,
            norm_roundoff,
            |pt| qbs_power.params_at_point(pt),
        );
    }

    let l30: SmallVec<[DoubleDouble; 4]> = ctrl2.iter().map(|&pt| c3.cross(c0 - pt)).collect();
    let l20: SmallVec<[DoubleDouble; 4]> = ctrl2.iter().map(|&pt| c2.cross(c0 - pt)).collect();
    let l10: SmallVec<[DoubleDouble; 4]> = ctrl2.iter().map(|&pt| c1.cross(c0 - pt)).collect();
    let m11: SmallVec<[DoubleDouble; 4]> = l30.iter().map(|&v| v + l21).collect();

    // Expand det(M(n2(u))) along Row 0 directly in Bernstein basis:
    // det = l32 * (m11*l10 - l20^2) - l31 * (l31*l10 - l20*l30) + l30 * (l31*l20 - m11*l30)
    let cof00 = bernstein_sub(&bernstein_mul(&m11, &l10), &bernstein_mul(&l20, &l20));
    let cof01 = bernstein_sub(
        &bernstein_scale(&bernstein_elevate(&l10, 6), l31),
        &bernstein_mul(&l20, &l30),
    );
    let cof02 = bernstein_sub(
        &bernstein_scale(&bernstein_elevate(&l20, 6), l31),
        &bernstein_mul(&m11, &l30),
    );

    let term0 = bernstein_scale(&bernstein_elevate(&cof00, 9), l32);
    let term1 = bernstein_scale(&bernstein_elevate(&cof01, 9), l31);
    let term2 = bernstein_mul(&l30, &cof02);
    let coeffs = bernstein_add(&bernstein_sub(&term0, &term1), &term2);

    let term_scale = term0
        .iter()
        .chain(&term1)
        .chain(&term2)
        .map(|v| v.abs())
        .fold(DoubleDouble::ZERO, DoubleDouble::max);
    let eps = DoubleDouble::from_f64(EPS_POW_2_3.max(norm_roundoff));
    let coincident_floor = eps * c3_len * poly_scale * poly_scale * poly_scale;
    BezoutResultant {
        coeffs,
        term_scale,
        coincident_floor,
    }
    .solve(n1, n2, ctrl2, norm_roundoff, |pt| p.params_at_point(pt))
}

impl Intersections<CubicBezierSegment> for CubicBezierSegment {
    fn intersections(&self, rhs: &CubicBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        intersect_beziers_with_zoom(self, rhs, 0, |raw1, raw2, n1, n2, norm| {
            let c1 = norm.map_ctrl(raw1);
            let c2 = norm.map_ctrl(raw2);
            if prefer_rhs_for_implicitization(n1.shape(), n2.shape()) {
                implicit_cbs_intersections(n2, n1, &c2, &c1, norm.norm_roundoff)
                    .into_iter()
                    .map(|(u, t)| (t, u))
                    .collect()
            } else {
                implicit_cbs_intersections(n1, n2, &c1, &c2, norm.norm_roundoff)
            }
        })
    }
}
