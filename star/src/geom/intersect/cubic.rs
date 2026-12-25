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
    EPSILON_QUARTER, EPSILON_THREE_QUARTERS, EPSILON_TWO_THIRDS, EVAL_ROUNDOFF_EPSILON,
    POLY_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{
        CubicBezierSegment, QuadraticBezierSegment,
        roots::{
            bernstein_elevate, bernstein_mul, solve_bernstein_on_unit_interval, solve_cubic,
            solve_quadratic,
        },
    },
    primitives::{Box2D, Point, Vector},
    traits::{BoundingBox, ParamCurve},
};

/// Parameter margin around `[0, 1]` for candidate roots before Newton polishing (`ε^(1/4)`).
const CANDIDATE_PARAM_MARGIN: f64 = EPSILON_QUARTER;

/// Relative threshold for detecting degenerate (collinear or coincident) Bézout determinants
/// in normalized `[-1, 1]²` coordinates (`ε^(3/4) ≈ 1.8e-12`).
const BEZOUT_DEGENERATE_TOL: f64 = EPSILON_THREE_QUARTERS;

/// Relative threshold below which a normalized cubic's `t^3` term is treated as quadratic
/// (`ε^(2/3) ≈ 2.9e-11`, matching `roots::NORMALIZED_ZERO_TOL`).
const NEAR_QUADRATIC_TOL: f64 = EPSILON_TWO_THIRDS;

/// Parameter step convergence floor for 2D Newton-Raphson polishing (`4 * ε`).
const NEWTON_STEP_TOL: f64 = 4.0 * f64::EPSILON;

/// Minimum Jacobian determinant magnitude for 2D Newton-Raphson (`ε^(3/2) ≈ 3.3e-24`).
const NEWTON_MIN_DET: f64 = f64::EPSILON * SQRT_EPSILON;

