//! Parametric 2D curve primitives and Green's theorem signed area.

mod arc;
mod area;
mod cubic;
mod line;
mod quadratic;
pub(in crate::geom) mod roots;

pub(in crate::geom) use self::arc::{DoubleDoubleArc, DoubleDoubleArcFrame};
pub use self::{
    arc::{Arc, ArcFlags, SvgArc},
    area::SignedArea,
    cubic::CubicBezierSegment,
    line::{Line, LineSegment},
    quadratic::QuadraticBezierSegment,
};
use crate::geom::{
    EPS_POW_3_4,
    primitives::{Scalar, Vec2},
    traits::ParamCurve,
};

/// Polishes a candidate 2D curve-pair contact `(t1, t2)` minimizing `|c1(t1) - c2(t2)|`
/// using scale-invariant Levenberg–Marquardt (`(JᵀJ + λ·diag(JᵀJ)) Δ = -JᵀF`) generic over
/// [`Scalar`] (`f64` or [`DoubleDouble`](crate::geom::primitives::DoubleDouble)), sharing
/// position and derivative evaluation per parameter and returning `(t1, t2, p1, p2)`.
///
/// - Uses the direct cancellation-free `J⁻¹F` step when `λ = 0` and `J` is well-conditioned
///   (preserving full quadratic Newton convergence at transverse crossings without `JᵀJ`
///   condition-number squaring).
/// - Smoothly switches to Marquardt-damped normal equations with exact cancellation-free
///   determinant `(j1 × j2)² + |j1|²|j2|² · λ(2 + λ)` whenever `det(J)` is near-singular
///   (tangencies, cusps, zero-velocity endpoints) or a step fails to decrease `|c1 - c2|`.
/// - Strictly monotone in `|c1(t1) - c2(t2)|` (via overflow/underflow-safe `hypot`), and only
///   honors `err_stop` early exit when the Jacobian is well-conditioned so zero-velocity
///   endpoints and high-order tangencies never stall prematurely.
pub(in crate::geom) fn polish_curve_pair_with_deriv<S: Scalar>(
    eval_deriv1: impl Fn(S) -> (Vec2<S>, Vec2<S>),
    eval_deriv2: impl Fn(S) -> (Vec2<S>, Vec2<S>),
    t1: S,
    t2: S,
    err_stop: S,
) -> (S, S, Vec2<S>, Vec2<S>) {
    const MAX_ITERS: usize = 48;
    const MAX_DAMP_RETRIES: usize = 8;
    const LM_MIN_LAMBDA: f64 = EPS_POW_3_4;
    let step_tol = S::BRACKET_REL_TOL;
    let singular_cross_tol = S::BRACKET_REL_TOL * S::UNIT_DEDUP_TOL;
    let min_rel_speed_sq = S::UNIT_DEDUP_TOL;
    let lm_min_lambda = S::from_f64(LM_MIN_LAMBDA);
    let lm_init_lambda = S::from_f64(LM_MIN_LAMBDA.sqrt());

    let mut t1 = t1.clamp_unit();
    let mut t2 = t2.clamp_unit();

    let (mut p1, mut d1) = eval_deriv1(t1);
    let (mut p2, mut d2) = eval_deriv2(t2);
    let mut diff = p1 - p2;
    let mut err = diff.length();
    let mut lambda = S::ZERO;

    for _ in 0..MAX_ITERS {
        if !err.is_finite() || err == S::ZERO {
            break;
        }

        let d_scale = d1.x.abs().max(d1.y.abs()).max(d2.x.abs()).max(d2.y.abs());
        if d_scale == S::ZERO || !d_scale.is_finite() {
            break;
        }
        // Exact power-of-2 Jacobian rescaling (`0 ULP` rounding, subnormal-safe).
        let scale_exp = -d_scale.pow2_exp();
        let scale_vec =
            |v: Vec2<S>| Vec2::new(v.x.scale_pow2(scale_exp), v.y.scale_pow2(scale_exp));
        let j1 = scale_vec(d1);
        let j2 = scale_vec(d2);
        let f = scale_vec(diff);
        if !f.x.is_finite() || !f.y.is_finite() {
            break;
        }

        let a = j1.square_length();
        let c = j2.square_length();
        let b = -j1.dot(j2);
        let cross = j1.cross(j2);
        let g1 = -f.dot(j1);
        let g2 = f.dot(j2);
        let well_conditioned = cross.abs() > singular_cross_tol * (a * c).sqrt();
        if err <= err_stop && well_conditioned && a >= min_rel_speed_sq && c >= min_rel_speed_sq {
            break;
        }

        let mut accepted = false;
        let mut accepted_step = S::ZERO;

        for _ in 0..MAX_DAMP_RETRIES {
            let (dt1, dt2) = if lambda == S::ZERO && well_conditioned {
                // Direct `J⁻¹F` step avoids `JᵀJ` condition-number squaring at transverse hits.
                (-f.cross(j2) / cross, -f.cross(j1) / cross)
            } else {
                let eff_lam = lambda.max(lm_min_lambda);
                if a == S::ZERO {
                    (S::ZERO, g2 / (c * (S::ONE + eff_lam)))
                } else if c == S::ZERO {
                    (g1 / (a * (S::ONE + eff_lam)), S::ZERO)
                } else {
                    let diag1 = a * (S::ONE + eff_lam);
                    let diag2 = c * (S::ONE + eff_lam);
                    let det_a = cross * cross + a * c * eff_lam * (S::TWO + eff_lam);
                    if det_a == S::ZERO || !det_a.is_finite() {
                        break;
                    }
                    (
                        S::diff_of_products(diag2, g1, b, g2) / det_a,
                        S::diff_of_products(diag1, g2, b, g1) / det_a,
                    )
                }
            };

            if !dt1.is_finite() || !dt2.is_finite() {
                lambda = if lambda == S::ZERO {
                    lm_init_lambda
                } else {
                    lambda.mul_pow2(8.0)
                };
                continue;
            }

            let raw_t1 = t1 + dt1;
            let raw_t2 = t2 + dt2;
            let (mut next_t1, mut next_t2) = (raw_t1.clamp_unit(), raw_t2.clamp_unit());
            let (mut next_p1, mut next_d1) = eval_deriv1(next_t1);
            let (mut next_p2, mut next_d2) = eval_deriv2(next_t2);
            let mut next_diff = next_p1 - next_p2;
            let mut next_err = next_diff.length();

            // Active-set box-constrained LM step: when clamping pins one parameter onto a
            // `[0, 1]` boundary at a grazing crossing, solving the reduced 1D problem along the
            // remaining free parameter avoids stalling on tangential `JᵀJ` coupling.
            let t1_clamped = raw_t1 < S::ZERO || raw_t1 > S::ONE;
            let t2_clamped = raw_t2 < S::ZERO || raw_t2 > S::ONE;
            if t1_clamped && !t2_clamped && c > S::ZERO {
                let f_wall = scale_vec(next_p1 - p2);
                let dt2_1d = f_wall.dot(j2) / (c * (S::ONE + lambda));
                if dt2_1d.is_finite() {
                    let cand_t2 = (t2 + dt2_1d).clamp_unit();
                    let (cand_p2, cand_d2) = eval_deriv2(cand_t2);
                    let cand_diff = next_p1 - cand_p2;
                    let cand_err = cand_diff.length();
                    if cand_err < next_err {
                        next_t2 = cand_t2;
                        next_p2 = cand_p2;
                        next_d2 = cand_d2;
                        next_diff = cand_diff;
                        next_err = cand_err;
                    }
                }
            } else if t2_clamped && !t1_clamped && a > S::ZERO {
                let f_wall = scale_vec(p1 - next_p2);
                let dt1_1d = -f_wall.dot(j1) / (a * (S::ONE + lambda));
                if dt1_1d.is_finite() {
                    let cand_t1 = (t1 + dt1_1d).clamp_unit();
                    let (cand_p1, cand_d1) = eval_deriv1(cand_t1);
                    let cand_diff = cand_p1 - next_p2;
                    let cand_err = cand_diff.length();
                    if cand_err < next_err {
                        next_t1 = cand_t1;
                        next_p1 = cand_p1;
                        next_d1 = cand_d1;
                        next_diff = cand_diff;
                        next_err = cand_err;
                    }
                }
            }

            if next_err < err {
                accepted_step = (next_t1 - t1).abs().max((next_t2 - t2).abs());
                t1 = next_t1;
                t2 = next_t2;
                p1 = next_p1;
                d1 = next_d1;
                p2 = next_p2;
                d2 = next_d2;
                diff = next_diff;
                err = next_err;
                accepted = true;
                lambda = if lambda < lm_min_lambda {
                    S::ZERO
                } else {
                    lambda.mul_pow2(0.25)
                };
                break;
            }

            lambda = if lambda == S::ZERO {
                lm_init_lambda
            } else {
                lambda.mul_pow2(8.0)
            };
        }

        if !accepted || accepted_step <= step_tol {
            break;
        }
    }

    (t1, t2, p1, p2)
}

