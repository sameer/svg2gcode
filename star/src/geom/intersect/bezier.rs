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
    EPS_POW_1_4, EPS_POW_2_3, EPS_POW_3_4, SAMPLE_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{
        CubicBezierSegment, LineSegment, QuadraticBezierSegment,
        roots::{
            bernstein_elevate, bernstein_mul, solve_bernstein_on_unit_interval, solve_cubic_on,
            solve_quadratic,
        },
    },
    primitives::{Box2D, Point, Vector},
    traits::{BoundingBox, ParamCurve, Transformable},
};

/// Parameter margin around `[0, 1]` for candidate roots before Newton polishing (`ε^(1/4)`).
const CANDIDATE_PARAM_MARGIN: f64 = EPS_POW_1_4;

/// Relative threshold for detecting degenerate (collinear or coincident) Bézout determinants
/// in normalized `[-1, 1]²` coordinates (`ε^(3/4) ≈ 1.8e-12`).
const BEZOUT_DEGENERATE_TOL: f64 = EPS_POW_3_4;

/// Relative threshold below which a normalized cubic's `t^3` term or a single coordinate axis's
/// power-basis polynomial is negligible (`14·ε`).
const NEAR_QUADRATIC_TOL: f64 = 14.0 * f64::EPSILON;

/// End-to-end roundoff bound (`80·ε`) for the 3-stage cubic Bézout pipeline
/// (2-FMA cross products -> 3×3 determinant -> degree-9 Bernstein evaluation).
const BEZOUT_DET_ROUNDOFF: f64 = 80.0 * f64::EPSILON;

/// Pairwise curve-evaluation residual tolerance in normalized `[-1, 1]²` coordinates (`10·ε`).
const PAIR_EVAL_ROUNDOFF: f64 = 2.0 * SAMPLE_ROUNDOFF_EPSILON;

/// Parameter step convergence floor for 2D Newton-Raphson polishing (`4 * ε`).
const NEWTON_STEP_TOL: f64 = 4.0 * f64::EPSILON;

/// Minimum Jacobian determinant magnitude for 2D Newton-Raphson (`ε^(3/2) ≈ 3.3e-24`).
const NEWTON_MIN_DET: f64 = f64::EPSILON * SQRT_EPSILON;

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

/// Power-basis representation `c0 + c1*t + c2*t^2` of a quadratic Bézier segment.
#[derive(Copy, Clone)]
struct QbsPower {
    c0: Point,
    c1: Vector,
    c2: Vector,
}