/// Affine normalization mapping a pair of curves into `[-1, 1]²` (preserving parameter values).
struct Normalization {
    origin: Point,
    inv_scale: f64,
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
        let pad = EVAL_ROUNDOFF_EPSILON * coord_scale;
        if !b1.intersects_with_margin(&b2, pad) {
            return None;
        }
        let union = b1.union(&b2);
        let extent = union.width().max(union.height());
        if extent == 0.0 || !extent.is_finite() {
            return None;
        }
        Some(Self {
            origin: union.min.lerp(union.max, 0.5),
            inv_scale: 2.0 / extent,
        })
    }

    fn map_point(&self, p: Point) -> Point {
        Point::zero() + (p - self.origin) * self.inv_scale
    }

    fn map_quad(&self, q: &QuadraticBezierSegment) -> QuadraticBezierSegment {
        QuadraticBezierSegment {
            from: self.map_point(q.from),
            ctrl: self.map_point(q.ctrl),
            to: self.map_point(q.to),
        }
    }

    fn map_cubic(&self, c: &CubicBezierSegment) -> CubicBezierSegment {
        CubicBezierSegment {
            from: self.map_point(c.from),
            ctrl1: self.map_point(c.ctrl1),
            ctrl2: self.map_point(c.ctrl2),
            to: self.map_point(c.to),
        }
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

    for _ in 0..10 {
        let diff = c1.sample(t1) - c2.sample(t2);
        let err_sq = diff.square_length();
        if err_sq == 0.0 {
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

        let next_t1 = (t1 + dt1).clamp(0.0, 1.0);
        let next_t2 = (t2 + dt2).clamp(0.0, 1.0);
        let next_err_sq = eval_err_sq(next_t1, next_t2);

        if next_err_sq < best_err_sq {
            best_t1 = next_t1;
            best_t2 = next_t2;
            best_err_sq = next_err_sq;
        }

        if next_err_sq >= err_sq {
            break;
        }

        t1 = next_t1;
        t2 = next_t2;

        if dt1.abs() <= NEWTON_STEP_TOL && dt2.abs() <= NEWTON_STEP_TOL {
            break;
        }
    }

    (best_t1, best_t2)
}

/// Solves for all `t ∈ [0, 1]` where a normalized quadratic `q(t) = c0 + c1*t + c2*t^2`
/// equals `target` by solving along the coordinate axis with larger polynomial norm.
fn invert_quad_point(q: &QuadraticBezierSegment, target: Point) -> SmallVec<[f64; 2]> {
    let c0 = q.from - target;
    let c1 = (q.ctrl - q.from) * 2.0;
    let c2 = (q.from - q.ctrl) + (q.to - q.ctrl);

    let x_norm = c2.x.abs().max(c1.x.abs());
    let y_norm = c2.y.abs().max(c1.y.abs());
    if x_norm >= y_norm {
        solve_quadratic(c2.x, c1.x, c0.x)
    } else {
        solve_quadratic(c2.y, c1.y, c0.y)
    }
}

/// Solves for all `t ∈ [0, 1]` where a normalized cubic `c(t) = c0 + c1*t + c2*t^2 + c3*t^3`
/// equals `target` by solving along the coordinate axis with larger polynomial norm.
fn invert_cubic_point(c: &CubicBezierSegment, target: Point) -> SmallVec<[f64; 3]> {
    let c0 = c.from - target;
    let c1 = (c.ctrl1 - c.from) * 3.0;
    let c2 = (c.from - c.ctrl1) * 3.0 + (c.ctrl2 - c.ctrl1) * 3.0;
    let c3 = (c.to - c.from) + (c.ctrl1 - c.ctrl2) * 3.0;

    let x_norm = c3.x.abs().max(c2.x.abs()).max(c1.x.abs());
    let y_norm = c3.y.abs().max(c2.y.abs()).max(c1.y.abs());
    if x_norm >= y_norm {
        solve_cubic(c3.x, c2.x, c1.x, c0.x)
    } else {
        solve_cubic(c3.y, c2.y, c1.y, c0.y)
    }
}

/// Intersects a normalized collinear curve (lying on the line through `origin` with direction `dir`)
/// with a second normalized curve whose control points are `ctrl2` (length 3 for quad, 4 for cubic).
fn intersect_collinear_with_curve<C1: ParamCurve, C2: ParamCurve>(
    norm1: &C1,
    norm2: &C2,
    line_origin: Point,
    line_dir: Vector,
    ctrl2: &[Point],
    invert_c1: impl Fn(Point) -> SmallVec<[f64; 3]>,
) -> SmallVec<[(f64, f64); 3]> {
    let d_len = line_dir.length();
    if d_len == 0.0 {
        return smallvec![];
    }
    let normal = line_dir.perp() / d_len;
    let signed_dists: SmallVec<[f64; 4]> = ctrl2
        .iter()
        .map(|&p| (p - line_origin).dot(normal))
        .collect();

    let u_roots: SmallVec<[f64; 3]> = match *signed_dists.as_slice() {
        [d0, d1, d2] => {
            let a = d0 - 2.0 * d1 + d2;
            let b = 2.0 * (d1 - d0);
            solve_quadratic(a, b, d0).into_iter().collect()
        }
        [d0, d1, d2, d3] => {
            let a = -d0 + 3.0 * d1 - 3.0 * d2 + d3;
            let b = 3.0 * (d0 - 2.0 * d1 + d2);
            let c = 3.0 * (d1 - d0);
            solve_cubic(a, b, c, d0)
        }
        _ => SmallVec::new(),
    };

    let eps_sq = EPSILON_TWO_THIRDS * EPSILON_TWO_THIRDS;
    let mut results = SmallVec::<[(f64, f64); 3]>::new();
    for u_cand in u_roots {
        if !(-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&u_cand) {
            continue;
        }
        let u_clamped = u_cand.clamp(0.0, 1.0);
        let pt2 = norm2.sample(u_clamped);
        for t_cand in invert_c1(pt2) {
            if !(-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_cand) {
                continue;
            }
            let (t, u) = refine_curve_pair(norm1, norm2, t_cand, u_clamped);
            if (norm1.sample(t) - norm2.sample(u)).square_length() <= eps_sq {
                results.push((t, u));
            }
        }
    }
    clean_intersections(results)
}

/// Implicitizes a normalized quadratic `q1` via its 2×2 Bézout resultant matrix and intersects
/// it with a normalized curve `norm2` (control points `ctrl2`, degree 2 or 3).
///
/// For `q1(t) = c0 + c1*t + c2*t^2`, the 2×2 Bézout matrix is:
/// ```text
/// M_2(p) = [ l_21     l_20(p) ]
///          [ l_20(p)  l_10(p) ]
/// ```
/// where `l_21 = c2 × c1`, `l_20(p) = c2 × (c0 - p)`, `l_10(p) = c1 × (c0 - p)`.
/// `det(M_2(C_2(u))) = l_21 * l_10(C_2(u)) - l_20(C_2(u))^2 = 0` is a degree-4 (`Quad`) or
/// degree-6 (`Cubic`) Bernstein polynomial on `[0, 1]`. Candidate parameters `t` on `q1` are
/// recovered along its larger-norm coordinate axis via [`invert_quad_point`] (avoiding division
/// by small `l_21` on skinny hairpins) and polished in normalized space with 2D Newton-Raphson.
fn implicit_quad_intersections<C2: ParamCurve>(
    q1: &QuadraticBezierSegment,
    norm2: &C2,
    ctrl2: &[Point],
) -> SmallVec<[(f64, f64); 3]> {
    let c0 = q1.from;
    let c1 = (q1.ctrl - q1.from) * 2.0;
    let c2 = (q1.from - q1.ctrl) + (q1.to - q1.ctrl);
    let l21 = c2.cross(c1);

    let quad_scale = c2.length().max(c1.length());
    if l21.abs() <= BEZOUT_DEGENERATE_TOL * quad_scale * quad_scale.max(BEZOUT_DEGENERATE_TOL) {
        // Collinear quadratic: lies on a straight line.
        let dir = if (q1.to - q1.from).square_length() >= (q1.ctrl - q1.from).square_length() {
            q1.to - q1.from
        } else {
            q1.ctrl - q1.from
        };
        return intersect_collinear_with_curve(q1, norm2, c0, dir, ctrl2, |pt| {
            invert_quad_point(q1, pt).into_iter().collect()
        });
    }

    let b_l20: SmallVec<[f64; 4]> = ctrl2.iter().map(|&p| c2.cross(c0 - p)).collect();
    let b_l10: SmallVec<[f64; 4]> = ctrl2.iter().map(|&p| c1.cross(c0 - p)).collect();

    let target_deg = 2 * (ctrl2.len() - 1);
    let term1 = bernstein_scale(&bernstein_elevate(&b_l10, target_deg), l21);
    let term2 = bernstein_mul(&b_l20, &b_l20);
    let mut det = bernstein_sub(&term1, &term2);

    // Zero out sub-roundoff cancellation noise from `term1 - term2` before normalizing, and
    // reject coincident curves where det(M_2(C_2(u))) vanishes identically to roundoff.
    let term_scale = term1
        .iter()
        .chain(&term2)
        .map(|v| v.abs())
        .fold(0.0_f64, f64::max);
    let cancel_floor = POLY_ROUNDOFF_EPSILON * term_scale;
    for c in &mut det {
        if c.abs() <= cancel_floor {
            *c = 0.0;
        }
    }
    let det_max = det.iter().map(|v| v.abs()).fold(0.0_f64, f64::max);
    if det_max <= BEZOUT_DEGENERATE_TOL * term_scale {
        return smallvec![];
    }

    let eps_sq = EPSILON_TWO_THIRDS * EPSILON_TWO_THIRDS;
    let mut results = SmallVec::<[(f64, f64); 3]>::new();
    for u_seed in solve_bernstein_on_unit_interval(&det) {
        let pt2 = norm2.sample(u_seed);
        for t_seed in invert_quad_point(q1, pt2) {
            if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_seed) {
                let (t, u) = refine_curve_pair(q1, norm2, t_seed, u_seed);
                if (q1.sample(t) - norm2.sample(u)).square_length() <= eps_sq {
                    results.push((t, u));
                }
            }
        }
    }
    clean_intersections(results)
}

