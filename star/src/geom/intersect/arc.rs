//! Elliptical and circular arc intersections with lines, Béziers, and arcs.

use core::f64::consts::TAU;

use smallvec::{SmallVec, smallvec};

use super::{Intersections, PARAM_EPSILON, ROUNDOFF_EPSILON};
use crate::geom::{
    curves::{
        Arc, CubicBezierSegment, LineSegment, SvgArc,
        roots::{bernstein_mul, solve_bernstein_on_unit_interval, solve_quartic},
    },
    primitives::{Angle, Point, Transform, vector},
    traits::{ParamCurve, Transformable},
};

/// Tolerance to snap angle offsets near `2π` back to zero.
const ANGLE_SNAP_EPSILON: Angle = Angle {
    radians: ROUNDOFF_EPSILON,
};

/// Maximum number of iterations for Newton's method solvers.
const NEWTON_MAX_ITERATIONS: usize = 16;

/// Convergence tolerance for Newton's method solvers.
const NEWTON_EPSILON: f64 = 1e-12;

/// Coordinate transformation mapping world space into the canonical unit-circle space
/// of an ellipse, coupled with the angular bounds of the arc.
struct CanonicalArcTransform {
    to_canonical: Transform,
    start_angle: Angle,
    sweep_angle: Angle,
}

impl CanonicalArcTransform {
    fn new_arc_to_unit(arc: &Arc) -> Self {
        Self {
            to_canonical: Transform::identity()
                .then_translate(-arc.center.to_vector())
                .then_rotate(-arc.x_rotation)
                .then_scale(1.0 / arc.radii.x.abs(), 1.0 / arc.radii.y.abs()),
            start_angle: arc.start_angle,
            sweep_angle: arc.sweep_angle,
        }
    }

    /// Converts a canonical-space point into a t-parameterized equivalent on the arc.
    /// Returns `None` if it does not lie on the arc.
    fn canonical_point_to_arc_t(&self, canonical_point: Point) -> Option<f64> {
        let total_sweep = Angle::radians(self.sweep_angle.radians.abs());
        let point_angle = Angle::radians(canonical_point.y.atan2(canonical_point.x));

        // Measure the angular offset from start_angle in the direction of sweep:
        let angular_offset = if self.sweep_angle.radians.is_sign_positive() {
            point_angle - self.start_angle
        } else {
            self.start_angle - point_angle
        }
        .positive();

        // Snap angular offset near 2PI back to 0 if the value was really close to 0 (i.e. -1E-10)
        let angular_offset = if angular_offset > Angle::two_pi() - ANGLE_SNAP_EPSILON {
            Angle::zero()
        } else {
            angular_offset
        };

        if angular_offset <= total_sweep + ANGLE_SNAP_EPSILON {
            Some((angular_offset / total_sweep).clamp(0.0, 1.0))
        } else {
            None
        }
    }

    /// Converts a world-space point into a t-parameterized equivalent on the arc.
    /// Returns `None` if it does not lie on the arc.
    fn world_point_to_arc_t(&self, pt: Point) -> Option<f64> {
        let canonical_point = self.to_canonical.transform_point(pt);
        self.canonical_point_to_arc_t(canonical_point)
    }

    /// Finds the t-parameterized intersections of the given world-space line segment
    /// with the arc if any, returning pairs `(t_arc, u_segment)`.
    fn world_line_intersections_t(&self, segment: &LineSegment) -> SmallVec<[(f64, f64); 2]> {
        let canonical_segment = segment.transformed(&self.to_canonical);
        Self::intersect_canonical_line(&canonical_segment)
            .into_iter()
            .filter_map(|u| {
                let canonical_point = canonical_segment.sample(u);
                self.canonical_point_to_arc_t(canonical_point)
                    .map(|t| (t, u))
            })
            .collect()
    }

