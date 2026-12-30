//! Parametric 2D curve primitives and Green's theorem signed area.

mod arc;
mod area;
mod cubic;
mod line;
mod quadratic;
pub(in crate::geom) mod roots;

pub(in crate::geom) use self::arc::DoubleDoubleArc;
pub use self::{
    arc::{Arc, ArcFlags, SvgArc},
    area::SignedArea,
    cubic::CubicBezierSegment,
    line::{Line, LineSegment},
    quadratic::QuadraticBezierSegment,
};
use crate::geom::{SQRT_EPSILON, primitives::diff_of_products, traits::ParamCurve};

/// Polishes a candidate 2D curve-pair contact `(t1, t2)` minimizing `½ |c1(t1) - c2(t2)|²`
/// using scale-invariant Levenberg–Marquardt (`(JᵀJ + λ·diag(JᵀJ)) Δ = -JᵀF`).
///
/// - Uses the direct cancellation-free `J⁻¹F` step when `λ = 0` and `J` is well-conditioned
///   (preserving full quadratic Newton convergence at transverse crossings without `JᵀJ`
///   condition-number squaring).
/// - Smoothly switches to Marquardt-damped normal equations with exact cancellation-free
///   determinant `(j1 × j2)² + |j1|²|j2|² · λ(2 + λ)` whenever `det(J)` is near-singular
///   (tangencies, cusps, zero-velocity endpoints) or a step fails to decrease `|c1 - c2|²`.
/// - Strictly monotone in `|c1(t1) - c2(t2)|²`, overflow-safe across extreme coordinate scales.
pub(in crate::geom) fn polish_curve_pair<C1: ParamCurve, C2: ParamCurve>(
    c1: &C1,
    c2: &C2,
    mut t1: f64,
    mut t2: f64,
    err_stop: f64,
    clamp_unit: bool,
) -> (f64, f64) {
    const MAX_ITERS: usize = 16;
    const MAX_DAMP_RETRIES: usize = 8;
    const STEP_TOL: f64 = 4.0 * f64::EPSILON;
    const SINGULAR_CROSS_TOL: f64 = f64::EPSILON * SQRT_EPSILON;

    if clamp_unit {
        t1 = t1.clamp(0.0, 1.0);
        t2 = t2.clamp(0.0, 1.0);
    }

    let mut diff = c1.sample(t1) - c2.sample(t2);
    let mut err_sq = diff.square_length();
    let err_stop_sq = err_stop * err_stop;
    let mut lambda = 0.0_f64;

    for _ in 0..MAX_ITERS {
        if !err_sq.is_finite() || err_sq <= err_stop_sq {
            break;
        }

        let d1 = c1.derivative(t1);
        let d2 = c2.derivative(t2);
        let d_scale = d1.x.abs().max(d1.y.abs()).max(d2.x.abs()).max(d2.y.abs());
        if d_scale == 0.0 || !d_scale.is_finite() {
            break;
        }
        let inv_scale = 1.0 / d_scale;
        let j1 = d1 * inv_scale;
        let j2 = d2 * inv_scale;
        let f = diff * inv_scale;
        if !f.x.is_finite() || !f.y.is_finite() {
            break;
        }

        let a = j1.square_length();
        let c = j2.square_length();
        let b = -j1.dot(j2);
        let cross = j1.cross(j2);
        let g1 = -f.dot(j1);
        let g2 = f.dot(j2);
        let well_conditioned = cross.abs() > SINGULAR_CROSS_TOL * (a * c).sqrt();

        let mut accepted = false;
        let mut accepted_step = 0.0_f64;

        for _ in 0..MAX_DAMP_RETRIES {
            let (dt1, dt2) = if lambda == 0.0 && well_conditioned {
                // Direct `J⁻¹F` step avoids `JᵀJ` condition-number squaring at transverse hits.
                (-f.cross(j2) / cross, -f.cross(j1) / cross)
            } else {
                let eff_lam = lambda.max(1e-12);
                if a == 0.0 && c == 0.0 {
                    break;
                } else if a == 0.0 {
                    (0.0, g2 / (c * (1.0 + eff_lam)))
                } else if c == 0.0 {
                    (g1 / (a * (1.0 + eff_lam)), 0.0)
                } else {
                    let diag1 = a * (1.0 + eff_lam);
                    let diag2 = c * (1.0 + eff_lam);
                    let det_a = cross * cross + a * c * eff_lam * (2.0 + eff_lam);
                    if det_a == 0.0 || !det_a.is_finite() {
                        break;
                    }
                    (
                        diff_of_products(diag2, g1, b, g2) / det_a,
                        diff_of_products(diag1, g2, b, g1) / det_a,
                    )
                }
            };

            if !dt1.is_finite() || !dt2.is_finite() {
                lambda = if lambda == 0.0 { 1e-6 } else { lambda * 8.0 };
                continue;
            }

            let next_t1 = if clamp_unit {
                (t1 + dt1).clamp(0.0, 1.0)
            } else {
                t1 + dt1
            };
            let next_t2 = if clamp_unit {
                (t2 + dt2).clamp(0.0, 1.0)
            } else {
                t2 + dt2
            };
            let next_diff = c1.sample(next_t1) - c2.sample(next_t2);
            let next_err_sq = next_diff.square_length();

            if next_err_sq < err_sq {
                t1 = next_t1;
                t2 = next_t2;
                diff = next_diff;
                err_sq = next_err_sq;
                accepted = true;
                accepted_step = dt1.abs().max(dt2.abs());
                lambda = if lambda < 1e-12 { 0.0 } else { lambda * 0.25 };
                break;
            }

            lambda = if lambda == 0.0 { 1e-6 } else { lambda * 8.0 };
            if !lambda.is_finite() {
                break;
            }
        }

        if !accepted || accepted_step <= STEP_TOL {
            break;
        }
    }

    (t1, t2)
}