/// Computes `QuadraticBezierSegment × QuadraticBezierSegment` intersections via exact
/// degree-4 Bézout implicitization in Bernstein basis.
pub(super) fn quad_quad_intersections(
    q1: &QuadraticBezierSegment,
    q2: &QuadraticBezierSegment,
) -> SmallVec<[(f64, f64); 3]> {
    let Some(norm) = Normalization::from_boxes(q1.bounding_box(), q2.bounding_box()) else {
        return smallvec![];
    };
    let n1 = norm.map_quad(q1);
    let n2 = norm.map_quad(q2);

    // If either quadratic is collinear, intersect the other curve with that straight line
    // directly; otherwise implicitize the more curved quadratic for stability and symmetry.
    let curv_and_collinear = |q: &QuadraticBezierSegment| -> (f64, bool) {
        let c1 = (q.ctrl - q.from) * 2.0;
        let c2 = (q.from - q.ctrl) + (q.to - q.ctrl);
        let l21 = c2.cross(c1).abs();
        let scale = c2.length().max(c1.length());
        (
            l21,
            l21 <= BEZOUT_DEGENERATE_TOL * scale * scale.max(BEZOUT_DEGENERATE_TOL),
        )
    };
    let (curv1, col1) = curv_and_collinear(&n1);
    let (curv2, col2) = curv_and_collinear(&n2);
    if !col1 && (col2 || curv2 > curv1) {
        implicit_quad_intersections(&n2, &n1, &[n1.from, n1.ctrl, n1.to])
            .into_iter()
            .map(|(u, t)| (t, u))
            .collect()
    } else {
        implicit_quad_intersections(&n1, &n2, &[n2.from, n2.ctrl, n2.to])
    }
}