    /// Find intersections of the unit circle with a line segment in canonical space.
    /// Returns the parameter values `u` along the line segment where intersections occur.
    ///
    /// Does not calculate arc t-values.
    fn intersect_canonical_line(canonical_seg: &LineSegment) -> SmallVec<[f64; 2]> {
        let line_start = canonical_seg.from;
        let line_dir = canonical_seg.to_vector();
        let seg_len_sq = canonical_seg.square_length();
        if seg_len_sq == 0.0 {
            return smallvec![];
        }

        // calculate u: the parameterized value where the line through from and to is closest to the origin
        //
        // Helpful math:
        // F = from, T = to, O = origin, M = closest point to the origin
        // |FM| = u * |FT|                  Closest point is "u" far along the line
        // |FT||FO| cos(theta) = FT . FO    Angle between line and start to origin is theta
        // |FM| / |FO| = cos(theta)         FMO is a right triangle
        //
        // |FT||FO| * |FM|/|FO| = FT . FO
        // |FT|*|FM| = FT . FO
        // |FT||FT|*u = FT . FO
        // u = (FT . FO) / (|FT|)^2
        let u_closest = {
            let to_origin = Point::zero() - line_start;
            to_origin.dot(line_dir) / seg_len_sq
        };
        let closest_pt = canonical_seg.sample(u_closest);

        let closest_point_dist_sq = (closest_pt - Point::zero()).square_length();
        // Unit circle is x^2 + y^2 = 1
        // If |MO| > 1, it cannot intersect with the unit circle
        if closest_point_dist_sq > 1.0 + ROUNDOFF_EPSILON {
            return smallvec![];
        }

        // M lies on or within the unit circle. Draw a chord through M along the line
        //
        // Helpful math:
        // O = origin, M = closest point to the origin, R = one of the two chord points on the circle
        // |MO|^2 + |MR|^2 = 1^2
        // |MR| = +/- sqrt(1 - |MO|^2)
        // |MR| = delta_u_chord * |FT|
        // delta_u_chord = |MR| / |FT| = +/- sqrt(1 - |MO|^2) / |FT|
        //
        // Now we know the u-parameterized distance from M to the chord points, which become:
        // u +/- delta_u_chord
        let half_chord_len = (1.0 - closest_point_dist_sq).max(0.0).sqrt();
        let half_chord_delta_u = half_chord_len / seg_len_sq.sqrt();

        let u_line_intersections: SmallVec<[f64; 2]> = if half_chord_len < ROUNDOFF_EPSILON {
            // No chord, line is tangent
            smallvec![u_closest]
        } else {
            // Line is secant
            smallvec![
                u_closest - half_chord_delta_u,
                u_closest + half_chord_delta_u
            ]
        };

        u_line_intersections
            .into_iter()
            // We parameterized by u on the line segment FT, filter out
            // intersections on the line but not in the segment.
            .filter(|&u| (-ROUNDOFF_EPSILON..=1.0 + ROUNDOFF_EPSILON).contains(&u))
            .map(|u| u.clamp(0.0, 1.0))
            .collect()
    }

    /// Given a good initial approximation `u` of a Bézier's intersection with the unit circle,
    /// refines the approximation to an actual intersection.
    fn refine_bezier_intersection(&self, cbs: &CubicBezierSegment, mut u: f64) -> f64 {
        // Given some parameterized `u` on the cubic bezier segment that is close to the arc,
        // we want to move it to be exactly intersecting with the arc.
        //
        // In canonical space, we can treat the arc as a unit circle.
        // Let b(u) be a function that returns the coordinates in canonical space.
        // Let b'(u) be a function that returns the bezier derivative vector in canonical space.
        //
        // The unit circle is x^2 + y^2 = 1.
        // Treating coordinates like vectors, this is |v|^2 = 1.
        //
        // We want the coordinate to lie on the unit circle in canonical space, which can be
        // formulated as a Newton's method approximation.
        // Newton's method finds roots so we want |v|^2 - 1 = 0.
        // Substituting our bezier function, we get a root finding problem:
        // f(u) = |b(u)|^2 - 1
        // The derivative of the magnitude of a vector:
        // |b(u)|' = (b(u) . b'(u)) / |b(u)|
        //
        // The derivative of the squared magnitude by chain + power rules:
        // (|b(u)|^2)' = 2 |b(u)| * |b(u)|'
        //             = 2 |b(u)| * ((b(u) . b'(u)) / |b(u)|)
        //             = 2 (b(u) . b'(u))
        //
        // So we repeatedly calculate
        // u_{n+1} = u_n - (|b(u)|^2 - 1) / (2 (b(u) . b'(u)))
        for _ in 0..NEWTON_MAX_ITERATIONS {
            let point = self.to_canonical.transform_point(cbs.sample(u));
            let derivative = self.to_canonical.transform_vector(cbs.derivative(u));

            let f_u = point.to_vector().square_length() - 1.0;
            let f_u_deriv = 2.0 * point.to_vector().dot(derivative);

            if f_u.abs() < NEWTON_EPSILON || f_u_deriv.abs() < NEWTON_EPSILON {
                break;
            }

            let step = f_u / f_u_deriv;
            u = (u - step).clamp(0.0, 1.0);
            if step.abs() < NEWTON_EPSILON {
                break;
            }
        }
        u
    }
}

