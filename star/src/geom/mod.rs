//! Self-contained 2D geometry primitives and curve algorithms (`f64`).
//!
//! # Layout
//! - [`primitives`]: `Point`, `Vector`, `Angle`, `Box2D`, and row-vector affine [`primitives::Transform`],
//!   with Kahan 2-FMA `diff_of_products` for cancellation-free 2×2 determinants.
//! - [`traits`]: [`traits::ParamCurve`], [`traits::BoundingBox`], [`traits::Transformable`].
//! - [`curves`]: `Line`, `LineSegment`, `QuadraticBezierSegment`, `CubicBezierSegment`, `Arc`, `SvgArc`,
//!   Green's theorem [`curves::SignedArea`], and polynomial root solvers.
//! - [`flatten`]: certified analytic polyline flattening and circular-arc flattening within a Hausdorff tolerance.
//! - [`intersect`]: exact parametric `(t, u)` intersections via Bézout resultant implicitization
//!   (Bézier–Bézier), degree-6/Weierstrass polynomial solving (arc–Bézier / arc–arc), and
//!   closed-form line intersections.

#![deny(clippy::allow_attributes, clippy::allow_attributes_without_reason)]
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::float_cmp_const,
    clippy::imprecise_flops,
    clippy::lossy_float_literal
)]

pub mod curves;
pub mod flatten;
pub mod intersect;
pub mod primitives;
#[cfg(test)]
pub(crate) mod test_generators;
pub mod traits;

/// Worst-case coordinate roundoff of a single curve evaluation (`4·ε`: de Casteljau `lerp`
/// Bézier sampling and 2-FMA rotated arc sampling), scaled by coordinate magnitude.
const SAMPLE_ROUNDOFF_EPSILON: f64 = 4.0 * f64::EPSILON;

/// Worst-case roundoff comparing two independently sampled points (`8·ε`, `2 × SAMPLE_ROUNDOFF_EPSILON`).
const PAIR_ROUNDOFF_EPSILON: f64 = 2.0 * SAMPLE_ROUNDOFF_EPSILON;

/// Worst-case roundoff of a 2×2 Kahan FMA cross product / determinant evaluated on differenced
/// endpoint or sampled vectors (`6·ε`), scaled by the product of vector lengths.
const CROSS_ROUNDOFF_EPSILON: f64 = 6.0 * f64::EPSILON;

/// Analytically derived fractional powers of machine epsilon (`ε = 2^-52`) for root-multiplicity
/// and iterative-polisher conditioning thresholds.
///
/// `ε^(1/4) = 2^-13 ≈ 1.22e-4`: quartic-multiplicity root perturbation scale (pre-polish
/// candidate parameter margin around `[0, 1]`).
const EPS_POW_1_4: f64 = 1.0 / (2_u32.pow(13) as f64);

/// `ε^(1/2) = 2^-26 ≈ 1.49e-8`: double-root / tangency parameter perturbation under `O(ε)` noise.
const SQRT_EPSILON: f64 = 1.0 / (2_u32.pow(26) as f64);

/// `ε^(2/3) ≈ 2^-35 ≈ 2.91e-11`: residual/tangency threshold at an extremum with `O(ε^(1/3))`
/// location error.
const EPS_POW_2_3: f64 = SQRT_EPSILON / (2_u32.pow(9) as f64);

/// `ε^(3/4) = 2^-39 ≈ 1.82e-12`: polisher convergence and degeneracy threshold for normalized
/// `O(1)` polynomial systems.
const EPS_POW_3_4: f64 = SQRT_EPSILON / (2_u32.pow(13) as f64);

/// Normal-range floor for squared vector lengths / length products (`2^-958`): keeps `len²` and
/// `O(ε) · len²` strictly above `f64::MIN_POSITIVE` with full 53-bit mantissa precision
/// (preventing subnormal precision loss on fast-path squared-norm arithmetic).
const NORMAL_SQUARE_FLOOR: f64 = f64::from_bits((1023 - 958) << 52);