#[cfg(test)]
mod tests {
    use hegel::TestCase;

    use super::{CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc};
    use crate::geom::{
        primitives::{Box2D, Point, Transform},
        test_generators::{
            affine_transform, coord, cubic_bezier, line_segment, quadratic_bezier,
            similarity_transform, svg_arc,
        },
        traits::{BoundingBox, ParamCurve, Transformable},
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-50.0, -50.0), Point::new(50.0, 50.0));

    fn assert_param_curve_laws<C: ParamCurve + BoundingBox>(
        curve: &C,
        t: f64,
        split_a: f64,
        split_b: f64,
    ) {
        let bbox = curve.bounding_box();
        let size = bbox.width().max(bbox.height()).max(1.0);

        // 1. Reversal law: reversed().sample(t) == sample(1 - t)
        let rev = curve.reversed();
        assert!(
            (rev.sample(t) - curve.sample(1.0 - t)).length() <= 1e-9 * size,
            "reversal mismatch at t={t}"
        );

        // 2. Reparameterization law: split_range(a..b).sample(t) == sample(a + t*(b - a))
        let sub = curve.split_range(split_a..split_b);
        let mapped_t = split_a + t * (split_b - split_a);
        assert!(
            (sub.sample(t) - curve.sample(mapped_t)).length() <= 1e-8 * size,
            "split_range mismatch at t={t} in {split_a}..{split_b}"
        );

        // 2b. Split partition law: left.bbox ∪ right.bbox == curve.bbox
        let (left, right) = curve.split(split_a);
        assert!(
            (left.sample(1.0) - right.sample(0.0)).length() <= 1e-9 * size,
            "split discontinuity at s={split_a}"
        );
        let union_bbox = left.bounding_box().union(&right.bounding_box());
        assert!(
            (union_bbox.min - bbox.min).length() <= 1e-7 * size
                && (union_bbox.max - bbox.max).length() <= 1e-7 * size,
            "split bbox union mismatch: union={union_bbox:?}, orig={bbox:?}"
        );

        // 3. Central finite-difference derivative check
        let h = 1e-6;
        let t_mid = 0.05 + 0.9 * t;
        let fd = (curve.sample(t_mid + h) - curve.sample(t_mid - h)) / (2.0 * h);
        let deriv = curve.derivative(t_mid);
        let d_scale = deriv.length().max(size);
        assert!(
            (fd - deriv).length() <= 1e-4 * d_scale,
            "derivative mismatch at t={t_mid}: fd={fd:?}, deriv={deriv:?}"
        );

        // 4. Bounding box soundness & tightness
        const SAMPLES: usize = 200;
        let padded = bbox.inflate(1e-8 * size, 1e-8 * size);
        let mut s_min = curve.sample(0.0);
        let mut s_max = s_min;
        for i in 0..=SAMPLES {
            let p = curve.sample(i as f64 / SAMPLES as f64);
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
        assert_param_curve_laws(&line, t, a, b);
        assert_transform_commutes(&line, &xform, t);

        let quad: QuadraticBezierSegment = tc.draw(quadratic_bezier(BOUNDS));
        assert_param_curve_laws(&quad, t, a, b);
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
        assert_param_curve_laws(&cubic, t, a, b);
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

        let arc = tc.draw(svg_arc(BOUNDS)).to_arc();
        assert_param_curve_laws(&arc, t, a, b);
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

        for window in inflections.windows(2) {
            if let [t0, t1] = *window {
                assert!(
                    t0 < t1,
                    "inflections not strictly ascending: {inflections:?}"
                );
            }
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
        use crate::geom::test_generators::point_in;

        // Mix general cubics with explicitly planted non-symmetric loops where `B(t1) == B(t2)`.
        let (cubic, planted) = if tc.draw(hegel::generators::booleans()) {
            let t1 = tc.draw(coord(0.05, 0.70));
            let t2 = tc.draw(coord(t1 + 0.10, 0.95));
            let from = tc.draw(point_in(BOUNDS));
            let to = tc.draw(point_in(BOUNDS));
            let other = tc.draw(point_in(BOUNDS));
            let w0 = |t: f64| (1.0 - t).powi(3);
            let w1 = |t: f64| 3.0 * (1.0 - t).powi(2) * t;
            let w2 = |t: f64| 3.0 * (1.0 - t) * t.powi(2);
            let w3 = |t: f64| t.powi(3);
            let dw1 = w1(t2) - w1(t1);
            let dw2 = w2(t2) - w2(t1);
            let cbs = if dw2.abs() >= dw1.abs() {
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
            (cbs, Some((t1, t2)))
        } else {
            (tc.draw(cubic_bezier(BOUNDS)), None)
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

            // Reversal and affine invariance on well-conditioned transverse self-crossings
            // away from the `(0.0, 1.0)` teardrop boundary cutoff.
            let v1 = cubic.derivative(t1);
            let v2 = cubic.derivative(t2);
            let is_transverse = v1.cross(v2).abs() > 1e-4 * v1.length() * v2.length();
            let away_from_teardrop = !(t1 <= 1e-3 && t2 >= 1.0 - 1e-3);
            if is_transverse && away_from_teardrop {
                let rev = cubic.reversed().self_intersection();
                assert!(
                    matches!(rev, Some((rt1, rt2)) if (rt1 - (1.0 - t2)).abs() <= 1e-5 && (rt2 - (1.0 - t1)).abs() <= 1e-5),
                    "reversal mismatch: orig=({t1}, {t2}), rev={rev:?} for {cubic:?}"
                );

                let aff = tc.draw(affine_transform(3.0, 50.0));
                let bbox_size = cubic.bounding_box().size().length();
                let shift_scale = aff.m31.abs().max(aff.m32.abs()).max(1.0);
                // Only assert affine translation invariance when the cubic isn't absorbed into
                // translation ULP noise (e.g. a `1e-96` curve shifted by `+1.0`).
                if bbox_size >= 1e-4 * shift_scale {
                    let moved = cubic.transformed(&aff).self_intersection();
                    assert!(
                        matches!(moved, Some((mt1, mt2)) if (mt1 - t1).abs() <= 1e-5 && (mt2 - t2).abs() <= 1e-5),
                        "affine transform mismatch: orig=({t1}, {t2}), moved={moved:?} for {cubic:?}"
                    );
                }
            }
        } else {
            tc.event("self_intersection/none");
        }

        // Completeness on planted non-degenerate loops.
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
            if ext > 1e-3 && c_scale > 1e-4 * ext * ext {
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

        // 1. SvgArc -> Arc -> SvgArc roundtrip preserves geometry
        // (antipodal semicircles have O(sqrt(eps)) conditioning in sqrt(1 - lambda)).
        let arc = arc_svg.to_arc();
        let roundtrip = arc.to_svg_arc();
        let scale = arc_svg.bounding_box().size().length().max(1.0);
        assert!((roundtrip.to_arc().sample(t) - arc.sample(t)).length() <= 1e-5 * scale);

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
            (signed_rt.sample(t) - signed_arc.sample(t)).length() <= 1e-5 * scale,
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
        assert!(
            (lhs - rhs).length() <= 1e-5 * sim_scale,
            "similarity transform mismatch: lhs={lhs:?}, rhs={rhs:?}"
        );

        // 3. Under general affine transform (shears, reflections, non-uniform scale),
        // every transformed sample lies on the transformed ellipse (in its canonical unit-circle frame).
        let aff = tc.draw(affine_transform(3.0, 50.0));
        let aff_arc = arc_svg.transformed(&aff).to_arc();
        let to_unit = Transform::translation(-aff_arc.center.x, -aff_arc.center.y)
            .then_rotate(-aff_arc.x_rotation)
            .then_scale(1.0 / aff_arc.radii.x, 1.0 / aff_arc.radii.y);
        let mapped = aff.transform_point(arc_svg.to_arc().sample(t));
        let unit_pt = to_unit.transform_point(mapped);
        let radial_err = (unit_pt.to_vector().length() - 1.0).abs();
        assert!(
            radial_err <= 1e-5,
            "affine-transformed arc point not on transformed ellipse: radial_err={radial_err}"
        );
    }
}