impl Intersections<LineSegment> for SvgArc {
    fn intersections(&self, line_seg: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        let arc = self.to_arc();
        let to_canonical = CanonicalArcTransform::new_arc_to_unit(&arc);
        to_canonical
            .world_line_intersections_t(line_seg)
            .into_iter()
            .collect()
    }
}

impl Intersections<CubicBezierSegment> for SvgArc {
    fn intersections(&self, cbs: &CubicBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        let arc = self.to_arc();
        let to_canonical = CanonicalArcTransform::new_arc_to_unit(&arc);
        let b = cbs.transformed(&to_canonical.to_canonical);

        // Express |b(u)|^2 - 1 = b_x(u)^2 + b_y(u)^2 - 1 directly in degree-6 Bernstein basis
        // to avoid power-basis cancellation on large-extent or high-aspect-ratio Béziers.
        let bx = [b.from.x, b.ctrl1.x, b.ctrl2.x, b.to.x];
        let by = [b.from.y, b.ctrl1.y, b.ctrl2.y, b.to.y];
        let bx2 = bernstein_mul(&bx, &bx);
        let by2 = bernstein_mul(&by, &by);
        let coeffs: SmallVec<[f64; 7]> = bx2
            .iter()
            .zip(&by2)
            .map(|(&x2, &y2)| x2 + y2 - 1.0)
            .collect();

        let mut results: SmallVec<[(f64, f64); 3]> = SmallVec::new();
        for u_seed in solve_bernstein_on_unit_interval(&coeffs) {
            let u = to_canonical.refine_bezier_intersection(cbs, u_seed);
            let canon_pt = b.sample(u);
            if let Some(t_arc) = to_canonical.canonical_point_to_arc_t(canon_pt) {
                let (sin_a, cos_a) =
                    (arc.start_angle.radians + t_arc * arc.sweep_angle.radians).sin_cos();
                let canon_arc_pt = Point::new(cos_a, sin_a);
                if (canon_pt - canon_arc_pt).square_length() <= PARAM_EPSILON * PARAM_EPSILON
                    && !results.iter().any(|&(existing_t, existing_u)| {
                        (existing_t - t_arc).abs() < PARAM_EPSILON
                            && (existing_u - u).abs() < PARAM_EPSILON
                    })
                {
                    results.push((t_arc, u));
                }
            }
        }

        results
    }
}