/// Computes `QuadraticBezierSegment × CubicBezierSegment` intersections via exact
/// degree-6 Bézout implicitization in Bernstein basis.
pub(super) fn quad_cubic_intersections(
    q1: &QuadraticBezierSegment,
    c2: &CubicBezierSegment,
) -> SmallVec<[(f64, f64); 3]> {
    let Some(norm) = Normalization::from_boxes(q1.bounding_box(), c2.fast_bounding_box()) else {
        return smallvec![];
    };
    let n1 = norm.map_quad(q1);
    let n2 = norm.map_cubic(c2);
    implicit_quad_intersections(&n1, &n2, &[n2.from, n2.ctrl1, n2.ctrl2, n2.to])
}

/// Implicitizes a normalized cubic `n1` via Sederberg's symmetric 3×3 Bézout resultant matrix
/// and intersects it with a normalized cubic `n2`.
///
/// For `n1(t) = c0 + c1*t + c2*t^2 + c3*t^3`, with `l_ij = c_i × c_j` and
/// `l_i0(p) = c_i × (c0 - p)`:
/// ```text
/// M(p) = [ l_32     l_31          l_30(p) ]
///        [ l_31     l_30(p) + l_21  l_20(p) ]
///        [ l_30(p)  l_20(p)       l_10(p) ]
/// ```
/// `det(M(n2(u))) = 0` is a degree-9 Bernstein polynomial on `[0, 1]`.
fn implicit_cubic_intersections(
    n1: &CubicBezierSegment,
    n2: &CubicBezierSegment,
) -> SmallVec<[(f64, f64); 3]> {
    let c0 = n1.from;
    let c1 = (n1.ctrl1 - n1.from) * 3.0;
    let c2 = (n1.from - n1.ctrl1) * 3.0 + (n1.ctrl2 - n1.ctrl1) * 3.0;
    let c3 = (n1.to - n1.from) + (n1.ctrl1 - n1.ctrl2) * 3.0;

    let l32 = c3.cross(c2);
    let l31 = c3.cross(c1);
    let l21 = c2.cross(c1);

    let lower_scale = c2.length().max(c1.length());
    // Degenerate case 1: near-quadratic cubic (c3 ≈ 0) — drop to exact 2×2 quadratic implicitization.
    if c3.length() <= NEAR_QUADRATIC_TOL * lower_scale.max(BEZOUT_DEGENERATE_TOL) {
        let q1_norm = QuadraticBezierSegment {
            from: c0,
            ctrl: c0 + c1 * 0.5,
            to: c0 + c1 + c2,
        };
        let l21_q = c2.cross(c1);
        let q_scale = lower_scale;
        if l21_q.abs() <= BEZOUT_DEGENERATE_TOL * q_scale * q_scale.max(BEZOUT_DEGENERATE_TOL) {
            let dir = if c2.square_length() >= c1.square_length() {
                c2
            } else {
                c1
            };
            return intersect_collinear_with_curve(
                n1,
                n2,
                c0,
                dir,
                &[n2.from, n2.ctrl1, n2.ctrl2, n2.to],
                |pt| invert_cubic_point(n1, pt),
            );
        }
        let ctrl2 = [n2.from, n2.ctrl1, n2.ctrl2, n2.to];
        let b_l20: SmallVec<[f64; 4]> = ctrl2.iter().map(|&p| c2.cross(c0 - p)).collect();
        let b_l10: SmallVec<[f64; 4]> = ctrl2.iter().map(|&p| c1.cross(c0 - p)).collect();
        let term1 = bernstein_scale(&bernstein_elevate(&b_l10, 6), l21_q);
        let term2 = bernstein_mul(&b_l20, &b_l20);
        let det = bernstein_sub(&term1, &term2);

        let eps_sq = EPSILON_TWO_THIRDS * EPSILON_TWO_THIRDS;
        let mut results = SmallVec::<[(f64, f64); 3]>::new();
        for u_seed in solve_bernstein_on_unit_interval(&det) {
            let pt2 = n2.sample(u_seed);
            for t_seed in invert_quad_point(&q1_norm, pt2) {
                if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_seed) {
                    let (t, u) = refine_curve_pair(n1, n2, t_seed, u_seed);
                    if (n1.sample(t) - n2.sample(u)).square_length() <= eps_sq {
                        results.push((t, u));
                    }
                }
            }
        }
        return clean_intersections(results);
    }

    // Degenerate case 2: collinear cubic (all control points lie on one straight line).
    let max_cross = l32.abs().max(l31.abs()).max(l21.abs());
    let poly_scale = c3.length().max(lower_scale);
    if max_cross <= BEZOUT_DEGENERATE_TOL * poly_scale * poly_scale.max(BEZOUT_DEGENERATE_TOL) {
        let dir = if c3.square_length() >= c2.square_length()
            && c3.square_length() >= c1.square_length()
        {
            c3
        } else if c2.square_length() >= c1.square_length() {
            c2
        } else {
            c1
        };
        return intersect_collinear_with_curve(
            n1,
            n2,
            c0,
            dir,
            &[n2.from, n2.ctrl1, n2.ctrl2, n2.to],
            |pt| invert_cubic_point(n1, pt),
        );
    }

    let ctrl2 = [n2.from, n2.ctrl1, n2.ctrl2, n2.to];
    let l30: SmallVec<[f64; 4]> = ctrl2.iter().map(|&p| c3.cross(c0 - p)).collect();
    let l20: SmallVec<[f64; 4]> = ctrl2.iter().map(|&p| c2.cross(c0 - p)).collect();
    let l10: SmallVec<[f64; 4]> = ctrl2.iter().map(|&p| c1.cross(c0 - p)).collect();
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
    let mut det = bernstein_add(&bernstein_sub(&term0, &term1), &term2);

    // Zero out sub-roundoff cancellation noise before normalizing, and reject coincident
    // curves where det(M(n2(u))) vanishes identically to roundoff.
    let term_scale = term0
        .iter()
        .chain(&term1)
        .chain(&term2)
        .map(|v| v.abs())
        .fold(0.0_f64, f64::max);
    let cancel_floor = POLY_ROUNDOFF_EPSILON * term_scale;
    for c in &mut det {
        if c.abs() <= cancel_floor {
            *c = 0.0;
        }
    }
    let det_max = det.iter().map(|v| v.abs()).fold(0.0_f64, f64::max);
    if det_max <= BEZOUT_DEGENERATE_TOL * term_scale {
        return smallvec![];
    }

    let eps_sq = EPSILON_TWO_THIRDS * EPSILON_TWO_THIRDS;
    let mut results = SmallVec::<[(f64, f64); 3]>::new();
    for u_seed in solve_bernstein_on_unit_interval(&det) {
        let pt2 = n2.sample(u_seed);
        for t_seed in invert_cubic_point(n1, pt2) {
            if !(-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_seed) {
                continue;
            }
            let (t, u) = refine_curve_pair(n1, n2, t_seed, u_seed);
            if (n1.sample(t) - n2.sample(u)).square_length() <= eps_sq {
                results.push((t, u));
            }
        }
    }
    clean_intersections(results)
}