/// Power-basis representation `c0 + c1*t + c2*t^2 + c3*t^3` of a cubic Bézier segment.
#[derive(Copy, Clone)]
struct CbsPower {
    c0: Point,
    c1: Vector,
    c2: Vector,
    c3: Vector,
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
        // d(t) = (d0 - 2*d1 + d2)*t^2 + 2*(d1 - d0)*t + d0
        let a = d0 - 2.0 * d1 + d2;
        let b = 2.0 * (d1 - d0);
        solve_quadratic(a, b, d0).into_iter().collect()
    }

    fn params_at_point(&self, target: Point) -> SmallVec<[f64; 6]> {
        let p = self.power_coeffs();
        let c0 = p.c0 - target;

        let mut roots = SmallVec::<[f64; 6]>::new();
        let x_norm = p.c2.x.abs().max(p.c1.x.abs());
        let y_norm = p.c2.y.abs().max(p.c1.y.abs());
        let max_norm = x_norm.max(y_norm);
        if max_norm == 0.0 {
            return roots;
        }
        if x_norm > NEAR_QUADRATIC_TOL * max_norm {
            roots.extend(solve_quadratic(p.c2.x, p.c1.x, c0.x));
        }
        if y_norm > NEAR_QUADRATIC_TOL * max_norm {
            roots.extend(solve_quadratic(p.c2.y, p.c1.y, c0.y));
        }
        filter_and_dedup_params(self, target, roots)
    }

    fn shape(&self) -> CurveShape {
        let p = self.power_coeffs();
        let l21 = p.c2.cross(p.c1).abs();
        let scale = p.c2.length().max(p.c1.length());
        if l21 <= BEZOUT_DEGENERATE_TOL * scale * scale.max(BEZOUT_DEGENERATE_TOL) {
            let dir = if (self.to - self.from).square_length()
                >= (self.ctrl - self.from).square_length()
            {
                self.to - self.from
            } else {
                self.ctrl - self.from
            };
            CurveShape::Collinear(dir)
        } else {
            CurveShape::Curved(l21)
        }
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
        let a = -d0 + 3.0 * d1 - 3.0 * d2 + d3;
        let b = 3.0 * (d0 - 2.0 * d1 + d2);
        let c = 3.0 * (d1 - d0);
        solve_cubic_on(a, b, c, d0, -SQRT_EPSILON, 1.0 + SQRT_EPSILON)
    }

    fn params_at_point(&self, target: Point) -> SmallVec<[f64; 6]> {
        let p = self.power_coeffs();
        let c0 = p.c0 - target;

        let mut roots = SmallVec::<[f64; 6]>::new();
        let x_norm = p.c3.x.abs().max(p.c2.x.abs()).max(p.c1.x.abs());
        let y_norm = p.c3.y.abs().max(p.c2.y.abs()).max(p.c1.y.abs());
        let max_norm = x_norm.max(y_norm);
        if max_norm == 0.0 {
            return roots;
        }
        let lo = -CANDIDATE_PARAM_MARGIN;
        let hi = 1.0 + CANDIDATE_PARAM_MARGIN;
        if x_norm > NEAR_QUADRATIC_TOL * max_norm {
            roots.extend(solve_cubic_on(p.c3.x, p.c2.x, p.c1.x, c0.x, lo, hi));
        }
        if y_norm > NEAR_QUADRATIC_TOL * max_norm {
            roots.extend(solve_cubic_on(p.c3.y, p.c2.y, p.c1.y, c0.y, lo, hi));
        }
        filter_and_dedup_params(self, target, roots)
    }

    fn shape(&self) -> CurveShape {
        let p = self.power_coeffs();
        let max_cross =
            p.c3.cross(p.c2)
                .abs()
                .max(p.c3.cross(p.c1).abs())
                .max(p.c2.cross(p.c1).abs());
        let poly_scale = p.c3.length().max(p.c2.length()).max(p.c1.length());
        if max_cross <= BEZOUT_DEGENERATE_TOL * poly_scale * poly_scale.max(BEZOUT_DEGENERATE_TOL) {
            let dir = if p.c3.square_length() >= p.c2.square_length()
                && p.c3.square_length() >= p.c1.square_length()
            {
                p.c3
            } else if p.c2.square_length() >= p.c1.square_length() {
                p.c2
            } else {
                p.c1
            };
            CurveShape::Collinear(dir)
        } else {
            CurveShape::Curved(max_cross)
        }
    }
}

impl QuadraticBezierSegment {
    /// Power-basis representation `c0 + c1*t + c2*t^2`.
    #[inline]
    fn power_coeffs(&self) -> QbsPower {
        QbsPower {
            c0: self.from,
            c1: (self.ctrl - self.from) * 2.0,
            c2: (self.from - self.ctrl) + (self.to - self.ctrl),
        }
    }
}

impl CubicBezierSegment {
    /// Power-basis representation `c0 + c1*t + c2*t^2 + c3*t^3`.
    #[inline]
    fn power_coeffs(&self) -> CbsPower {
        CbsPower {
            c0: self.from,
            c1: (self.ctrl1 - self.from) * 3.0,
            c2: (self.from - self.ctrl1) * 3.0 + (self.ctrl2 - self.ctrl1) * 3.0,
            c3: (self.to - self.from) + (self.ctrl1 - self.ctrl2) * 3.0,
        }
    }
}

/// Affine normalization mapping a pair of curves into `[-1, 1]²` (preserving parameter values).
struct Normalization {
    origin: Point,
    inv_scale: f64,
    /// World-space `16ε · coord_scale` roundoff mapped into normalized `[-1, 1]²` space.
    norm_roundoff: f64,
}