/// Finds the parameterized intersections of two world-space circular arcs.
fn intersect_circles(circle1: &Arc, circle2: &Arc) -> SmallVec<[(f64, f64); 3]> {
    // Helpful math:
    // Consider two circles that intersect at points A, B.
    // The line AB is a chord of both circles with midpoint M.
    //
    // C1 = center of circle 1, C2 = center of circle 2
    // r1 = radius of circle 1, r2 = radius of circle 2
    // A = chord endpoint, M = chord midpoint
    //
    // A rhombus is formed by connecting C1AC2B,
    // but we focus on the triangle C1AC2 formed by drawing the
    // segment C1C2 perpendicular to the chord.
    //
    // The triangle C1AM has side lengths:
    // |C1A| = r1, |AM| = f, |MC1| = d
    // The triangle AC2M has side lengths:
    // |AC2| = r2, |C2M| = l - d, |MA| = f
    //
    // r1^2 = d^2 + f^2
    // f^2 = r1^2 - d^2
    //
    // r2^2 = (l - d)^2 + f^2
    // r2^2 = (l - d)^2 + r1^2 - d^2
    // r2^2 - r1^2 = (l - d)^2 - d^2
    // r2^2 - r1^2 = l^2 - 2dl + d^2 - d^2
    // r2^2 - r1^2 = l^2 - 2dl
    // 2dl = l^2 + r1^2 - r2^2
    // d = (l^2 + r1^2 - r2^2) / 2l
    //
    // |C1M| = d and M lies along C1C2.
    // So we can take the unit vector for C1C2 and scale it by
    // d to get the coordinates of M.
    // M = C1 + d * C1C2/|C1C2|
    //
    // Now we know d, we can find the coordinates of A and B.
    // |AM| = f
    // f^2 = r1^2 - d^2
    // f = sqrt(r1^2 - d^2)
    // |AM| = sqrt(r1^2 - d^2)
    // and since it's a rhombus, |BM| = sqrt(r1^2 - d^2)
    //
    // A = M + f * perpendicular(C1C2/|C1C2|)
    // B = M - f * perpendicular(C1C2/|C1C2|)
    let center1 = circle1.center;
    let center2 = circle2.center;
    let r1 = circle1.radii.x.abs();
    let r2 = circle2.radii.x.abs();

    // C1C2
    let baseline = center2 - center1;
    // |C1C2|^2
    let center_dist_sq = baseline.square_length();
    let r_scale = r1.max(r2);
    if center_dist_sq <= ROUNDOFF_EPSILON * r_scale * r_scale {
        // Circles are concentric or identical
        return smallvec![];
    }

    let r1_sq = r1.powi(2);
    let r2_sq = r2.powi(2);
    let center_dist = center_dist_sq.sqrt();

    // Use `4.5e4 * ε ≈ 1e-11` for tangency margin (matching `solve_quartic`), since
    // near-semicircle `SvgArc::to_arc()` center reconstruction has O(sqrt(eps)) drift.
    let tangent_margin = 4.5e4 * f64::EPSILON * (r1 + r2);
    if
    // |C1C2| = r1 + r2 when externally tangent
    // |C1C2| < r1 + r2 maybe secant
    // |C1C2| > r1 + r2 when externally disjoint
    center_dist - r1 - r2 > tangent_margin
        // if r1 >= r2
        //  |C1C2| = r1 - r2 when internally tangent
        //  |C1C2| < r1 - r2 when internally disjoint
        //  |C1C2| > r1 - r2 maybe secant
        // if r1 < r2
        //  |C1C2| = r2 - r1 ""
        //  |C1C2| < r2 - r1 ""
        //  |C1C2| > r2 - r1 ""
        || center_dist - (r1 - r2).abs() < -tangent_margin
    {
        return smallvec![];
    }

    // d
    let chord_midpoint_dist_from_c1 = (center_dist_sq + r1_sq - r2_sq) / (2.0 * center_dist);
    // f^2 = r1^2 - d^2 = (r1 - d)(r1 + d) (factored to avoid cancellation near tangency)
    let half_chord_sq = (r1 - chord_midpoint_dist_from_c1) * (r1 + chord_midpoint_dist_from_c1);
    // f
    let half_chord_len = half_chord_sq.max(0.0).sqrt();
    // C1C2 / |C1C2|
    let baseline_unit_vector = baseline / center_dist;
    // M
    let chord_midpoint = center1 + baseline_unit_vector * chord_midpoint_dist_from_c1;
    // AM unit vector
    let chord_norm_unit_vector = baseline_unit_vector.perp();

    let candidate_points: SmallVec<[Point; 2]> = if half_chord_len == 0.0 {
        // Tangent when the chord has no length, the intersection points are coincident.
        smallvec![chord_midpoint]
    } else {
        // Circles intersect at two points (secant)
        smallvec![
            // A = M + AM
            chord_midpoint + chord_norm_unit_vector * half_chord_len,
            // B = M - AM
            chord_midpoint - chord_norm_unit_vector * half_chord_len,
        ]
    };

    let to_canonical1 = CanonicalArcTransform::new_arc_to_unit(circle1);
    let to_canonical2 = CanonicalArcTransform::new_arc_to_unit(circle2);

    // Validate that the arcs themselves intersect, not just the circles
    candidate_points
        .into_iter()
        .filter_map(|p| {
            if let (Some(t), Some(u)) = (
                to_canonical1.world_point_to_arc_t(p),
                to_canonical2.world_point_to_arc_t(p),
            ) {
                Some((t, u))
            } else {
                None
            }
        })
        .collect()
}