/// Refines a closest-point seed `t_seed ∈ [0, 1]` on a curve to a fixed `target` via up to 4
/// monotone, scale-invariant 1D Gauss–Newton steps (exact power-of-2 derivative rescaling prevents
/// `|d|²` overflow/underflow across the full IEEE-754 exponent range), returning
/// `(best_t, best_pos, best_dist)`.
pub(in crate::geom) fn project_point_onto_curve<S: Scalar>(
    eval_deriv: impl Fn(S) -> (Vec2<S>, Vec2<S>),
    target: Vec2<S>,
    t_seed: S,
) -> (S, Vec2<S>, S) {
    let mut t = t_seed.clamp_unit();
    let mut best_t = t;
    let (mut pos, mut deriv) = eval_deriv(t);
    let mut best_pos = pos;
    let mut best_dist = (target - pos).length();
    for _ in 0..4 {
        if !best_dist.is_finite() || best_dist == S::ZERO {
            break;
        }
        let d_scale = deriv.x.abs().max(deriv.y.abs());
        if d_scale == S::ZERO || !d_scale.is_finite() {
            break;
        }
        let diff = target - pos;
        let diff_scale = diff.x.abs().max(diff.y.abs());
        if diff_scale == S::ZERO || !diff_scale.is_finite() {
            break;
        }
        let d_exp = -d_scale.pow2_exp();
        let f_exp = -diff_scale.pow2_exp();
        let dn = Vec2::new(deriv.x.scale_pow2(d_exp), deriv.y.scale_pow2(d_exp));
        let fn_v = Vec2::new(diff.x.scale_pow2(f_exp), diff.y.scale_pow2(f_exp));
        let dt = (fn_v.dot(dn) / dn.square_length()).scale_pow2(d_exp - f_exp);
        if !dt.is_finite() {
            break;
        }
        let next_t = (t + dt).clamp_unit();
        let (next_pos, next_deriv) = eval_deriv(next_t);
        let next_dist = (target - next_pos).length();
        if next_dist >= best_dist {
            break;
        }
        best_dist = next_dist;
        best_t = next_t;
        best_pos = next_pos;
        if (next_t - t).abs() <= S::EPSILON {
            break;
        }
        t = next_t;
        pos = next_pos;
        deriv = next_deriv;
    }
    (best_t, best_pos, best_dist)
}

/// Polishes a candidate 2D curve-pair contact `(t1, t2)` given separate position and derivative
/// closures.
pub(in crate::geom) fn polish_curve_pair_generic<S: Scalar>(
    eval1: impl Fn(S) -> Vec2<S>,
    deriv1: impl Fn(S) -> Vec2<S>,
    eval2: impl Fn(S) -> Vec2<S>,
    deriv2: impl Fn(S) -> Vec2<S>,
    t1: S,
    t2: S,
    err_stop: S,
) -> (S, S) {
    let (t1, t2, _, _) = polish_curve_pair_with_deriv(
        |s| (eval1(s), deriv1(s)),
        |s| (eval2(s), deriv2(s)),
        t1,
        t2,
        err_stop,
    );
    (t1, t2)
}

/// Polishes a candidate 2D curve-pair contact `(t1, t2)` in `f64`.
pub(in crate::geom) fn polish_curve_pair<C1: ParamCurve, C2: ParamCurve>(
    c1: &C1,
    c2: &C2,
    t1: f64,
    t2: f64,
    err_stop: f64,
) -> (f64, f64) {
    polish_curve_pair_generic(
        |t| Vec2::from_point(c1.sample(t)),
        |t| {
            let v = c1.derivative(t);
            Vec2::new(v.x, v.y)
        },
        |u| Vec2::from_point(c2.sample(u)),
        |u| {
            let v = c2.derivative(u);
            Vec2::new(v.x, v.y)
        },
        t1,
        t2,
        err_stop,
    )
}

#[cfg(test)]
mod tests {
    use hegel::TestCase;