impl Normalization {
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
        let pad = PAIR_EVAL_ROUNDOFF * coord_scale;
        if !b1.intersects_with_margin(&b2, pad) {
            return None;
        }
        let union = b1.union(&b2);
        let extent = union.width().max(union.height());
        if extent == 0.0 || !extent.is_finite() {
            return None;
        }
        let inv_scale = 2.0 / extent;
        Some(Self {
            origin: union.min.lerp(union.max, 0.5),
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
}

/// Evaluates `a + b` element-wise on two equal-length Bernstein coefficient slices.
fn bernstein_add(a: &[f64], b: &[f64]) -> SmallVec<[f64; 10]> {
    a.iter().zip(b).map(|(&x, &y)| x + y).collect()
}

/// Evaluates `a - b` element-wise on two equal-length Bernstein coefficient slices.
fn bernstein_sub(a: &[f64], b: &[f64]) -> SmallVec<[f64; 10]> {
    a.iter().zip(b).map(|(&x, &y)| x - y).collect()
}

/// Scales every Bernstein coefficient by `s`.
fn bernstein_scale(a: &[f64], s: f64) -> SmallVec<[f64; 10]> {
    a.iter().map(|&x| x * s).collect()
}

/// Refines a candidate intersection `(t1, t2)` on `(c1, c2)` using damped 2D Newton-Raphson
/// on `F(t1, t2) = c1(t1) - c2(t2) = 0`.
fn refine_curve_pair<C1: ParamCurve, C2: ParamCurve>(
    c1: &C1,
    c2: &C2,
    mut t1: f64,
    mut t2: f64,
) -> (f64, f64) {
    let eval_err_sq = |u: f64, v: f64| -> f64 { (c1.sample(u) - c2.sample(v)).square_length() };

    let mut best_t1 = t1.clamp(0.0, 1.0);
    let mut best_t2 = t2.clamp(0.0, 1.0);
    let mut best_err_sq = eval_err_sq(best_t1, best_t2);

    t1 = best_t1;
    t2 = best_t2;

    for _ in 0..16 {
        let diff = c1.sample(t1) - c2.sample(t2);
        let err_sq = diff.square_length();
        // Already converged to evaluation roundoff: do not divide O(ε) noise by a potentially
        // small near-tangent Jacobian determinant.
        if err_sq <= PAIR_EVAL_ROUNDOFF * PAIR_EVAL_ROUNDOFF {
            break;
        }

        let d1 = c1.derivative(t1);
        let d2 = c2.derivative(t2);
        // Jacobian J = [ d1.x  -d2.x ]
        //              [ d1.y  -d2.y ]
        // det(J) = -d1.x * d2.y + d1.y * d2.x = -d1.cross(d2)
        let det = -d1.cross(d2);
        if det.abs() <= NEWTON_MIN_DET {
            break;
        }

        // Solve J * [dt1, dt2]^T = -diff
        let dt1 = (diff.x * d2.y - diff.y * d2.x) / det;
        let dt2 = (d1.y * diff.x - d1.x * diff.y) / det;

        // Backtracking line search: near zero-velocity cusps (`from == ctrl1`), a full Newton
        // step can temporarily overshoot curvature (`½ c'' dt² > |diff|`); halving `α` recovers
        // strict descent in `O(α²)` while keeping quadratic convergence at `α = 1`.
        let mut alpha = 1.0;
        let mut accepted = false;
        for _ in 0..6 {
            let next_t1 = (t1 + alpha * dt1).clamp(0.0, 1.0);
            let next_t2 = (t2 + alpha * dt2).clamp(0.0, 1.0);
            let next_err_sq = eval_err_sq(next_t1, next_t2);
            if next_err_sq < best_err_sq {
                best_t1 = next_t1;
                best_t2 = next_t2;
                best_err_sq = next_err_sq;
            }
            if next_err_sq < err_sq {
                t1 = next_t1;
                t2 = next_t2;
                accepted = true;
                break;
            }
            alpha *= 0.5;
        }
        if !accepted {
            break;
        }

        if (alpha * dt1).abs() <= NEWTON_STEP_TOL && (alpha * dt2).abs() <= NEWTON_STEP_TOL {
            break;
        }
    }

    (best_t1, best_t2)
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

/// Filters out spurious other-branch roots whose 2D distance to `target` exceeds
/// `CANDIDATE_PARAM_MARGIN` (in normalized `[-1, 1]²` space), and deduplicates remaining
/// candidates from both coordinate axes within `SQRT_EPSILON`, keeping the closer one.
/// Evaluates `curve.sample(t)` without clamping `t` to `[0, 1]` so algebraic coincidence checks
/// (`is_coincident_subcurve`) can match points on the extended curve when two overlapping
/// subcurves do not contain each other's full parameter span.
fn filter_and_dedup_params<C: ParamCurve>(
    curve: &C,
    target: Point,
    raw: SmallVec<[f64; 6]>,
) -> SmallVec<[f64; 6]> {
    let max_err_sq = CANDIDATE_PARAM_MARGIN * CANDIDATE_PARAM_MARGIN;
    let mut out = SmallVec::<[f64; 6]>::new();
    for t in raw {
        if !t.is_finite() {
            continue;
        }
        let err_sq = (curve.sample(t) - target).square_length();
        if err_sq > max_err_sq {
            continue;
        }
        if let Some(existing) = out.iter_mut().find(|&&mut e| (e - t).abs() <= SQRT_EPSILON) {
            let existing_err_sq = (curve.sample(*existing) - target).square_length();
            if err_sq < existing_err_sq {
                *existing = t;
            }
        } else {
            out.push(t);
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

    // Find the overlap span `[u_min, u_max] ⊆ [0, 1]` on `norm2` from matched endpoints of
    // either curve (every overlapping interval of two smooth curves is bounded by endpoints).
    let mut u_min = f64::INFINITY;
    let mut u_max = f64::NEG_INFINITY;
    for u_end in [0.0, 1.0] {
        if point_on_c1(norm2.sample(u_end)) {
            u_min = u_min.min(u_end);
            u_max = u_max.max(u_end);
        }
    }
    for t_end in [0.0, 1.0] {
        let p = norm1.sample(t_end);
        for u in norm2.params_at_point(p) {
            if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&u) {
                let uc = u.clamp(0.0, 1.0);
                if (norm2.sample(uc) - p).square_length() <= eps_sq {
                    u_min = u_min.min(uc);
                    u_max = u_max.max(uc);
                }
            }
        }
    }

    if !u_min.is_finite() || !u_max.is_finite() || u_max - u_min <= SQRT_EPSILON {
        return false;
    }

    // Verify 10 strictly interior samples across `[u_min, u_max]` (strictly exceeding the
    // 3×3 = 9 Bézout bound so two distinct curves can never pass).
    (1..=10).all(|k| {
        let u = u_min + (f64::from(k) / 11.0) * (u_max - u_min);
        point_on_c1(norm2.sample(u))
    })
}

/// Bernstein-basis Bézout resultant determinant paired with its forward cancellation and
/// coincidence noise bounds.
struct BezoutDet {
    coeffs: SmallVec<[f64; 10]>,
    term_scale: f64,
    coincident_floor: f64,
}

impl BezoutDet {
    /// Builds the 2×2 Bézout resultant determinant `det(M_2(C_2(u)))` in Bernstein basis for
    /// a normalized QBS `p` against `ctrl2` (degree 2 or 3). Keeping `c2` explicitly factored in
    /// Row 0 avoids `O(1 / |c2|)` cancellation on nearly-straight quadratics.
    fn from_qbs(p: &QbsPower, ctrl2: &[Point], target_deg: usize, norm_roundoff: f64) -> Self {
        let l21 = p.c2.cross(p.c1);
        let qbs_scale = p.c2.length().max(p.c1.length());
        let b_l20: SmallVec<[f64; 4]> = ctrl2.iter().map(|&pt| p.c2.cross(p.c0 - pt)).collect();
        let b_l10: SmallVec<[f64; 4]> = ctrl2.iter().map(|&pt| p.c1.cross(p.c0 - pt)).collect();
        let term1 = bernstein_scale(&bernstein_elevate(&b_l10, target_deg), l21);
        let term2 = bernstein_mul(&b_l20, &b_l20);
        let coeffs = bernstein_sub(&term1, &term2);

        let term_scale = term1
            .iter()
            .chain(&term2)
            .map(|v| v.abs())
            .fold(0.0_f64, f64::max);
        let eps = EPS_POW_2_3.max(norm_roundoff);
        // Exact perturbation bound on `det(M_2(p + Δp))` for `|Δp| <= eps`:
        // `|Δ(l21 * l10)| <= eps * |l21| * qbs_scale`, `|Δ(l20^2)| <= eps^2 * qbs_scale^2`.
        let coincident_floor = (eps * l21.abs() * qbs_scale).max(eps * eps * qbs_scale * qbs_scale);
        Self {
            coeffs,
            term_scale,
            coincident_floor,
        }
    }

    /// Shared Bézout-resultant solve pipeline for `QBS×QBS`, `QBS×CBS`, and `CBS×CBS`:
    /// strips sub-roundoff cancellation noise, rejects coincident subcurves, solves the
    /// Bernstein polynomial, polishes candidate pairs with 2D Newton-Raphson, checks both
    /// curves' endpoints directly, and enforces Bézout's degree bound (`C1::DEGREE * C2::DEGREE`).
    fn solve<C1: BezierCurve, C2: BezierCurve>(
        mut self,
        c1: &C1,
        c2: &C2,
        norm_roundoff: f64,
        params_c1: impl Fn(Point) -> SmallVec<[f64; 6]>,
    ) -> SmallVec<[(f64, f64); 3]> {
        let cancel_floor = BEZOUT_DET_ROUNDOFF * self.term_scale;
        for c in &mut self.coeffs {
            if c.abs() <= cancel_floor {
                *c = 0.0;
            }
        }
        let eps = EPS_POW_2_3.max(norm_roundoff);
        let det_max = self.coeffs.iter().map(|v| v.abs()).fold(0.0_f64, f64::max);
        let coincident_tol = (eps * self.term_scale).max(self.coincident_floor);
        if det_max <= coincident_tol && is_coincident_overlap(c1, c2, eps, &params_c1) {
            return smallvec![];
        }

        let eps_sq = eps * eps;
        let mut results = SmallVec::<[(f64, f64); 3]>::new();
        for u_seed in solve_bernstein_on_unit_interval(&self.coeffs) {
            let pt2 = c2.sample(u_seed);
            for t_seed in params_c1(pt2) {
                if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_seed) {
                    let (t, u) = refine_curve_pair(c1, c2, t_seed, u_seed);
                    if (c1.sample(t) - c2.sample(u)).square_length() <= eps_sq {
                        results.push((t, u));
                    }
                }
            }
        }
        // Check both curves' endpoints directly without running 2D Newton (which could slide a
        // parameter off the endpoint into the interior along a near-coincident curve).
        for u_end in [0.0, 1.0] {
            let pt2 = c2.sample(u_end);
            for t_seed in params_c1(pt2) {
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

/// Implicitizes a normalized QBS `qbs` via its 2×2 Bézout resultant matrix and intersects
/// it with a normalized Bézier curve `norm2` (degree 2 or 3).
///
/// For `qbs(t) = c0 + c1*t + c2*t^2`, the 2×2 Bézout matrix is:
/// ```text
/// M_2(p) = [ l_21     l_20(p) ]
///          [ l_20(p)  l_10(p) ]
/// ```
/// where `l_21 = c2 × c1`, `l_20(p) = c2 × (c0 - p)`, `l_10(p) = c1 × (c0 - p)`.
/// `det(M_2(C_2(u))) = l_21 * l_10(C_2(u)) - l_20(C_2(u))^2 = 0` is a degree-4 (`QBS`) or
/// degree-6 (`CBS`) Bernstein polynomial on `[0, 1]`. Candidate parameters `t` on `qbs` are
/// recovered along its larger-norm coordinate axis via [`BezierCurve::params_at_point`] (avoiding
/// division by small `l_21` on skinny hairpins) and polished in normalized space with 2D Newton-Raphson.
fn implicit_qbs_intersections<C2: BezierCurve>(
    qbs: &QuadraticBezierSegment,
    norm2: &C2,
    norm_roundoff: f64,
) -> SmallVec<[(f64, f64); 3]> {
    if let CurveShape::Collinear(dir) = qbs.shape() {
        return intersect_collinear_with_curve(qbs, norm2, (qbs.from, dir), norm_roundoff);
    }
    let p = qbs.power_coeffs();
    let ctrl2 = norm2.control_points();
    BezoutDet::from_qbs(&p, &ctrl2, 2 * C2::DEGREE, norm_roundoff).solve(
        qbs,
        norm2,
        norm_roundoff,
        |pt| qbs.params_at_point(pt),
    )
}

/// Shared scale-ratio zoom-in and `[-1, 1]²` normalization driver for all Bézier–Bézier pairs
/// (`QBS×QBS`, `QBS×CBS`, `CBS×CBS`): when one segment's bounding extent exceeds `16×` the
/// other's, de Casteljau halving zooms into the overlapping half so normalizing into the union
/// box does not compress the smaller curve and degrade Bézout conditioning.
type NormalizedPairSolver<C1, C2> = fn(&C1, &C2, f64) -> SmallVec<[(f64, f64); 3]>;

fn intersect_beziers_with_zoom<C1: BezierCurve, C2: BezierCurve>(
    a: &C1,
    b: &C2,
    depth: u8,
    solve_normalized: NormalizedPairSolver<C1, C2>,
) -> SmallVec<[(f64, f64); 3]> {
    let b1 = a.fast_bounds();
    let b2 = b.fast_bounds();
    let Some(norm) = Normalization::from_boxes(b1, b2) else {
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
    solve_normalized(&n1, &n2, norm.norm_roundoff)
}

impl Intersections<QuadraticBezierSegment> for QuadraticBezierSegment {
    fn intersections(&self, rhs: &QuadraticBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        intersect_beziers_with_zoom(self, rhs, 0, |n1, n2, norm_roundoff| {
            if prefer_rhs_for_implicitization(n1.shape(), n2.shape()) {
                implicit_qbs_intersections(n2, n1, norm_roundoff)
                    .into_iter()
                    .map(|(u, t)| (t, u))
                    .collect()
            } else {
                implicit_qbs_intersections(n1, n2, norm_roundoff)
            }
        })
    }
}

impl Intersections<CubicBezierSegment> for QuadraticBezierSegment {
    fn intersections(&self, rhs: &CubicBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        intersect_beziers_with_zoom(self, rhs, 0, |n1, n2, norm_roundoff| {
            // If the CBS is collinear (lies on a single line), intersect the QBS with that
            // line directly (exact degree-2 solve instead of degree-6 Bézout implicitization).
            if let CurveShape::Collinear(dir) = n2.shape() {
                return intersect_collinear_with_curve(n2, n1, (n2.from, dir), norm_roundoff)
                    .into_iter()
                    .map(|(u, t)| (t, u))
                    .collect();
            }
            implicit_qbs_intersections(n1, n2, norm_roundoff)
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
/// and intersects it with a normalized CBS `n2`.
///
/// For `n1(t) = c0 + c1*t + c2*t^2 + c3*t^3`, with `l_ij = c_i × c_j` and
/// `l_i0(p) = c_i × (c0 - p)`:
/// ```text
/// M(p) = [ l_32     l_31          l_30(p) ]
///        [ l_31     l_30(p) + l_21  l_20(p) ]
///        [ l_30(p)  l_20(p)       l_10(p) ]
/// ```
/// Keeping `c3` explicitly factored in Row 0 avoids catastrophic `O(1 / |c3|)` cancellation on
/// near-quadratic cubics (where a pure Bernstein-entry matrix loses up to 14 digits).
/// Expanding `det(M(n2(u))) = 0` directly in Bernstein basis gives a well-conditioned
/// degree-9 polynomial on `[0, 1]`.
fn implicit_cbs_intersections(
    n1: &CubicBezierSegment,
    n2: &CubicBezierSegment,
    norm_roundoff: f64,
) -> SmallVec<[(f64, f64); 3]> {
    // Degenerate case 1: collinear CBS (all control points lie on one straight line).
    if let CurveShape::Collinear(dir) = n1.shape() {
        return intersect_collinear_with_curve(n1, n2, (n1.from, dir), norm_roundoff);
    }

    let p = n1.power_coeffs();
    let l32 = p.c3.cross(p.c2);
    let l31 = p.c3.cross(p.c1);
    let l21 = p.c2.cross(p.c1);

    let lower_scale = p.c2.length().max(p.c1.length());
    let c3_len = p.c3.length();
    let poly_scale = c3_len.max(lower_scale);

    // Degenerate case 2: near-quadratic CBS (`|c3|` negligible relative to both the curve's
    // length and its quadratic lateral width `|l21| / lower_scale`) — drop to exact 2×2
    // QBS implicitization.
    let ctrl2 = n2.control_points();
    if c3_len <= NEAR_QUADRATIC_TOL * lower_scale.max(BEZOUT_DEGENERATE_TOL)
        && c3_len * lower_scale <= NEAR_QUADRATIC_TOL * l21.abs()
    {
        let qbs_power = QbsPower {
            c0: p.c0,
            c1: p.c1,
            c2: p.c2,
        };
        let qbs_norm = QuadraticBezierSegment {
            from: p.c0,
            ctrl: p.c0 + p.c1 * 0.5,
            to: p.c0 + p.c1 + p.c2,
        };
        return BezoutDet::from_qbs(&qbs_power, &ctrl2, 6, norm_roundoff).solve(
            n1,
            n2,
            norm_roundoff,
            |pt| qbs_norm.params_at_point(pt),
        );
    }

    let l30: SmallVec<[f64; 4]> = ctrl2.iter().map(|&pt| p.c3.cross(p.c0 - pt)).collect();
    let l20: SmallVec<[f64; 4]> = ctrl2.iter().map(|&pt| p.c2.cross(p.c0 - pt)).collect();
    let l10: SmallVec<[f64; 4]> = ctrl2.iter().map(|&pt| p.c1.cross(p.c0 - pt)).collect();
    let m11: SmallVec<[f64; 4]> = l30.iter().map(|&v| v + l21).collect();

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
        .fold(0.0_f64, f64::max);
    // Row 0 of `M_3` is linear in `c3` (`O(|c3| · poly_scale)`) and rows 1–2 are `O(poly_scale^2)`
    // in normalized `[-1, 1]^2` space, so by multilinearity the perturbation floor scales as
    // `eps · |c3| · poly_scale^3`.
    let eps = EPS_POW_2_3.max(norm_roundoff);
    let coincident_floor = eps * c3_len * poly_scale * poly_scale * poly_scale;
    BezoutDet {
        coeffs,
        term_scale,
        coincident_floor,
    }
    .solve(n1, n2, norm_roundoff, |pt| n1.params_at_point(pt))
}

impl Intersections<CubicBezierSegment> for CubicBezierSegment {
    fn intersections(&self, rhs: &CubicBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        intersect_beziers_with_zoom(self, rhs, 0, |n1, n2, norm_roundoff| {
            if prefer_rhs_for_implicitization(n1.shape(), n2.shape()) {
                implicit_cbs_intersections(n2, n1, norm_roundoff)
                    .into_iter()
                    .map(|(u, t)| (t, u))
                    .collect()
            } else {
                implicit_cbs_intersections(n1, n2, norm_roundoff)
            }
        })
    }
}