/// Given a good initial approximation `(t, u)` of the intersection between two arcs,
/// refines it with 2D Newton's method.
fn refine_arc_arc(arc1: &Arc, arc2: &Arc, mut t: f64, mut u: f64) -> Option<(f64, f64)> {
    // Helpful math:
    // The overall goal is to find (t, u) such that F1(t) = F2(u), where F is the arc sampling function.
    // We are given a seed from the exact Weierstrass quartic to polish to machine precision.
    //
    // Geometrically, F' is the tangent function of the arc.
    // Drawing lines from F1(t) and F2(u) with tangent slope respectively, they have an intersection X,
    // the linear approximation of refining both t and u.
    // X = F1(t) + delta_t * F1'(t)
    // X = F2(u) + delta_u * F2'(u)
    //
    // F1(t) + delta_t * F1'(t) = F2(u) + delta_u * F2'(u)
    // F2(u) - F1(t) = delta_t * F1'(t) - delta_u * F2'(u)
    // (F2(u) - F1(t)) x F2'(u) = delta_t * F1'(t) x F2'(u)
    // delta_t = ((F2(u) - F1(t)) x F2'(u)) / (F1'(t) x F2'(u))
    //
    // (F2(u) - F1(t)) x F1'(t) = - delta_u * F2'(u) x F1'(t)
    // delta_u = -((F2(u) - F1(t)) x F1'(t)) / (F2'(u) x F1'(t))
    // delta_u = ((F2(u) - F1(t)) x F1'(t)) / (F1'(t) x F2'(u))
    //
    // We can repeatedly apply delta_t and delta_u as Newton's method.
    let coord_scale = arc1
        .radii
        .x
        .abs()
        .max(arc1.radii.y.abs())
        .max(arc2.radii.x.abs())
        .max(arc2.radii.y.abs())
        .max(arc1.center.x.abs())
        .max(arc1.center.y.abs())
        .max(arc2.center.x.abs())
        .max(arc2.center.y.abs());
    let linear_tolerance = coord_scale * 4.5e3 * f64::EPSILON;
    let tolerance_sq = linear_tolerance.powi(2);

    for _ in 0..NEWTON_MAX_ITERATIONS {
        let f1_t = arc1.sample(t);
        let f2_u = arc2.sample(u);
        let error = f2_u - f1_t;
        if error.square_length() <= tolerance_sq {
            return Some((t, u));
        }

        let f1_prime = arc1.derivative(t);
        let f2_prime = arc2.derivative(u);
        let cross = f1_prime.cross(f2_prime);

        let deriv_scale_sq = f1_prime.square_length().max(f2_prime.square_length());
        if cross.abs() < NEWTON_EPSILON * deriv_scale_sq {
            break; // Tangent or parallel contact
        }

        let dt = error.cross(f2_prime) / cross;
        let du = error.cross(f1_prime) / cross;

        t = (t + dt).clamp(0.0, 1.0);
        u = (u + du).clamp(0.0, 1.0);

        if dt.abs() < NEWTON_EPSILON && du.abs() < NEWTON_EPSILON {
            break;
        }
    }

    let p1 = arc1.sample(t);
    let p2 = arc2.sample(u);
    if (p1 - p2).square_length() <= tolerance_sq {
        Some((t, u))
    } else {
        None
    }
}

