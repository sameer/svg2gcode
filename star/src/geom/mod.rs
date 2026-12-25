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

/// Flop-count roundoff bound for ~16 `f64` operations (Higham's `γ_n ≈ n·ε`).
const EVAL_ROUNDOFF_EPSILON: f64 = 16.0 * f64::EPSILON;

/// Flop-count roundoff bound for degree-≤ 9 polynomial / 3×3 determinant evaluation (`64·ε`).
const POLY_ROUNDOFF_EPSILON: f64 = 64.0 * f64::EPSILON;

/// Analytically derived fractional powers of machine epsilon (`ε = 2^-52`) for root-multiplicity
/// and Newton conditioning thresholds.
///
/// `ε^(1/4) = 2^-13 ≈ 1.22e-4`: quartic-multiplicity root perturbation scale (pre-Newton
/// candidate parameter margin around `[0, 1]`).
const EPSILON_QUARTER: f64 = 1.0 / (2_u32.pow(13) as f64);

/// `ε^(1/2) = 2^-26 ≈ 1.49e-8`: double-root / tangency parameter perturbation under `O(ε)` noise.
const SQRT_EPSILON: f64 = 1.0 / (2_u32.pow(26) as f64);

/// `ε^(2/3) ≈ 2^-35 ≈ 2.91e-11`: residual/tangency threshold at an extremum with `O(ε^(1/3))`
/// location error.
const EPSILON_TWO_THIRDS: f64 = SQRT_EPSILON / (2_u32.pow(9) as f64);

/// `ε^(3/4) = 2^-39 ≈ 1.82e-12`: Newton convergence and degeneracy threshold for normalized
/// `O(1)` polynomial systems.
const EPSILON_THREE_QUARTERS: f64 = SQRT_EPSILON / (2_u32.pow(13) as f64);

#[cfg(test)]
mod scale_invariance_tests {
    use hegel::TestCase;

    use crate::geom::{
        curves::{LineSegment, SignedArea},
        flatten::{ArcOrLineSegment, Flatten, FlattenWithArcs},
        primitives::{Box2D, Point, Transform},
        test_generators::{
            coord, cubic_bezier, line_segment, open_cubic_bezier, quadratic_bezier, svg_arc,
        },
        traits::{BoundingBox, ParamCurve, Transformable},
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-30.0, -30.0), Point::new(30.0, 30.0));

    fn max_polyline_deviation(curve: &impl ParamCurve, pts: &[Point]) -> f64 {
        const SAMPLES: usize = 64;
        let from = curve.sample(0.0);
        let mut max_dist = 0.0_f64;
        for step in 0..=SAMPLES {
            let t = step as f64 / SAMPLES as f64;
            let p = curve.sample(t);
            let mut prev = from;
            let mut min_dist = f64::INFINITY;
            for &next in pts {
                let seg = LineSegment {
                    from: prev,
                    to: next,
                };
                min_dist = min_dist.min((seg.closest_point(p) - p).length());
                prev = next;
            }
            max_dist = max_dist.max(min_dist);
        }
        max_dist
    }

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
}