impl Intersections<CubicBezierSegment> for CubicBezierSegment {
    fn intersections(&self, rhs: &CubicBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        let Some(norm) =
            Normalization::from_boxes(self.fast_bounding_box(), rhs.fast_bounding_box())
        else {
            return smallvec![];
        };
        let n1 = norm.map_cubic(self);
        let n2 = norm.map_cubic(rhs);

        // If either cubic is collinear, prefer the exact collinear-line branch (matching
        // `quad_quad_intersections`); otherwise implicitize the better-conditioned cubic.
        let cond_and_collinear = |c: &CubicBezierSegment| -> (f64, bool) {
            let c1 = (c.ctrl1 - c.from) * 3.0;
            let c2 = (c.from - c.ctrl1) * 3.0 + (c.ctrl2 - c.ctrl1) * 3.0;
            let c3 = (c.to - c.from) + (c.ctrl1 - c.ctrl2) * 3.0;
            let max_cross = c3
                .cross(c2)
                .abs()
                .max(c3.cross(c1).abs())
                .max(c2.cross(c1).abs());
            let poly_scale = c3.length().max(c2.length()).max(c1.length());
            (
                max_cross,
                max_cross
                    <= BEZOUT_DEGENERATE_TOL * poly_scale * poly_scale.max(BEZOUT_DEGENERATE_TOL),
            )
        };
        let (cond1, col1) = cond_and_collinear(&n1);
        let (cond2, col2) = cond_and_collinear(&n2);
        if !col1 && (col2 || cond2 > cond1) {
            implicit_cubic_intersections(&n2, &n1)
                .into_iter()
                .map(|(u, t)| (t, u))
                .collect()
        } else {
            implicit_cubic_intersections(&n1, &n2)
        }
    }
}