    use super::{CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc};
    use crate::geom::{
        primitives::{Box2D, Point, Transform},
        test_generators::{
            affine_transform, coord, cubic_bezier, line_segment, quadratic_bezier,
            similarity_transform, straight_line_svg_arc, svg_arc,
        },
        traits::{BoundingBox, ParamCurve, Transformable},
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-50.0, -50.0), Point::new(50.0, 50.0));

    fn assert_param_curve_laws<C: ParamCurve + BoundingBox + core::fmt::Debug>(
        curve: &C,
        t: f64,
        split_a: f64,
        split_b: f64,
        extra_split_tol: f64,
    ) {
        let bbox = curve.bounding_box();
        let fast_bbox = curve.fast_bounding_box();
        let size = bbox.width().max(bbox.height()).max(1.0);
        assert!(
            fast_bbox
                .inflate(1e-9 * size, 1e-9 * size)
                .contains_box(&bbox),
            "fast_bounding_box {fast_bbox:?} did not enclose bounding_box {bbox:?}"
        );

        // 0. Endpoint & baseline laws
        assert!(
            (curve.start() - curve.sample(0.0)).length() <= 1e-12 * size,
            "start() mismatch with sample(0.0)"
        );
        assert!(
            (curve.end() - curve.sample(1.0)).length() <= 1e-12 * size,
            "end() mismatch with sample(1.0)"
        );
        assert_eq!(
            curve.baseline(),
            LineSegment {
                from: curve.start(),
                to: curve.end(),
            }
        );

        // 1. Reversal law: reversed().sample(t) == sample(1 - t)
        let rev = curve.reversed();
        assert!(
            (rev.sample(t) - curve.sample(1.0 - t)).length() <= 1e-9 * size,
            "reversal mismatch at t={t}"
        );

        // 2. Reparameterization law: split_range(a..b).sample(t) == sample(a + t*(b - a))
        let sub = curve.split_range(split_a..split_b);
        let mapped_t = split_a + t * (split_b - split_a);
        let sub_pt = sub.sample(t);
        let orig_pt = curve.sample(mapped_t);
        let split_tol = (1e-8 * size).max(extra_split_tol);
        assert!(
            (sub_pt - orig_pt).length() <= split_tol,
            "split_range mismatch at t={t} in {split_a}..{split_b}: sub_curve={sub:?}, sub={sub_pt:?}, orig={orig_pt:?}, diff={:e}, tol={split_tol:e}, size={size:e}",
            (sub_pt - orig_pt).length()
        );

        // 2b. Split partition law: left.bbox ∪ right.bbox == curve.bbox
        let (left, right) = curve.split(split_a);
        assert!(
            (left.sample(1.0) - right.sample(0.0)).length() <= 1e-9 * size,
            "split discontinuity at s={split_a}"
        );
        let union_bbox = left.bounding_box().union(&right.bounding_box());
        let bbox_union_tol = (1e-7 * size).max(extra_split_tol);
        assert!(
            (union_bbox.min - bbox.min).length() <= bbox_union_tol
                && (union_bbox.max - bbox.max).length() <= bbox_union_tol,
            "split bbox union mismatch: union={union_bbox:?}, orig={bbox:?}, tol={bbox_union_tol:e}"
        );

        // 3. Central finite-difference derivative, tangent, and normal check
        let h = 1e-6;
        let t_mid = 0.05 + 0.9 * t;
        let fd = (curve.sample(t_mid + h) - curve.sample(t_mid - h)) / (2.0 * h);
        let deriv = curve.derivative(t_mid);
        let d_scale = deriv.length().max(size);
        assert!(
            (fd - deriv).length() <= 1e-4 * d_scale,
            "derivative mismatch at t={t_mid}: fd={fd:?}, deriv={deriv:?}"
        );
        if deriv.length() > 1e-9 * size {
            let tan = curve.tangent(t_mid);
            let norm = curve.normal(t_mid);
            assert!(
                (tan.length() - 1.0).abs() <= 1e-12
                    && (norm.length() - 1.0).abs() <= 1e-12
                    && tan.dot(norm).abs() <= 1e-12
                    && (tan.cross(norm) - 1.0).abs() <= 1e-12,
                "orthonormal frame mismatch at t={t_mid}: tan={tan:?}, norm={norm:?}"
            );
        }

        // 4. Bounding box soundness & tightness
        const SAMPLES: u32 = 200;
        let padded = bbox.inflate(1e-8 * size, 1e-8 * size);
        let mut s_min = curve.sample(0.0);
        let mut s_max = s_min;
        for i in 0..=SAMPLES {
            let p = curve.sample(f64::from(i) / f64::from(SAMPLES));
            assert!(
                padded.contains_inclusive(p),
                "sample {p:?} outside {bbox:?}"
            );
            s_min = s_min.min(p);
            s_max = s_max.max(p);
        }
        let tight_tol = 1e-2 * size;
        assert!(
            (s_min.x - bbox.min.x).abs() <= tight_tol
                && (bbox.max.x - s_max.x).abs() <= tight_tol
                && (s_min.y - bbox.min.y).abs() <= tight_tol
                && (bbox.max.y - s_max.y).abs() <= tight_tol,
            "bounding box not tight: bbox={bbox:?}, sampled=[{s_min:?}, {s_max:?}]"
        );
    }

    fn assert_transform_commutes<C: ParamCurve + Transformable>(
        curve: &C,
        transform: &Transform,
        t: f64,
    ) {
        let transformed = curve.transformed(transform);
        let lhs = transformed.sample(t);
        let rhs = transform.transform_point(curve.sample(t));
        let scale = lhs.x.abs().max(lhs.y.abs()).max(1.0);
        assert!(
            (lhs - rhs).length() <= 1e-9 * scale,
            "transform did not commute at t={t}: lhs={lhs:?}, rhs={rhs:?}"
        );
    }

    #[hegel::test]
    fn param_curve_and_transform_laws(tc: TestCase) {
        let t = tc.draw(coord(0.0, 1.0));
        let a = tc.draw(coord(0.0, 0.9));
        let b = tc.draw(coord(a + 0.05, 1.0));
        let xform = tc.draw(affine_transform(3.0, 50.0));

        let line: LineSegment = tc.draw(line_segment(BOUNDS));
        assert_param_curve_laws(&line, t, a, b, 0.0);
        assert_transform_commutes(&line, &xform, t);

        let quad: QuadraticBezierSegment = tc.draw(quadratic_bezier(BOUNDS));
        assert_param_curve_laws(&quad, t, a, b, 0.0);
        assert_transform_commutes(&quad, &xform, t);

        // Degree elevation preserves position and derivative, and endpoint tangents match legs
        let elevated = CubicBezierSegment::from(quad);
        assert_eq!(elevated, quad.to_cubic());
        let q_scale = quad.bounding_box().size().length().max(1.0);
        assert!(
            quad.control_polygon_bounds()
                .inflate(1e-9 * q_scale, 1e-9 * q_scale)
                .contains_box(&quad.bounding_box()),
            "exact quadratic bbox not contained in control_polygon_bounds"
        );
        assert!((elevated.sample(t) - quad.sample(t)).length() <= 1e-10 * q_scale);
        assert!((elevated.derivative(t) - quad.derivative(t)).length() <= 1e-10 * q_scale);
        assert!((quad.derivative(0.0) - (quad.ctrl - quad.from) * 2.0).length() <= 1e-10 * q_scale);
        assert!((quad.derivative(1.0) - (quad.to - quad.ctrl) * 2.0).length() <= 1e-10 * q_scale);

        let cubic: CubicBezierSegment = tc.draw(cubic_bezier(BOUNDS));
        assert_param_curve_laws(&cubic, t, a, b, 0.0);
        assert_transform_commutes(&cubic, &xform, t);
        let c_scale = cubic.bounding_box().size().length().max(1.0);
        assert!(
            cubic
                .control_polygon_bounds()
                .inflate(1e-9 * c_scale, 1e-9 * c_scale)
                .contains_box(&cubic.bounding_box()),
            "exact cubic bbox not contained in control-polygon control_polygon_bounds"
        );
        assert!(
            (cubic.derivative(0.0) - (cubic.ctrl1 - cubic.from) * 3.0).length() <= 1e-10 * c_scale
        );
        assert!(
            (cubic.derivative(1.0) - (cubic.to - cubic.ctrl2) * 3.0).length() <= 1e-10 * c_scale
        );

        let curved_svg = tc.draw(svg_arc(BOUNDS));
        // SVG 1.1 F.6.5 center reconstruction from `f64` endpoints `(from, to)` has two
        // irreducible conditioning regimes on `split` / `split_range` subarcs:
        // - Near-semicircle (`|cos(s/2)| << 1`): `O(max_r * δ / max(|cos(s/2)|, √δ))` where
        //   `δ = 4·ε·ep_scale / min_r`.
        // - Near-full (`s > π`, `|sin(s/2)| << 1`): chord-normal rotation `O(max_r * δ / |sin(s/2)|)`.
        // On normal arcs both terms are `O(ε·ep_scale) << 1e-8 * size`.
        let svg_split_cond = {
            let resolved = curved_svg.to_arc();
            let orig_sweep = resolved.sweep_angle.radians.abs();
            let min_r = resolved.radii.x.abs().min(resolved.radii.y.abs());
            let max_r = resolved.radii.x.abs().max(resolved.radii.y.abs());
            let ep_scale = curved_svg
                .from
                .x
                .abs()
                .max(curved_svg.from.y.abs())
                .max(curved_svg.to.x.abs())
                .max(curved_svg.to.y.abs())
                .max(1.0);
            if min_r > 0.0 {
                let delta = 4.0 * f64::EPSILON * ep_scale / min_r;
                [
                    orig_sweep,
                    orig_sweep * (b - a),
                    orig_sweep * a,
                    orig_sweep * (1.0 - a),
                ]
                .into_iter()
                .filter(|&s| s >= crate::geom::SQRT_EPSILON)
                .map(|s| {
                    let half = 0.5 * s;
                    let semi = 4.0 * max_r * delta / half.cos().abs().max(delta.sqrt());
                    let full = if s > core::f64::consts::PI {
                        4.0 * max_r * delta / (2.0 * half.sin().abs()).max(delta)
                    } else {
                        0.0
                    };
                    semi.max(full)
                })
                .fold(0.0_f64, f64::max)
            } else {
                0.0
            }
        };
        assert_param_curve_laws(&curved_svg, t, a, b, svg_split_cond);

        // Large-coordinate (`coord_scale >> extent`) fast-vs-exact bounding-box enclosure for
        // `SvgArc` (both normal-extent and near-ULP tiny-extent arcs), exercising `mid ± bound`
        // ULP rounding and tiny-sweep squared-chord inclusion.
        let shift_exp = tc.draw(coord(6.0, 12.0));
        let shift = 10.0_f64.powf(shift_exp);
        let far_svg = if tc.draw(hegel::generators::booleans()) {
            let tiny_scale = 10.0_f64.powf(tc.draw(coord(-12.0, -3.0)));
            curved_svg
                .transformed(&Transform::scale(tiny_scale, tiny_scale))
                .transformed(&Transform::translation(shift, shift))
        } else {
            curved_svg.transformed(&Transform::translation(shift, shift))
        };
        let far_exact = far_svg.bounding_box();
        let far_fast = far_svg.fast_bounding_box();
        assert!(
            far_fast.contains_box(&far_exact),
            "far SvgArc fast_bounding_box {far_fast:?} failed to enclose exact {far_exact:?} for {far_svg:?}"
        );

        let arc = if tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(4),
        ) == 0
        {
            tc.event("param_laws/full_turn_arc");
            let base = curved_svg.to_arc();
            let sign = if tc.draw(hegel::generators::booleans()) {
                1.0
            } else {
                -1.0
            };
            super::Arc {
                sweep_angle: crate::geom::primitives::Angle::radians(sign * core::f64::consts::TAU),
                ..base
            }
        } else {
            curved_svg.to_arc()
        };
        assert_param_curve_laws(&arc, t, a, b, 0.0);
        assert_transform_commutes(&arc, &xform, t);

        // Straight-line `SvgArc` obeys all `ParamCurve` and affine transform laws identically to a line.
        let straight_svg = tc.draw(straight_line_svg_arc(BOUNDS));
        assert_param_curve_laws(&straight_svg, t, a, b, 0.0);
        assert_transform_commutes(&straight_svg, &xform, t);
    }

    #[hegel::test]
    fn cubic_inflections_are_sorted_and_zero_curvature(tc: TestCase) {
        let cubic = tc.draw(cubic_bezier(BOUNDS));
        let inflections = cubic.inflections();
        match inflections.len() {
            0 => tc.event("inflections/0"),
            1 => tc.event("inflections/1"),
            _ => tc.event("inflections/2"),
        }
        let size = cubic.bounding_box().size().length().max(1.0);

        for &[t0, t1] in inflections.array_windows::<2>() {
            assert!(
                t0 < t1,
                "inflections not strictly ascending: {inflections:?}"
            );
        }
        let curvature_num = |t: f64| -> f64 {
            let d1 = cubic.derivative(t);
            // Second derivative B''(t) = 6[(1-t)(ctrl2 - 2*ctrl1 + from) + t(to - 2*ctrl2 + ctrl1)]
            let d2 = ((cubic.ctrl2 - cubic.ctrl1) - (cubic.ctrl1 - cubic.from)) * (6.0 * (1.0 - t))
                + ((cubic.to - cubic.ctrl2) - (cubic.ctrl2 - cubic.ctrl1)) * (6.0 * t);
            d1.cross(d2)
        };
        for &t in &inflections {
            assert!(t > 0.0 && t < 1.0, "inflection out of (0, 1): {t}");
            let cross = curvature_num(t);
            assert!(
                cross.abs() <= 1e-6 * size * size,
                "non-zero curvature at inflection t={t}: cross={cross}"
            );
        }

        // Completeness oracle (IVT): if signed curvature numerator changes sign between two
        // interior samples, `inflections()` must contain a parameter in between.
        let t_a = tc.draw(coord(0.02, 0.90));
        let t_b = tc.draw(coord(t_a + 0.05, 0.98));
        let k_a = curvature_num(t_a);
        let k_b = curvature_num(t_b);
        let k_floor = 1e-5 * size * size;
        if k_a * k_b < 0.0 && k_a.abs() > k_floor && k_b.abs() > k_floor {
            tc.event("inflections/curvature_sign_change");
            assert!(
                inflections.iter().any(|&t| t > t_a && t < t_b),
                "missed inflection between {t_a} (k={k_a}) and {t_b} (k={k_b}): got {inflections:?}"
            );
        }
    }

    #[hegel::test]
    fn cubic_self_intersection_is_sound_complete_and_invariant(tc: TestCase) {
        use crate::geom::{intersect::Intersections, test_generators::point_in};

        // Mix general loops, sheared thin loops (where cross-product cancellation makes
        // pre-polish residual exceed `8ε · coord_scale`, exercising `polish_curve_pair` with
        // `clamp_unit = false`), degree-elevated quadratics (`u_d == 0`), teardrop/outside-
        // boundary loops, and arbitrary cubics.
        let (cubic, planted) = match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(4),
        ) {
            0 | 1 => {
                let is_thin = tc.draw(hegel::generators::booleans());
                let (t1, t2) = if is_thin {
                    tc.event("self_intersection/planted_thin_loop");
                    let t1 = tc.draw(coord(0.10, 0.85));
                    let gap = 10.0_f64.powf(tc.draw(coord(-6.0, -1.7)));
                    (t1, (t1 + gap).min(0.95))
                } else {
                    let t1 = tc.draw(coord(0.05, 0.70));
                    let t2 = tc.draw(coord(t1 + 0.10, 0.95));
                    (t1, t2)
                };
                let from = tc.draw(point_in(BOUNDS));
                let to = tc.draw(point_in(BOUNDS));
                let other = tc.draw(point_in(BOUNDS));
                let w0 = |t: f64| (1.0 - t).powi(3);
                let w1 = |t: f64| 3.0 * (1.0 - t).powi(2) * t;
                let w2 = |t: f64| 3.0 * (1.0 - t) * t.powi(2);
                let w3 = |t: f64| t.powi(3);
                let dw1 = w1(t2) - w1(t1);
                let dw2 = w2(t2) - w2(t1);
                let mut cbs = if dw2.abs() >= dw1.abs() {
                    let rhs = (from - Point::zero()) * (w0(t1) - w0(t2))
                        + (other - Point::zero()) * (w1(t1) - w1(t2))
                        + (to - Point::zero()) * (w3(t1) - w3(t2));
                    CubicBezierSegment {
                        from,
                        ctrl1: other,
                        ctrl2: Point::zero() + rhs / dw2,
                        to,
                    }
                } else {
                    let rhs = (from - Point::zero()) * (w0(t1) - w0(t2))
                        + (other - Point::zero()) * (w2(t1) - w2(t2))
                        + (to - Point::zero()) * (w3(t1) - w3(t2));
                    CubicBezierSegment {
                        from,
                        ctrl1: Point::zero() + rhs / dw1,
                        ctrl2: other,
                        to,
                    }
                };
                if is_thin && tc.draw(hegel::generators::booleans()) {
                    // Shift by `10^[4..7]` so edge cross-products lose precision.
                    let shift_mag = 10.0_f64.powf(tc.draw(coord(4.0, 7.0)));
                    let sx = if tc.draw(hegel::generators::booleans()) {
                        shift_mag
                    } else {
                        -shift_mag
                    };
                    let sy = if tc.draw(hegel::generators::booleans()) {
                        shift_mag
                    } else {
                        -shift_mag
                    };
                    cbs = cbs.transformed(&Transform::translation(sx, sy));
                }
                (cbs, Some((t1, t2)))
            }
            2 => {
                // Sheared narrow ribbon loop: `x(t) = (t - t0)³ - a²(t - t0)`,
                // `y(t) = S(t - t0)² + shear·x(t)` with large shear (`10^[2..6]`), where the
                // closed-form edge cross-products cancel digits and require unclamped LM polishing.
                tc.event("self_intersection/sheared_narrow_loop");
                let t0 = tc.draw(coord(0.15, 0.85));
                let half_gap = 10.0_f64.powf(tc.draw(coord(-5.0, -1.2)));
                let s_y = 10.0_f64.powf(tc.draw(coord(-4.0, 1.0)));
                let shear = 10.0_f64.powf(tc.draw(coord(2.0, 6.0)));
                let to_bez = |c0: f64, c1: f64, c2: f64, c3: f64| {
                    [
                        c0,
                        c0 + c1 / 3.0,
                        c0 + (2.0 * c1 + c2) / 3.0,
                        c0 + c1 + c2 + c3,
                    ]
                };
                let bx = to_bez(
                    -t0.powi(3) + half_gap * half_gap * t0,
                    3.0 * t0 * t0 - half_gap * half_gap,
                    -3.0 * t0,
                    1.0,
                );
                let by = to_bez(s_y * t0 * t0, -2.0 * s_y * t0, s_y, 0.0);
                let [x0, x1, x2, x3] = bx;
                let [y0, y1, y2, y3] = by;
                let mk_pt = |x: f64, y: f64| Point::new(x, y + shear * x);
                let cbs = CubicBezierSegment {
                    from: mk_pt(x0, y0),
                    ctrl1: mk_pt(x1, y1),
                    ctrl2: mk_pt(x2, y2),
                    to: mk_pt(x3, y3),
                };
                let t1 = t0 - half_gap;
                let t2 = t0 + half_gap;
                let planted = if (0.02..=0.98).contains(&t1) && (0.02..=0.98).contains(&t2) {
                    Some((t1, t2))
                } else {
                    None
                };
                (cbs, planted)
            }
            3 => {
                // Degree-elevated quadratic (`u_d == 0`, no loop), closed teardrop (`from == to`),
                // and loops whose crossing lies just outside `[0, 1]`.
                match tc.draw(
                    hegel::generators::integers::<u8>()
                        .min_value(0)
                        .max_value(2),
                ) {
                    0 => {
                        tc.event("self_intersection/elevated_quadratic");
                        (tc.draw(quadratic_bezier(BOUNDS)).to_cubic(), None)
                    }
                    1 => {
                        tc.event("self_intersection/closed_teardrop");
                        let p = tc.draw(point_in(BOUNDS));
                        let c1 = tc.draw(point_in(BOUNDS));
                        let c2 = tc.draw(point_in(BOUNDS));
                        (
                            CubicBezierSegment {
                                from: p,
                                ctrl1: c1,
                                ctrl2: c2,
                                to: p,
                            },
                            None,
                        )
                    }
                    _ => {
                        tc.event("self_intersection/boundary_outside_loop");
                        let t1 = -tc.draw(coord(1.6e-8, 3.0e-8));
                        let t2 = tc.draw(coord(0.35, 0.85));
                        let from = tc.draw(point_in(BOUNDS));
                        let to = tc.draw(point_in(BOUNDS));
                        let other = tc.draw(point_in(BOUNDS));
                        let w0 = |t: f64| (1.0 - t).powi(3);
                        let w1 = |t: f64| 3.0 * (1.0 - t).powi(2) * t;
                        let w2 = |t: f64| 3.0 * (1.0 - t) * t.powi(2);
                        let w3 = |t: f64| t.powi(3);
                        let dw2 = w2(t2) - w2(t1);
                        let rhs = (from - Point::zero()) * (w0(t1) - w0(t2))
                            + (other - Point::zero()) * (w1(t1) - w1(t2))
                            + (to - Point::zero()) * (w3(t1) - w3(t2));
                        let shift_mag = 10.0_f64.powf(tc.draw(coord(5.0, 7.0)));
                        let cbs = CubicBezierSegment {
                            from,
                            ctrl1: other,
                            ctrl2: Point::zero() + rhs / dw2,
                            to,
                        }
                        .transformed(&Transform::translation(shift_mag, -shift_mag));
                        (cbs, None)
                    }
                }
            }
            _ => (tc.draw(cubic_bezier(BOUNDS)), None),
        };

        let size = cubic.bounding_box().size().length().max(1.0);
        let found = cubic.self_intersection();

        if let Some((t1, t2)) = found {
            tc.event("self_intersection/found");
            assert!(
                (0.0..=1.0).contains(&t1) && (0.0..=1.0).contains(&t2) && t1 < t2,
                "invalid self-intersection ordering ({t1}, {t2})"
            );
            assert!(
                !(t1 <= 1e-8 && t2 >= 1.0 - 1e-8),
                "teardrop closure ({t1}, {t2}) must not be reported as self-intersection"
            );
            let err = (cubic.sample(t1) - cubic.sample(t2)).length();
            assert!(
                err <= 1e-7 * size,
                "unsound self-intersection ({t1}, {t2}): err={err:e} for {cubic:?}"
            );
            // Loop-Blinn trichotomy: a non-cusp loop has no real inflections.
            if t2 - t1 > 1e-3 {
                assert!(
                    cubic.inflections().is_empty(),
                    "loop cubic ({t1}, {t2}) unexpectedly reported inflections {:?}: {cubic:?}",
                    cubic.inflections()
                );
            }

            // Reversal and affine invariance on well-conditioned interior transverse self-crossings
            // strictly away from the `[0, 1]` domain boundaries and cusp/needle singularities.
            let v1 = cubic.derivative(t1);
            let v2 = cubic.derivative(t2);
            let d0 = cubic.ctrl1 - cubic.from;
            let d1 = cubic.ctrl2 - cubic.ctrl1;
            let d2 = cubic.to - cubic.ctrl2;
            let ext = d0.length().max(d1.length()).max(d2.length());
            let c_scale = d0
                .cross(d1)
                .abs()
                .max(d0.cross(d2).abs())
                .max(d1.cross(d2).abs());
            let is_transverse = v1.cross(v2).abs() > 1e-4 * v1.length() * v2.length()
                && t2 - t1 > 1e-3
                && c_scale > 1e-4 * ext * ext;
            let strictly_interior =
                (1e-3..=1.0 - 1e-3).contains(&t1) && (1e-3..=1.0 - 1e-3).contains(&t2);
            if is_transverse && strictly_interior {
                let rev = cubic.reversed().self_intersection();
                assert!(
                    matches!(rev, Some((rt1, rt2)) if (rt1 - (1.0 - t2)).abs() <= 1e-5 && (rt2 - (1.0 - t1)).abs() <= 1e-5),
                    "reversal mismatch: orig=({t1}, {t2}), rev={rev:?} for {cubic:?}"
                );

                let aff = tc.draw(affine_transform(3.0, 50.0));
                let bbox_size = cubic.bounding_box().size().length();
                let coord_scale = cubic
                    .from
                    .x
                    .abs()
                    .max(cubic.from.y.abs())
                    .max(cubic.to.x.abs())
                    .max(cubic.to.y.abs())
                    .max(1.0);
                let shift_scale = aff.m31.abs().max(aff.m32.abs()).max(coord_scale);
                // Only assert affine invariance when the cubic isn't absorbed into translation
                // ULP noise (either from `aff` or from an already far-from-origin cubic).
                if bbox_size >= 1e-4 * shift_scale {
                    let moved = cubic.transformed(&aff).self_intersection();
                    assert!(
                        matches!(moved, Some((mt1, mt2)) if (mt1 - t1).abs() <= 1e-5 && (mt2 - t2).abs() <= 1e-5),
                        "affine transform mismatch: orig=({t1}, {t2}), moved={moved:?} for {cubic:?}"
                    );
                }

                // Independent cross-oracle: splitting at `mid = 0.5 * (t1 + t2)` must produce a
                // matching `Cubic × Cubic` intersection between `left` and `right` whenever
                // `f64` `split(mid)` doesn't lose half the mantissa to a huge translation offset.
                if t2 - t1 > 1e-2 && bbox_size >= 1e-4 * coord_scale {
                    let mid = f64::midpoint(t1, t2);
                    let (left, right) = cubic.split(mid);
                    let expected_l = t1 / mid;
                    let expected_r = (t2 - mid) / (1.0 - mid);
                    let split_hits = left.intersections(&right);
                    assert!(
                        split_hits.iter().any(|&(lt, rt)| {
                            (lt - expected_l).abs() <= 1e-4 && (rt - expected_r).abs() <= 1e-4
                        }),
                        "split cross-oracle disagreed with self_intersection ({t1}, {t2}): split_hits={split_hits:?}"
                    );
                }
            }
        } else {
            tc.event("self_intersection/none");
            // Completeness cross-oracle on unplanted cubics: non-adjacent subcurves `[0..0.45]`
            // and `[0.55..1.0]` must not have a well-conditioned interior transverse crossing.
            let left = cubic.split_range(0.0..0.45);
            let right = cubic.split_range(0.55..1.0);
            for (lt, rt) in left.intersections(&right) {
                let t1 = 0.45 * lt;
                let t2 = 0.55 + 0.45 * rt;
                if (1e-3..=1.0 - 1e-3).contains(&t1) && (1e-3..=1.0 - 1e-3).contains(&t2) {
                    let v1 = cubic.derivative(t1);
                    let v2 = cubic.derivative(t2);
                    let l1 = v1.length();
                    let l2 = v2.length();
                    let cross = v1.cross(v2).abs();
                    assert!(
                        !(l1 > 1e-2 * size && l2 > 1e-2 * size && cross > 1e-2 * l1 * l2),
                        "self_intersection() returned None but non-adjacent subcurves crossed transversely at ({t1}, {t2}) for {cubic:?}"
                    );
                }
            }
        }

        // Completeness on planted non-degenerate loops whose coordinates were not quantized by a
        // huge far-from-origin shift (`coord_scale <= 1e4 * ext`).
        if let Some((pt1, pt2)) = planted {
            let d0 = cubic.ctrl1 - cubic.from;
            let d1 = cubic.ctrl2 - cubic.ctrl1;
            let d2 = cubic.to - cubic.ctrl2;
            let c_scale = d0
                .cross(d1)
                .abs()
                .max(d0.cross(d2).abs())
                .max(d1.cross(d2).abs());
            let ext = d0.length().max(d1.length()).max(d2.length());
            let coord_scale = cubic
                .from
                .x
                .abs()
                .max(cubic.from.y.abs())
                .max(cubic.to.x.abs())
                .max(cubic.to.y.abs())
                .max(1.0);
            if ext > 1e-3
                && c_scale > 1e-4 * ext * ext
                && coord_scale <= 1e4 * ext
                && pt2 - pt1 >= 1e-3
            {
                tc.event("self_intersection/planted_checked");
                assert!(
                    matches!(found, Some((t1, t2)) if (t1 - pt1).abs() <= 1e-5 && (t2 - pt2).abs() <= 1e-5),
                    "missed planted self-intersection ({pt1}, {pt2}) for {cubic:?}: got {found:?}"
                );
            }
        }
    }

    #[hegel::test]
    fn svg_arc_roundtrip_and_affine_transform(tc: TestCase) {
        let arc_svg: SvgArc = tc.draw(svg_arc(BOUNDS));
        match (arc_svg.flags.large_arc, arc_svg.flags.sweep) {
            (false, false) => tc.event("arc_flags/small_ccw"),
            (false, true) => tc.event("arc_flags/small_cw"),
            (true, false) => tc.event("arc_flags/large_ccw"),
            (true, true) => tc.event("arc_flags/large_cw"),
        }
        let t = tc.draw(coord(0.0, 1.0));

        // Endpoint-parameterized `SvgArc` stores `(from, to)` in `f64`; a 1-ULP rounding of
        // `to - from` rotates the chord normal (and thus the SVG F.6.5 reconstructed center) by
        // `O(ε * coord_scale / |to - from|)`. On normal arcs this is `~1e-12`; on nearly-full
        // `2π - 1e-10` arcs far from the origin it is the irreducible IEEE-754 conditioning floor.
        let endpoint_cond = |s: &SvgArc| -> f64 {
            let chord = (s.to - s.from).length();
            let cscale = s
                .from
                .x
                .abs()
                .max(s.from.y.abs())
                .max(s.to.x.abs())
                .max(s.to.y.abs())
                .max(1.0);
            let rx = s.radii.x.abs();
            let ry = s.radii.y.abs();
            let min_r = rx.min(ry);
            let aspect = if min_r > 0.0 { rx.max(ry) / min_r } else { 1.0 };
            if chord > 0.0 {
                f64::EPSILON * cscale * aspect / chord
            } else {
                0.0
            }
        };

        // 1. SvgArc -> Arc -> SvgArc roundtrip preserves geometry
        // (antipodal semicircles have O(sqrt(eps)) conditioning in sqrt(1 - lambda)).
        let arc = arc_svg.to_arc();
        let roundtrip = arc.to_svg_arc();
        let scale = arc_svg.bounding_box().size().length().max(1.0);
        let rt_tol = 1e-5_f64.max(32.0 * endpoint_cond(&arc_svg));
        assert!((roundtrip.to_arc().sample(t) - arc.sample(t)).length() <= rt_tol * scale);

        // 1a. `ParamCurve for SvgArc` endpoint, split, split_range, and tangent/normal laws.
        assert_eq!(arc_svg.start(), arc_svg.from);
        assert_eq!(arc_svg.end(), arc_svg.to);
        assert_eq!(
            arc_svg.baseline(),
            LineSegment {
                from: arc_svg.from,
                to: arc_svg.to,
            }
        );
        let s = tc.draw(coord(0.05, 0.95));
        let (left_svg, right_svg) = arc_svg.split(s);
        assert_eq!(left_svg.start(), arc_svg.from);
        assert_eq!(right_svg.end(), arc_svg.to);
        assert_eq!(left_svg.end(), right_svg.start());
        let (l0, r0) = arc_svg.split(0.0);
        assert_eq!(l0.start(), arc_svg.from);
        assert_eq!(l0.end(), arc_svg.from);
        assert_eq!(r0.start(), arc_svg.from);
        assert_eq!(r0.end(), arc_svg.to);
        let (l1, r1) = arc_svg.split(1.0);
        assert_eq!(l1.start(), arc_svg.from);
        assert_eq!(l1.end(), arc_svg.to);
        assert_eq!(r1.start(), arc_svg.to);
        assert_eq!(r1.end(), arc_svg.to);
        // Bounding box soundness and tightness directly on `SvgArc`
        let svg_bb = arc_svg.bounding_box();
        let svg_padded = svg_bb.inflate(1e-7 * scale, 1e-7 * scale);
        let mut s_min = arc_svg.sample(0.0);
        let mut s_max = s_min;
        for i in 0..=200 {
            let p = arc_svg.sample(f64::from(i) / 200.0);
            assert!(
                svg_padded.contains_inclusive(p),
                "SvgArc sample {p:?} outside bounding_box {svg_bb:?}"
            );
            s_min = s_min.min(p);
            s_max = s_max.max(p);
        }
        let tight_tol = 1e-2 * scale;
        assert!(
            (s_min.x - svg_bb.min.x).abs() <= tight_tol
                && (svg_bb.max.x - s_max.x).abs() <= tight_tol
                && (s_min.y - svg_bb.min.y).abs() <= tight_tol
                && (svg_bb.max.y - s_max.y).abs() <= tight_tol,
            "SvgArc bounding_box not tight: bbox={svg_bb:?}, sampled=[{s_min:?}, {s_max:?}]"
        );
        let sub_a = tc.draw(coord(0.0, 0.85));
        let sub_b = tc.draw(coord(sub_a + 0.1, 1.0));
        let sub_svg = arc_svg.split_range(sub_a..sub_b);
        let sub_tol = rt_tol.max(32.0 * endpoint_cond(&sub_svg));
        assert!(
            (sub_svg.sample(t) - arc_svg.sample(sub_a + t * (sub_b - sub_a))).length()
                <= sub_tol * scale,
            "SvgArc::split_range({sub_a}..{sub_b}) sample mismatch at t={t}"
        );
        if arc_svg.derivative(t).length() > 1e-9 * scale {
            let tan = arc_svg.tangent(t);
            let norm = arc_svg.normal(t);
            assert!(
                (tan.length() - 1.0).abs() <= 1e-12
                    && (norm.length() - 1.0).abs() <= 1e-12
                    && tan.dot(norm).abs() <= 1e-12
                    && (tan.cross(norm) - 1.0).abs() <= 1e-12,
                "SvgArc orthonormal frame mismatch at t={t}: tan={tan:?}, norm={norm:?}"
            );
        }

        // 1b. Center-parameterized Arc -> SvgArc -> Arc roundtrip also preserves orientation
        // under signed / opposite-sign radii (`rx * ry < 0` reflection).
        let sx = if tc.draw(hegel::generators::booleans()) {
            1.0
        } else {
            -1.0
        };
        let sy = if tc.draw(hegel::generators::booleans()) {
            1.0
        } else {
            -1.0
        };
        let signed_arc = super::Arc {
            radii: crate::geom::primitives::vector(arc.radii.x * sx, arc.radii.y * sy),
            ..arc
        };
        if sx * sy < 0.0 {
            tc.event("arc_roundtrip/reflected_radii");
        }
        let signed_rt = signed_arc.to_svg_arc().to_arc();
        assert!(
            (signed_rt.sample(t) - signed_arc.sample(t)).length() <= rt_tol * scale,
            "signed-radius Arc roundtrip mismatch: signed_arc={signed_arc:?}, rt={signed_rt:?}"
        );

        // 2. Under similarity transform, parameterization commutes pointwise
        let sim = tc.draw(similarity_transform(50.0));
        let sim_arc = arc_svg.transformed(&sim);
        let lhs = sim_arc.to_arc().sample(t);
        let rhs = sim.transform_point(arc_svg.to_arc().sample(t));
        let sim_scale = lhs
            .x
            .abs()
            .max(lhs.y.abs())
            .max(sim_arc.radii.x.abs())
            .max(sim_arc.radii.y.abs())
            .max(1.0);
        let sim_tol = 1e-5_f64.max(32.0 * endpoint_cond(&sim_arc));
        assert!(
            (lhs - rhs).length() <= sim_tol * sim_scale,
            "similarity transform mismatch: lhs={lhs:?}, rhs={rhs:?}"
        );

        // 3. Under general affine transform (shears, reflections, non-uniform scale),
        // every transformed sample lies on the transformed ellipse (in its canonical unit-circle frame).
        let aff = tc.draw(affine_transform(3.0, 50.0));
        let aff_svg = arc_svg.transformed(&aff);
        let aff_arc = aff_svg.to_arc();
        let to_unit = Transform::translation(-aff_arc.center.x, -aff_arc.center.y)
            .then_rotate(-aff_arc.x_rotation)
            .then_scale(1.0 / aff_arc.radii.x, 1.0 / aff_arc.radii.y);
        let mapped = aff.transform_point(arc_svg.to_arc().sample(t));
        let unit_pt = to_unit.transform_point(mapped);
        let radial_err = (unit_pt.to_vector().length() - 1.0).abs();
        let aff_tol = 1e-5_f64.max(32.0 * endpoint_cond(&aff_svg));
        assert!(
            radial_err <= aff_tol,
            "affine-transformed arc point not on transformed ellipse: radial_err={radial_err} > tol={aff_tol}"
        );
    }

    /// Direct contract test on `polish_curve_pair`: verifies strict residual monotonicity
    /// (`|c1(t1') - c2(t2')| <= |c1(t1_clamped) - c2(t2_clamped)|`), `[0, 1]²` clamping, and
    /// finite termination across general, single-cusp (`a == 0` / `c == 0`), double-cusp
    /// (`d_scale == 0`), subnormal-derivative (`!f.is_finite()`), and extreme-scale (`det_a` /
    /// `dt` overflow) regimes.
    #[hegel::test]
    fn polish_curve_pair_is_monotone_bounded_and_finite(tc: TestCase) {
        use crate::geom::test_generators::point_in;

        let regime = tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(4),
        );
        match regime {
            0 => {
                tc.event("polish/general_monotone");
                let c1 = tc.draw(quadratic_bezier(BOUNDS));
                let c2 = tc.draw(cubic_bezier(BOUNDS));
                let t1 = tc.draw(coord(-0.2, 1.2));
                let t2 = tc.draw(coord(-0.2, 1.2));
                let init_err =
                    (c1.sample(t1.clamp(0.0, 1.0)) - c2.sample(t2.clamp(0.0, 1.0))).square_length();
                let (pt1, pt2) = super::polish_curve_pair(&c1, &c2, t1, t2, 1e-14);
                assert!((0.0..=1.0).contains(&pt1) && (0.0..=1.0).contains(&pt2));
                let final_err = (c1.sample(pt1) - c2.sample(pt2)).square_length();
                assert!(
                    final_err <= init_err * (1.0 + 1e-12) + 1e-28,
                    "polish increased residual: init={init_err:e}, final={final_err:e}"
                );
            }
            1 => {
                // Single zero-velocity cusp endpoint (`a == 0` and `c == 0` in both operand orders)
                // starting away from the contact so 1D LM branch runs on both operands.
                tc.event("polish/single_cusp_1d_lm");
                let p = tc.draw(point_in(BOUNDS));
                let w = tc.draw(coord(2.0, 15.0));
                let cusp = CubicBezierSegment {
                    from: p,
                    ctrl1: p,
                    ctrl2: p + crate::geom::primitives::vector(w, 0.5 * w),
                    to: p + crate::geom::primitives::vector(w, w),
                };
                let smooth = QuadraticBezierSegment {
                    from: p + crate::geom::primitives::vector(-w, 0.2 * w),
                    ctrl: p + crate::geom::primitives::vector(0.0, -0.2 * w),
                    to: p + crate::geom::primitives::vector(w, 0.2 * w),
                };
                let u_seed = tc.draw(coord(0.15, 0.85));
                let init1 = (cusp.sample(0.0) - smooth.sample(u_seed)).square_length();
                let (t1, u1) = super::polish_curve_pair(&cusp, &smooth, 0.0, u_seed, 1e-14);
                assert!((0.0..=1.0).contains(&t1) && (0.0..=1.0).contains(&u1));
                assert!((cusp.sample(t1) - smooth.sample(u1)).square_length() <= init1 + 1e-24);
                let (u2, t2) = super::polish_curve_pair(&smooth, &cusp, u_seed, 0.0, 1e-14);
                assert!((0.0..=1.0).contains(&u2) && (0.0..=1.0).contains(&t2));
                assert!((smooth.sample(u2) - cusp.sample(t2)).square_length() <= init1 + 1e-24);
            }
            2 => {
                // Both derivatives zero (`d_scale == 0`) with non-zero separation -> clean break.
                tc.event("polish/double_cusp_zero_deriv");
                let p1 = tc.draw(point_in(BOUNDS));
                let p2 = p1 + crate::geom::primitives::vector(tc.draw(coord(0.5, 5.0)), 1.0);
                let c1 = CubicBezierSegment {
                    from: p1,
                    ctrl1: p1,
                    ctrl2: p1 + crate::geom::primitives::vector(1.0, 2.0),
                    to: p1 + crate::geom::primitives::vector(2.0, 0.0),
                };
                let c2 = CubicBezierSegment {
                    from: p2,
                    ctrl1: p2,
                    ctrl2: p2 + crate::geom::primitives::vector(1.0, -2.0),
                    to: p2 + crate::geom::primitives::vector(2.0, 0.0),
                };
                let (t1, t2) = super::polish_curve_pair(&c1, &c2, 0.0, 0.0, 1e-14);
                assert_eq!((t1, t2), (0.0, 0.0));
            }
            3 => {
                // Subnormal derivative (`1e-310`) with `O(1)` separation -> `!f.is_finite()` break.
                tc.event("polish/subnormal_deriv_f_overflow");
                let dx = tc.draw(coord(1.0, 10.0));
                let c1 = QuadraticBezierSegment {
                    from: Point::new(0.0, 0.0),
                    ctrl: Point::new(1e-310, 0.0),
                    to: Point::new(2e-310, 1e-310),
                };
                let c2 = QuadraticBezierSegment {
                    from: Point::new(dx, 0.0),
                    ctrl: Point::new(dx + 1e-310, 1e-310),
                    to: Point::new(dx + 2e-310, 0.0),
                };
                let (t1, t2) = super::polish_curve_pair(&c1, &c2, 0.5, 0.5, 1e-14);
                assert!((0.0..=1.0).contains(&t1) && (0.0..=1.0).contains(&t2));
            }
            _ => {
                // Extreme mixed-scale / huge-offset curves triggering `det_a == 0` underflow and
                // non-finite `dt` damping recovery without panicking or emitting NaN.
                tc.event("polish/extreme_scale_damping");
                let s = tc.draw(coord(1.0, 5.0));
                let c1 = QuadraticBezierSegment {
                    from: Point::new(0.0, 0.0),
                    ctrl: Point::new(s, 0.0),
                    to: Point::new(2.0 * s, s),
                };
                let c2 = QuadraticBezierSegment {
                    from: Point::new(s, 1e-150),
                    ctrl: Point::new(s + 1e-155, 1e-150 + 1e-155),
                    to: Point::new(s + 2e-155, 1e-150),
                };
                let (t1, t2) = super::polish_curve_pair(&c1, &c2, 0.25, 0.5, 0.0);
                assert!((0.0..=1.0).contains(&t1) && (0.0..=1.0).contains(&t2));
                // Huge `f = diff / d_scale` (`~1e303`) with tiny `cross` (`~1e-10`) overflows
                // `-f.cross(j2) / cross` -> hits `!dt1.is_finite() || !dt2.is_finite()` damping.
                let c3 = QuadraticBezierSegment {
                    from: Point::new(0.0, 0.0),
                    ctrl: Point::new(1e-150, 0.0),
                    to: Point::new(2e-150, 1e-150),
                };
                let c4 = QuadraticBezierSegment {
                    from: Point::new(1e153 * s, 1e153),
                    ctrl: Point::new(1e153 * s + 1e-150, 1e153 + 1e-160),
                    to: Point::new(1e153 * s + 2e-150, 1e153),
                };
                let (t3, t4) = super::polish_curve_pair(&c3, &c4, 0.5, 0.5, 0.0);
                assert!((0.0..=1.0).contains(&t3) && (0.0..=1.0).contains(&t4));
            }
        }
    }
}