#[cfg(test)]
mod tests {
    use hegel::TestCase;

    use crate::geom::{
        curves::SignedArea,
        flatten::{
            ArcOrLineSegment, Flatten, FlattenWithArcs, approx_max_deviation_with_ts,
            tests::max_polyline_deviation,
        },
        primitives::{Box2D, Point, Transform},
        test_generators::{
            coord, cubic_bezier, line_segment, open_cubic_bezier, quadratic_bezier, svg_arc,
        },
        traits::{BoundingBox, ParamCurve, Transformable},
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-30.0, -30.0), Point::new(30.0, 30.0));

    fn check_bbox_and_area_scaling<
        C: BoundingBox + SignedArea + Transformable + core::fmt::Debug,
    >(
        curve: &C,
        scale: f64,
        scale_tf: &Transform,
        rel_tol: f64,
    ) -> C {
        let scaled = curve.transformed(scale_tf);
        let b0 = curve.bounding_box();
        let bs = scaled.bounding_box();
        let coord_scale = b0
            .min
            .x
            .abs()
            .max(b0.min.y.abs())
            .max(b0.max.x.abs())
            .max(b0.max.y.abs())
            .max(1.0);
        let bbox_eps = rel_tol * scale * coord_scale;
        assert!(
            (bs.min.x - scale * b0.min.x).abs() <= bbox_eps
                && (bs.min.y - scale * b0.min.y).abs() <= bbox_eps
                && (bs.max.x - scale * b0.max.x).abs() <= bbox_eps
                && (bs.max.y - scale * b0.max.y).abs() <= bbox_eps,
            "bbox scaling mismatch at s={scale:e}: orig={b0:?}, scaled={bs:?} for {curve:?}"
        );

        let a0 = curve.signed_area();
        let a_s = scaled.signed_area();
        let area_scale_sq = scale * scale * coord_scale * coord_scale;
        if area_scale_sq.is_finite() && area_scale_sq >= f64::MIN_POSITIVE {
            let expected_a = scale * scale * a0;
            let area_scale = expected_a.abs().max(area_scale_sq);
            assert!(
                (a_s - expected_a).abs() <= (rel_tol * 10.0) * area_scale,
                "signed_area scaling mismatch at s={scale:e}: orig={a0:e}, scaled={a_s:e}, expected={expected_a:e} for {curve:?}"
            );
        }
        scaled
    }

    fn check_flatten_scaling<C: Flatten + ParamCurve + core::fmt::Debug>(
        orig: &C,
        scaled: &C,
        scale: f64,
        tol: f64,
    ) {
        let pts0 = Flatten::flattened(orig, tol);
        let mut pts_s = Vec::new();
        Flatten::flatten_into(scaled, scale * tol, &mut pts_s);
        let dev = max_polyline_deviation(scaled, &pts_s);
        assert!(
            dev <= scale * tol * (1.0 + 1e-5) + 1e-10 * scale,
            "flattened deviation {dev:e} > {:e} at s={scale:e} for {orig:?}",
            scale * tol
        );
        assert!(
            pts_s.len() <= pts0.len().saturating_mul(2) + 4
                && pts0.len() <= pts_s.len().saturating_mul(2) + 4,
            "flattened segment count drifted at s={scale:e}: orig={}, scaled={} for {orig:?}",
            pts0.len(),
            pts_s.len()
        );
    }

    fn check_arc_flatten_scaling<C: FlattenWithArcs + ParamCurve + core::fmt::Debug>(
        orig: &C,
        scaled: &C,
        from_s: Point,
        to_s: Point,
        scale: f64,
        tol: f64,
    ) {
        let mut segs0 = Vec::new();
        orig.flatten_into(tol, &mut segs0);
        let mut segs_s = Vec::new();
        scaled.flatten_into(scale * tol, &mut segs_s);
        assert!(
            !segs_s.is_empty(),
            "flattened_with_arcs returned empty at s={scale:e} for {orig:?}"
        );
        let seg_from = |seg: &ArcOrLineSegment| match seg {
            ArcOrLineSegment::Arc(a) => a.start(),
            ArcOrLineSegment::Line(l) => l.start(),
        };
        let seg_to = |seg: &ArcOrLineSegment| match seg {
            ArcOrLineSegment::Arc(a) => a.end(),
            ArcOrLineSegment::Line(l) => l.end(),
        };
        let eps = 1e-6 * scale * 30.0;
        let first = segs_s.first().unwrap();
        let last = segs_s.last().unwrap();
        assert!(
            (seg_from(first) - from_s).length() <= eps && (seg_to(last) - to_s).length() <= eps,
            "flattened_with_arcs endpoints drifted at s={scale:e} for {orig:?}"
        );
        for [a, b] in segs_s.array_windows::<2>() {
            assert!(
                (seg_to(a) - seg_from(b)).length() <= eps,
                "flattened_with_arcs discontinuity at s={scale:e} for {orig:?}"
            );
        }
        let dev = approx_max_deviation_with_ts(scaled, &segs_s, &[]);
        assert!(
            dev <= scale * tol * (1.0 + 1e-4) + 1e-9 * scale * 30.0,
            "flattened_with_arcs Hausdorff deviation {dev:e} > {:e} at s={scale:e} for {orig:?}",
            scale * tol
        );
        assert!(
            segs_s.len() <= segs0.len().saturating_mul(2) + 8
                && segs0.len() <= segs_s.len().saturating_mul(2) + 8,
            "flattened_with_arcs count drifted at s={scale:e}: orig={}, scaled={} for {orig:?}",
            segs0.len(),
            segs_s.len()
        );
    }

    #[hegel::test]
    fn curve_ops_are_scale_invariant(tc: TestCase) {
        use hegel::generators as gs;

        // Mix continuous decimal scales (`10^-6..10^6`) with exact power-of-2 scales spanning
        // `2^-600..2^600` (`~2.4e-181..4.1e180`), crossing `sqrt(f64::MAX) ≈ 1.3e154` and
        // `sqrt(f64::MIN_POSITIVE) ≈ 1.5e-154` without mantissa rounding.
        let (scale, exact_pow2) = match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
            0 => {
                let exp = tc.draw(coord(-6.0, 6.0));
                tc.event("scale/decimal_mid");
                (10.0_f64.powf(exp), false)
            }
            1 => {
                tc.event("scale/pow2_extreme_small");
                let k = tc.draw(gs::integers::<i32>().min_value(-600).max_value(-30));
                (2.0_f64.powi(k), true)
            }
            2 => {
                tc.event("scale/pow2_extreme_large");
                let k = tc.draw(gs::integers::<i32>().min_value(30).max_value(600));
                (2.0_f64.powi(k), true)
            }
            _ => {
                tc.event("scale/pow2_mid");
                let k = tc.draw(gs::integers::<i32>().min_value(-30).max_value(30));
                (2.0_f64.powi(k), true)
            }
        };
        let scale_tf = Transform::scale(scale, scale);
        let tol = tc.draw(coord(1e-3, 1.0));

        let line = tc.draw(line_segment(BOUNDS));
        let s_line = check_bbox_and_area_scaling(&line, scale, &scale_tf, 1e-8);
        check_flatten_scaling(&line, &s_line, scale, tol);

        let quad = tc.draw(quadratic_bezier(BOUNDS));
        let s_quad = check_bbox_and_area_scaling(&quad, scale, &scale_tf, 1e-8);
        check_flatten_scaling(&quad, &s_quad, scale, tol);
        if (quad.to - quad.from).length() >= 1e-2 {
            check_arc_flatten_scaling(&quad, &s_quad, s_quad.from, s_quad.to, scale, tol);
        }

        let cubic = tc.draw(cubic_bezier(BOUNDS));
        let s_cubic = check_bbox_and_area_scaling(&cubic, scale, &scale_tf, 1e-8);
        check_flatten_scaling(&cubic, &s_cubic, scale, tol);
        // Inflection parameters are scale-invariant (exact under bit-exact power-of-2 scaling;
        // preserved on non-degenerate simple inflections under decimal scaling).
        let inf0 = cubic.inflections();
        let inf_s = s_cubic.inflections();
        if exact_pow2 {
            assert_eq!(
                inf0.len(),
                inf_s.len(),
                "cubic inflections count drifted at pow2 s={scale:e}: orig={inf0:?}, scaled={inf_s:?} for {cubic:?}"
            );
            for (&t0, &ts) in inf0.iter().zip(&inf_s) {
                assert!(
                    (t0 - ts).abs() <= 1e-12,
                    "cubic inflection drifted at pow2 s={scale:e}: {t0} vs {ts} for {cubic:?}"
                );
            }
        } else {
            let d0 = cubic.ctrl1 - cubic.from;
            let d1 = cubic.ctrl2 - cubic.ctrl1;
            let d2 = cubic.to - cubic.ctrl2;
            let ext = d0.length().max(d1.length()).max(d2.length()).max(1e-12);
            let (c0, c1, c2) = (d0.cross(d1), d0.cross(d2), d1.cross(d2));
            let c_scale = c0.abs().max(c1.abs()).max(c2.abs());
            let disc = c1 * c1 - 4.0 * c0 * c2;
            if c_scale == 0.0 {
                assert!(
                    inf_s.is_empty(),
                    "collinear cubic fabricated inflections {inf_s:?} at decimal s={scale:e} for {cubic:?}"
                );
            } else if c_scale > 1e-6 * ext * ext && disc > 1e-6 * c_scale * c_scale {
                assert_eq!(
                    inf0.len(),
                    inf_s.len(),
                    "cubic inflections count drifted at decimal s={scale:e}: orig={inf0:?}, scaled={inf_s:?} for {cubic:?}"
                );
                for (&t0, &ts) in inf0.iter().zip(&inf_s) {
                    assert!(
                        (t0 - ts).abs() <= 1e-6,
                        "cubic inflection drifted at decimal s={scale:e}: {t0} vs {ts} for {cubic:?}"
                    );
                }
            }
        }

        let open_cubic = tc.draw(open_cubic_bezier(BOUNDS, 1e-2));
        let s_open_cubic = open_cubic.transformed(&scale_tf);
        check_arc_flatten_scaling(
            &open_cubic,
            &s_open_cubic,
            s_open_cubic.from,
            s_open_cubic.to,
            scale,
            tol,
        );

        let arc = tc.draw(svg_arc(BOUNDS));
        // SvgArc endpoint-to-center conversion has O(sqrt(eps)) conditioning at exact semicircles.
        let s_arc = check_bbox_and_area_scaling(&arc, scale, &scale_tf, 1e-5);
        check_flatten_scaling(&arc.to_arc(), &s_arc.to_arc(), scale, tol);
        check_arc_flatten_scaling(&arc, &s_arc, s_arc.from, s_arc.to, scale, tol);

        // Subnormal-chord SvgArc regime (`|from - to| ~ 2^-1022..2^-980` with normal large radii):
        // verifies `to_double_double_frame`, `bounding_box`, and `sample` stay finite and consistent
        // without `1 / scale` overflow.
        let sub_exp = tc.draw(gs::integers::<i32>().min_value(-1022).max_value(-980));
        let sub_dx = 2.0_f64.powi(sub_exp);
        let sub_arc = super::curves::SvgArc {
            from: super::primitives::point(sub_dx, arc.from.y),
            to: super::primitives::point(0.0, arc.from.y),
            radii: arc.radii * 1e4,
            x_rotation: arc.x_rotation,
            flags: arc.flags,
        };
        let sub_bb = sub_arc.bounding_box();
        let probe_t = tc.draw(coord(0.0, 1.0));
        let sub_pt = sub_arc.sample(probe_t);
        assert!(
            sub_bb.min.x.is_finite()
                && sub_bb.min.y.is_finite()
                && sub_bb.max.x.is_finite()
                && sub_bb.max.y.is_finite()
                && sub_pt.x.is_finite()
                && sub_pt.y.is_finite(),
            "subnormal-chord SvgArc produced non-finite bbox={sub_bb:?} or sample({probe_t})={sub_pt:?} for {sub_arc:?}"
        );
        let sub_scale = sub_bb
            .min
            .x
            .abs()
            .max(sub_bb.min.y.abs())
            .max(sub_bb.max.x.abs())
            .max(sub_bb.max.y.abs())
            .max(1.0);
        assert!(
            sub_bb
                .inflate(1e-6 * sub_scale, 1e-6 * sub_scale)
                .contains_inclusive(sub_pt),
            "subnormal-chord SvgArc sample({probe_t})={sub_pt:?} outside bbox {sub_bb:?} for {sub_arc:?}"
        );
    }

    #[test]
    fn adversarial_inputs_terminate_without_panicking() {
        use std::hint::black_box;

        use super::{
            curves::{
                Arc, ArcFlags, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc,
            },
            intersect::Intersections,
            primitives::{Angle, Vector, point, vector},
        };

        let bad_tols = [0.0, -1.0, -0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
        let valid_cubic = CubicBezierSegment {
            from: point(0.0, 0.0),
            ctrl1: point(1.0, 3.0),
            ctrl2: point(4.0, -2.0),
            to: point(5.0, 1.0),
        };
        let valid_quad = QuadraticBezierSegment {
            from: point(0.0, 0.0),
            ctrl: point(2.0, 4.0),
            to: point(5.0, 0.0),
        };
        let valid_svg_arc = SvgArc {
            from: point(0.0, 0.0),
            to: point(10.0, 0.0),
            radii: vector(8.0, 3.0),
            x_rotation: Angle::radians(0.4),
            flags: ArcFlags::default(),
        };
        let valid_arc = valid_svg_arc.to_arc();

        let assert_finite_pts = |pts: &[Point], end: Point| {
            assert!(!pts.is_empty() && pts.len() <= 8, "bad-tol pts={pts:?}");
            assert!(pts.iter().all(|p| p.x.is_finite() && p.y.is_finite()));
            assert_eq!(pts.last().copied(), Some(end));
        };
        let assert_finite_segs = |segs: &[ArcOrLineSegment]| {
            assert!(segs.len() <= 8, "bad-tol segs={segs:?}");
            for s in segs {
                match s {
                    ArcOrLineSegment::Arc(a) => {
                        assert!(
                            a.from.x.is_finite() && a.to.x.is_finite() && a.radii.x.is_finite()
                        );
                    }
                    ArcOrLineSegment::Line(l) => {
                        assert!(l.from.x.is_finite() && l.to.x.is_finite());
                    }
                }
            }
        };
        for tol in bad_tols {
            assert_finite_pts(&Flatten::flattened(&valid_quad, tol), valid_quad.end());
            assert_finite_pts(&Flatten::flattened(&valid_cubic, tol), valid_cubic.end());
            assert_finite_pts(&Flatten::flattened(&valid_arc, tol), valid_arc.end());
            assert_finite_pts(
                &Flatten::flattened(&valid_svg_arc, tol),
                valid_svg_arc.end(),
            );
            assert_finite_segs(&FlattenWithArcs::flattened(&valid_quad, tol));
            assert_finite_segs(&FlattenWithArcs::flattened(&valid_cubic, tol));
            assert_finite_segs(&FlattenWithArcs::flattened(&valid_arc, tol));
            assert_finite_segs(&FlattenWithArcs::flattened(&valid_svg_arc, tol));
        }

        // Non-positive tolerance on a `>= π` full-turn `Arc` falls back cleanly without splitting.
        let full_arc = Arc {
            sweep_angle: Angle::radians(core::f64::consts::TAU),
            ..valid_arc
        };
        assert_finite_segs(&FlattenWithArcs::flattened(&full_arc, 0.0));
        let semi_arc = Arc {
            sweep_angle: Angle::radians(core::f64::consts::PI),
            ..valid_arc
        };
        assert_finite_segs(&FlattenWithArcs::flattened(&semi_arc, -1.0));

        // Sub-ULP tolerances on huge coordinates must terminate cleanly without exploding.
        let huge_quad = valid_quad.transformed(&Transform::scale(1e12, 1e12));
        let huge_cubic = valid_cubic.transformed(&Transform::scale(1e12, 1e12));
        let huge_arc = valid_svg_arc.transformed(&Transform::scale(1e12, 1e12));
        assert!(Flatten::flattened(&huge_quad, 1e-6).len() < 50_000);
        assert!(Flatten::flattened(&huge_cubic, 1e-6).len() < 50_000);
        assert!(Flatten::flattened(&huge_arc, 1e-6).len() < 50_000);
        assert!(FlattenWithArcs::flattened(&huge_quad, 1e-6).len() < 50_000);
        assert!(FlattenWithArcs::flattened(&huge_cubic, 1e-6).len() < 50_000);
        assert!(FlattenWithArcs::flattened(&huge_arc, 1e-6).len() < 50_000);

        // Non-finite coordinates across all public operations.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let p_bad = point(bad, 1.0);
            let line = LineSegment {
                from: p_bad,
                to: point(1.0, 2.0),
            };
            let quad = QuadraticBezierSegment {
                from: p_bad,
                ctrl: point(1.0, 2.0),
                to: point(3.0, 0.0),
            };
            let cubic = CubicBezierSegment {
                from: p_bad,
                ctrl1: point(1.0, 2.0),
                ctrl2: point(2.0, -1.0),
                to: point(3.0, 0.0),
            };
            let svg_arc = SvgArc {
                from: p_bad,
                to: point(3.0, 0.0),
                radii: Vector::splat(bad),
                x_rotation: Angle::radians(bad),
                flags: ArcFlags::default(),
            };
            let arc = Arc {
                center: p_bad,
                radii: vector(bad, 2.0),
                start_angle: Angle::radians(bad),
                sweep_angle: Angle::radians(bad),
                x_rotation: Angle::radians(bad),
            };

            assert!(Flatten::flattened(&quad, 0.01).len() <= 4);
            assert!(Flatten::flattened(&cubic, 0.01).len() <= 4);
            assert!(Flatten::flattened(&arc, 0.01).len() <= 4);
            assert!(Flatten::flattened(&svg_arc, 0.01).len() <= 4);
            assert_eq!(FlattenWithArcs::flattened(&quad, 0.01), Vec::new());
            assert_eq!(FlattenWithArcs::flattened(&cubic, 0.01), Vec::new());
            assert_eq!(FlattenWithArcs::flattened(&arc, 0.01), Vec::new());
            assert_eq!(FlattenWithArcs::flattened(&svg_arc, 0.01), Vec::new());

            let _ = black_box(line.bounding_box());
            let _ = black_box(quad.bounding_box());
            let _ = black_box(cubic.bounding_box());
            assert!(cubic.inflections().is_empty());
            assert!(cubic.self_intersection().is_none());
            let _ = black_box(svg_arc.bounding_box());
            let _ = black_box(line.signed_area());
            let _ = black_box(quad.signed_area());
            let _ = black_box(cubic.signed_area());
            let _ = black_box(svg_arc.signed_area());
            let _ = black_box(svg_arc.to_arc());

            assert!(line.intersections(&line).is_empty());
            assert!(quad.intersections(&quad).is_empty());
            assert!(cubic.intersections(&cubic).is_empty());
            assert!(cubic.intersections(&line).is_empty());
            assert!(svg_arc.intersections(&svg_arc).is_empty());
            assert!(svg_arc.intersections(&cubic).is_empty());
            assert!(svg_arc.intersections(&line).is_empty());

            let tf = Transform::new(bad, 0.0, 0.0, 1.0, 0.0, 0.0);
            assert!(tf.inverse().is_none());
        }

        // Extreme-magnitude finite overflow/underflow regimes across `SvgArc`, `Transform`, and flattening.
        let overflow_arc = SvgArc {
            from: point(0.0, 0.0),
            to: point(1e308, 1e308),
            radii: vector(1e250, 1.0),
            x_rotation: Angle::zero(),
            flags: ArcFlags::default(),
        };
        assert_eq!(overflow_arc.to_arc().radii, Vector::zero());
        assert_eq!(
            FlattenWithArcs::flattened(&overflow_arc, 0.01),
            vec![ArcOrLineSegment::Line(overflow_arc.baseline())]
        );
        let tiny_tf = Transform::scale(1e-310, 1e-310);
        assert!(tiny_tf.inverse().is_none());
        let sub_arc = valid_svg_arc.transformed(&tiny_tf);
        assert!(sub_arc.radii.x.is_finite() && sub_arc.radii.y.is_finite());
        let huge_tf = Transform::scale(1e200, 1e200);
        let huge_inv = huge_tf
            .inverse()
            .expect("extreme power-of-two rescaled inverse must succeed");
        assert!((huge_inv.m11 - 1e-200).abs() <= 1e-215 && (huge_inv.m22 - 1e-200).abs() <= 1e-215);
        // Singular at overflow scale (`det` would overflow before rescaling, still singular after).
        assert!(
            Transform::new(1e200, 1e200, 1e200, 1e200, 0.0, 0.0)
                .inverse()
                .is_none()
        );
        // Finite `det = 1e-200` and `inv_det = 1e200` whose inverted translation overflows `f64::MAX`.
        let pan_overflow_tf = Transform::new(1e-100, 0.0, 0.0, 1e-100, 1e250, 0.0);
        assert!(pan_overflow_tf.inverse().is_none());
        // Finite `-1e308..+1e308` overflow-extent curves and subnormal `1e-160` cubic.
        let ext_quad = QuadraticBezierSegment {
            from: point(-1e308, -1e308),
            ctrl: point(1e308, 1e308),
            to: point(1e308, -1e308),
        };
        assert_eq!(FlattenWithArcs::flattened(&ext_quad, 1.0), Vec::new());
        let ext_cubic = CubicBezierSegment {
            from: point(-1e308, -1e308),
            ctrl1: point(1e308, 1e308),
            ctrl2: point(-1e308, 1e308),
            to: point(1e308, -1e308),
        };
        assert_eq!(FlattenWithArcs::flattened(&ext_cubic, 1.0), Vec::new());
        let ext_arc_oob = Arc {
            center: point(1e308, 0.0),
            radii: vector(1e308, 1e307),
            start_angle: Angle::zero(),
            sweep_angle: Angle::radians(1.0),
            x_rotation: Angle::zero(),
        };
        assert_eq!(FlattenWithArcs::flattened(&ext_arc_oob, 1.0), Vec::new());
        let ext_arc_chord = Arc {
            center: point(0.0, 0.0),
            radii: vector(1e308, 1e307),
            start_angle: Angle::radians(-1.2),
            sweep_angle: Angle::radians(2.4),
            x_rotation: Angle::zero(),
        };
        let ext_arc_segs = FlattenWithArcs::flattened(&ext_arc_chord, 1e306);
        assert!(ext_arc_segs.len() < 10_000);
        assert!(ext_arc_segs.iter().all(|s| match s {
            ArcOrLineSegment::Arc(a) =>
                a.from.x.is_finite() && a.to.x.is_finite() && a.radii.x.is_finite(),
            ArcOrLineSegment::Line(l) => l.from.x.is_finite() && l.to.x.is_finite(),
        }));
        let subnormal_cubic = valid_cubic.transformed(&Transform::scale(1e-160, 1e-160));
        assert!(subnormal_cubic.self_intersection().is_none());
    }
}