impl Intersections<SvgArc> for SvgArc {
    fn intersections(&self, rhs: &SvgArc) -> SmallVec<[(f64, f64); 3]> {
        let arc1 = self.to_arc();
        let arc2 = rhs.to_arc();

        if arc1.is_circular() && arc2.is_circular() {
            return intersect_circles(&arc1, &arc2);
        }
        let sweep2 = arc2.sweep_angle.radians;
        if sweep2 == 0.0 || arc1.sweep_angle.radians == 0.0 {
            return smallvec![];
        }

        let to_canonical1 = CanonicalArcTransform::new_arc_to_unit(&arc1);

        // Map arc2 into arc1's canonical unit-circle frame:
        // P(theta_mid + alpha) = center + u_mid * cos(alpha) + v_mid * sin(alpha).
        let (sin_phi2, cos_phi2) = arc2.x_rotation.sin_cos();
        let center2 = to_canonical1
            .to_canonical
            .transform_point(arc2.center)
            .to_vector();
        let u_axis = to_canonical1
            .to_canonical
            .transform_vector(vector(arc2.radii.x * cos_phi2, arc2.radii.x * sin_phi2));
        let v_axis = to_canonical1
            .to_canonical
            .transform_vector(vector(-arc2.radii.y * sin_phi2, arc2.radii.y * cos_phi2));

        let theta_mid = arc2.start_angle.radians + 0.5 * sweep2;
        let (sin_m, cos_m) = theta_mid.sin_cos();
        let u_mid = u_axis * cos_m + v_axis * sin_m;
        let v_mid = v_axis * cos_m - u_axis * sin_m;

        // Weierstrass substitution s = tan(alpha / 2):
        // P(s) = (p_0 + p_1*s + p_2*s^2) / (1 + s^2),
        // |P(s)|^2 = 1  <=>  |p_0 + p_1*s + p_2*s^2|^2 - (1 + s^2)^2 = 0.
        let p_0 = center2 + u_mid;
        let p_1 = v_mid * 2.0;
        let p_2 = center2 - u_mid;
        let q0 = p_0.dot(p_0) - 1.0;
        let q1 = 2.0 * p_0.dot(p_1);
        let q2 = p_1.dot(p_1) + 2.0 * p_0.dot(p_2) - 2.0;
        let q3 = 2.0 * p_1.dot(p_2);
        let q4 = p_2.dot(p_2) - 1.0;

        let mut candidate_t2 = SmallVec::<[f64; 6]>::new();
        for s in solve_quartic(q4, q3, q2, q1, q0) {
            let alpha = 2.0 * s.atan();
            let t2 = 0.5 + alpha / sweep2;
            if (-ROUNDOFF_EPSILON..=1.0 + ROUNDOFF_EPSILON).contains(&t2) {
                candidate_t2.push(t2.clamp(0.0, 1.0));
            }
        }
        // Check the s = ±∞ Weierstrass pole (alpha = ±π) for full-turn arcs only when
        // q4 drops below `solve_quartic`'s leading-coefficient threshold (`64 * ε`, so
        // `solve_quartic` returns ≤ 3 roots). The pole is a single point on the ellipse, so
        // seed only the closer of the two seam endpoints (0.0 or 1.0).
        let q_max = q4
            .abs()
            .max(q3.abs())
            .max(q2.abs())
            .max(q1.abs())
            .max(q0.abs());
        if sweep2.abs() >= TAU - 1e-6 && q4.abs() <= 64.0 * f64::EPSILON * q_max {
            let p0 = to_canonical1.to_canonical.transform_point(arc2.sample(0.0));
            let p1 = to_canonical1.to_canonical.transform_point(arc2.sample(1.0));
            let err0 = (p0.to_vector().square_length() - 1.0).abs();
            let err1 = (p1.to_vector().square_length() - 1.0).abs();
            candidate_t2.push(if err0 <= err1 { 0.0 } else { 1.0 });
        }

        let mut results: SmallVec<[(f64, f64); 3]> = SmallVec::new();
        for seed_t2 in candidate_t2 {
            let pt = arc2.sample(seed_t2);
            if let Some(seed_t1) = to_canonical1.world_point_to_arc_t(pt)
                && let Some((t1, t2)) = refine_arc_arc(&arc1, &arc2, seed_t1, seed_t2)
                && !results.iter().any(|&(existing_t1, existing_t2)| {
                    (existing_t1 - t1).abs() < PARAM_EPSILON
                        && (existing_t2 - t2).abs() < PARAM_EPSILON
                })
            {
                results.push((t1, t2));
            }
        }

        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{
        curves::{ArcFlags, QuadraticBezierSegment},
        primitives::{point, vector},
    };

    /// Measure-zero numerical edge cases that random generation is unlikely to hit:
    /// exact tangent contact, large-radius catastrophic cancellation, and zero-length segment.
    #[test]
    fn arc_line_measure_zero_regressions() {
        let unit_top_arc = SvgArc {
            from: point(5.0, 0.0),
            to: point(-5.0, 0.0),
            radii: vector(5.0, 5.0),
            x_rotation: Angle::zero(),
            flags: ArcFlags {
                large_arc: false,
                sweep: true,
            },
        };

        // Exact tangent contact at (0, 5)
        let tangent = LineSegment {
            from: point(-5.0, 5.0),
            to: point(5.0, 5.0),
        };
        assert_eq!(unit_top_arc.intersections(&tangent).len(), 1);

        // Zero-length degenerate segment rejected
        let degenerate = LineSegment {
            from: point(0.0, 5.0),
            to: point(0.0, 5.0),
        };
        assert!(unit_top_arc.intersections(&degenerate).is_empty());

        // Large-radius flat arc catastrophic cancellation guard
        let large_r = 1e7;
        let flat_arc = SvgArc {
            from: point(large_r, -100.0),
            to: point(large_r, 100.0),
            radii: vector(large_r, large_r),
            x_rotation: Angle::zero(),
            flags: ArcFlags {
                large_arc: false,
                sweep: true,
            },
        };
        let crossing = LineSegment {
            from: point(large_r - 5.0, 0.0),
            to: point(large_r + 5.0, 0.0),
        };
        let outside = LineSegment {
            from: point(large_r + 1.0, -10.0),
            to: point(large_r + 1.0, 10.0),
        };
        assert_eq!(flat_arc.intersections(&crossing).len(), 1);
        assert!(flat_arc.intersections(&outside).is_empty());

        // Zero-sweep / degenerate arc has no intersections
        let zero_sweep = SvgArc {
            from: point(5.0, 0.0),
            to: point(5.0, 0.0),
            radii: vector(5.0, 3.0),
            x_rotation: Angle::zero(),
            flags: ArcFlags::default(),
        };
        assert!(unit_top_arc.intersections(&zero_sweep).is_empty());
        assert!(zero_sweep.intersections(&unit_top_arc).is_empty());
    }

    #[test]
    fn arc_bezier_intersections_rejects_near_miss_false_positive() {
        let quad = QuadraticBezierSegment {
            from: point(0.0, 0.0),
            ctrl: point(0.0, 0.0),
            to: point(30.125, 19.875),
        };
        let arc = SvgArc {
            from: point(47.125, 0.0),
            to: point(-44.414_654_843_620_49, 3.616_200_206_534_097_5),
            radii: vector(46.0, 25.625),
            x_rotation: Angle::zero(),
            flags: ArcFlags {
                large_arc: false,
                sweep: true,
            },
        };
        for (t, u) in arc.intersections(&quad) {
            let dist = (arc.to_arc().sample(t) - quad.sample(u)).length();
            assert!(
                dist <= PARAM_EPSILON,
                "false positive at ({t}, {u}): dist={dist}"
            );
        }
    }

    #[hegel::test]
    fn tangent_circle_and_ellipse_arcs_are_sound_and_found(tc: hegel::TestCase) {
        use core::f64::consts::{PI, TAU};

        use hegel::generators as gs;

        use crate::geom::{
            primitives::{Box2D, Point},
            test_generators::{affine_transform, coord, point_in},
            traits::Transformable,
        };

        const BOUNDS: Box2D = Box2D::new(Point::new(-20.0, -20.0), Point::new(20.0, 20.0));

        let center1 = tc.draw(point_in(BOUNDS));
        let r1 = tc.draw(coord(1.5, 15.0));
        let phi = tc.draw(coord(0.0, TAU));
        let (sin_p, cos_p) = phi.sin_cos();
        let dir = vector(cos_p, sin_p);
        let tangent_pt = center1 + dir * r1;

        let external = tc.draw(gs::booleans());
        let (center2, r2, contact_angle2) = if external {
            tc.event("tangent/circle_external");
            let r2 = tc.draw(coord(1.5, 15.0));
            (center1 + dir * (r1 + r2), r2, phi + PI)
        } else {
            tc.event("tangent/circle_internal");
            let r2 = r1 * tc.draw(coord(0.2, 0.75));
            (center1 + dir * (r1 - r2), r2, phi)
        };

        let mk_arc = |center: Point, r: f64, contact_angle: f64| -> SvgArc {
            // Keep sweep away from the antipodal semicircle singularity (±π) so `SvgArc::to_arc()`
            // preserves the exact tangent center to machine precision, while covering both small
            // and large arcs.
            let (before, after) = if tc.draw(gs::booleans()) {
                (tc.draw(coord(0.3, 1.3)), tc.draw(coord(0.3, 1.3)))
            } else {
                (tc.draw(coord(1.8, 2.7)), tc.draw(coord(1.8, 2.7)))
            };
            let cw = tc.draw(gs::booleans());
            let (start, sweep) = if cw {
                (contact_angle - before, before + after)
            } else {
                (contact_angle + after, -(before + after))
            };
            Arc {
                center,
                radii: vector(r, r),
                start_angle: Angle::radians(start),
                sweep_angle: Angle::radians(sweep),
                x_rotation: Angle::zero(),
            }
            .to_svg_arc()
        };

        let c1 = mk_arc(center1, r1, phi);
        let c2 = mk_arc(center2, r2, contact_angle2);

        // 1. Circle × Circle exact tangency (external & internal).
        let circle_isects = c1.intersections(&c2);
        let c1_arc = c1.to_arc();
        let c2_arc = c2.to_arc();
        for &(t, u) in &circle_isects {
            let err = (c1_arc.sample(t) - c2_arc.sample(u)).length();
            assert!(
                err <= 1e-5 * (r1 + r2),
                "unsound circle-circle tangency ({t}, {u}): err={err}"
            );
        }
        assert!(
            circle_isects
                .iter()
                .any(|&(t, _)| (c1_arc.sample(t) - tangent_pt).length() <= 1e-4 * (r1 + r2)),
            "missed circle-circle tangency at {tangent_pt:?} (external={external}): got {circle_isects:?}"
        );

        // 2. Affine image of tangent circles -> tangent ellipses with arbitrary aspect ratio & rotation.
        let aff = tc.draw(affine_transform(3.0, 30.0));
        let e1 = c1.transformed(&aff);
        let e2 = c2.transformed(&aff);
        let e_tangent = aff.transform_point(tangent_pt);
        let e1_arc = e1.to_arc();
        let e2_arc = e2.to_arc();
        let scale = e1_arc
            .radii
            .x
            .abs()
            .max(e1_arc.radii.y.abs())
            .max(e2_arc.radii.x.abs())
            .max(e2_arc.radii.y.abs())
            .max(1.0);

        tc.event("tangent/ellipse_affine");
        let ellipse_isects = e1.intersections(&e2);
        for &(t, u) in &ellipse_isects {
            let err = (e1_arc.sample(t) - e2_arc.sample(u)).length();
            assert!(
                err <= 1e-4 * scale,
                "unsound ellipse-ellipse tangency ({t}, {u}): err={err}"
            );
        }
        // Double-root tangency has O(sqrt(eps)) conditioning in f64; verify contact is found.
        assert!(
            ellipse_isects
                .iter()
                .any(|&(t, _)| (e1_arc.sample(t) - e_tangent).length() <= 1e-2 * scale),
            "missed ellipse-ellipse tangency at {e_tangent:?}: got {ellipse_isects:?}"
        );
    }
}
