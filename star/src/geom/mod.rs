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

#[cfg(test)]
mod tests {
    use hegel::TestCase;

    use crate::geom::{
        curves::SignedArea,
        flatten::{ArcOrLineSegment, Flatten, FlattenWithArcs, tests::max_polyline_deviation},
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
        let expected_a = scale * scale * a0;
        let area_scale = expected_a
            .abs()
            .max(scale * scale * coord_scale * coord_scale);
        assert!(
            (a_s - expected_a).abs() <= (rel_tol * 10.0) * area_scale,
            "signed_area scaling mismatch at s={scale:e}: orig={a0:e}, scaled={a_s:e}, expected={expected_a:e} for {curve:?}"
        );
        scaled
    }

    fn check_flatten_scaling<C: Flatten + ParamCurve + core::fmt::Debug>(
        orig: &C,
        scaled: &C,
        scale: f64,
        tol: f64,
    ) {
        let pts0 = Flatten::flattened(orig, tol);
        let pts_s = Flatten::flattened(scaled, scale * tol);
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

    fn check_arc_flatten_scaling<C: FlattenWithArcs + core::fmt::Debug>(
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
            ArcOrLineSegment::Arc(a) => a.from,
            ArcOrLineSegment::Line(l) => l.from,
        };
        let seg_to = |seg: &ArcOrLineSegment| match seg {
            ArcOrLineSegment::Arc(a) => a.to,
            ArcOrLineSegment::Line(l) => l.to,
        };
        let eps = 1e-6 * scale * 30.0;
        let first = segs_s.first().unwrap();
        let last = segs_s.last().unwrap();
        assert!(
            (seg_from(first) - from_s).length() <= eps && (seg_to(last) - to_s).length() <= eps,
            "flattened_with_arcs endpoints drifted at s={scale:e} for {orig:?}"
        );
        for w in segs_s.windows(2) {
            if let [a, b] = w {
                assert!(
                    (seg_to(a) - seg_from(b)).length() <= eps,
                    "flattened_with_arcs discontinuity at s={scale:e} for {orig:?}"
                );
            }
        }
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
        let exp = tc.draw(coord(-6.0, 6.0));
        let scale = 10.0_f64.powf(exp);
        if exp < -2.0 {
            tc.event("scale/micro");
        } else if exp > 2.0 {
            tc.event("scale/macro");
        } else {
            tc.event("scale/unit");
        }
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

        for tol in bad_tols {
            let _ = black_box(Flatten::flattened(&valid_quad, tol));
            let _ = black_box(Flatten::flattened(&valid_cubic, tol));
            let _ = black_box(Flatten::flattened(&valid_arc, tol));
            let _ = black_box(Flatten::flattened(&valid_svg_arc, tol));
            let _ = black_box(FlattenWithArcs::flattened(&valid_quad, tol));
            let _ = black_box(FlattenWithArcs::flattened(&valid_cubic, tol));
            let _ = black_box(FlattenWithArcs::flattened(&valid_arc, tol));
            let _ = black_box(FlattenWithArcs::flattened(&valid_svg_arc, tol));
        }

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

            let _ = black_box(Flatten::flattened(&quad, 0.01));
            let _ = black_box(Flatten::flattened(&cubic, 0.01));
            let _ = black_box(Flatten::flattened(&arc, 0.01));
            let _ = black_box(Flatten::flattened(&svg_arc, 0.01));
            let _ = black_box(FlattenWithArcs::flattened(&quad, 0.01));
            let _ = black_box(FlattenWithArcs::flattened(&cubic, 0.01));
            let _ = black_box(FlattenWithArcs::flattened(&arc, 0.01));
            let _ = black_box(FlattenWithArcs::flattened(&svg_arc, 0.01));

            let _ = black_box(line.bounding_box());
            let _ = black_box(quad.bounding_box());
            let _ = black_box(cubic.bounding_box());
            let _ = black_box(cubic.inflections());
            let _ = black_box(cubic.self_intersection());
            let _ = black_box(svg_arc.bounding_box());
            let _ = black_box(line.signed_area());
            let _ = black_box(quad.signed_area());
            let _ = black_box(cubic.signed_area());
            let _ = black_box(svg_arc.signed_area());
            let _ = black_box(svg_arc.to_arc());

            let _ = black_box(line.intersections(&line));
            let _ = black_box(quad.intersections(&quad));
            let _ = black_box(cubic.intersections(&cubic));
            let _ = black_box(cubic.intersections(&line));
            let _ = black_box(svg_arc.intersections(&svg_arc));
            let _ = black_box(svg_arc.intersections(&cubic));
            let _ = black_box(svg_arc.intersections(&line));

            let tf = Transform::new(bad, 0.0, 0.0, 1.0, 0.0, 0.0);
            assert!(tf.inverse().is_none());
        }
    }
}
