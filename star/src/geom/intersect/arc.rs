//! Elliptical and circular arc intersections with lines, Béziers, and arcs.
//!
//! Uses a canonical unit-circle transform to reduce `Arc × Line` to a chord equation,
//! `Arc × Quad`/`Arc × Cubic` to a degree-4/degree-6 Bernstein polynomial, and elliptical
//! `Arc × Arc` to an exact quartic via the Weierstrass (tangent half-angle) substitution.
//!
//! <https://en.wikipedia.org/wiki/Tangent_half-angle_substitution>

use core::f64::consts::TAU;

use smallvec::{SmallVec, smallvec};

use super::{
    Intersections,
    bezier::{BezierCurve, enforce_bezout_bound},
};
use crate::geom::{
    EPS_POW_1_4, EPS_POW_2_3, EPS_POW_3_4, SAMPLE_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{
        Arc, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc,
        roots::{
            DEGENERATE_COEFF_TOL, bernstein_mul, solve_bernstein_on_unit_interval, solve_quartic,
            solve_quartic_on,
        },
    },
    primitives::{Angle, Box2D, Point, Transform, Vector, vector},
    traits::{BoundingBox, ParamCurve},
};

/// Maximum number of iterations for Newton's method solvers.
const NEWTON_MAX_ITERATIONS: usize = 16;

/// Convergence tolerance for Newton's method solvers (`ε^(3/4) ≈ 1.8e-12`).
const NEWTON_EPSILON: f64 = EPS_POW_3_4;

/// Composed canonical-space position roundoff (`19·ε`) for mapping a sampled curve point into
/// `UnitCircleFrame` (curve sampling + arc-center reconstruction + center subtraction + 2-FMA
/// rotation/scaling).
const UNIT_FRAME_ROUNDOFF: f64 = 19.0 * f64::EPSILON;

/// Radial polynomial roundoff (`40·ε`) for `|Q(t)|² - 1` built from `UnitCircleFrame`-mapped
/// Bézier control points (`2 × UNIT_FRAME_ROUNDOFF` plus polynomial assembly).
const ARC_BEZIER_POLY_ROUNDOFF: f64 = 40.0 * f64::EPSILON;

/// Pairwise curve-evaluation residual tolerance (`10·ε`).
const PAIR_EVAL_ROUNDOFF: f64 = 2.0 * SAMPLE_ROUNDOFF_EPSILON;

/// Coordinate transformation mapping world space into the canonical unit-circle space
/// of an ellipse, coupled with the angular bounds and analytical roundoff of the arc.
///
/// Precondition: `arc.radii.x > 0.0` and `arc.radii.y > 0.0` (always satisfied by
/// [`SvgArc::to_arc`], which normalizes radii to non-negative values).
struct UnitCircleFrame {
    /// Ellipse center subtracted *before* rotating/scaling into canonical unit-circle space,
    /// avoiding `coord_scale / min_radius` cancellation on translated small arcs.
    center: Point,
    linear: Transform,
    start_angle: Angle,
    sweep_angle: Angle,
    /// Analytical canonical-space position roundoff:
    /// `UNIT_FRAME_ROUNDOFF * max(coord_scale / min_radius, 1)` (capped at `ε^(1/4)`).
    /// World-space `P - center` at magnitude `coord_scale` has `O(19ε · coord_scale)` roundoff,
    /// which scaling by `1 / min_radius` amplifies into canonical unit-circle space.
    unit_roundoff: f64,
}

impl UnitCircleFrame {
    fn from_arc(arc: &Arc) -> Self {
        debug_assert!(
            arc.radii.x >= 0.0 && arc.radii.y >= 0.0,
            "UnitCircleFrame requires non-negative radii, got {:?}",
            arc.radii
        );
        let min_radius = arc.radii.x.abs().min(arc.radii.y.abs());
        let coord_scale =
            arc.center.x.abs().max(arc.center.y.abs()) + arc.radii.x.abs().max(arc.radii.y.abs());
        let unit_roundoff = if min_radius > 0.0 {
            (UNIT_FRAME_ROUNDOFF * (coord_scale / min_radius).max(1.0)).min(EPS_POW_1_4)
        } else {
            UNIT_FRAME_ROUNDOFF
        };
        Self {
            center: arc.center,
            linear: Transform::rotation(-arc.x_rotation)
                .then_scale(1.0 / arc.radii.x.abs(), 1.0 / arc.radii.y.abs()),
            start_angle: arc.start_angle,
            sweep_angle: arc.sweep_angle,
            unit_roundoff,
        }
    }

    #[inline]
    fn map_point(&self, pt: Point) -> Point {
        Point::zero() + self.linear.transform_vector(pt - self.center)
    }

    #[inline]
    fn map_vector(&self, v: Vector) -> Vector {
        self.linear.transform_vector(v)
    }

    /// Analytical angular uncertainty on the unit circle for a radial perturbation of
    /// `self.unit_roundoff`: `arccos(1 - δ) ≈ √(2δ)`.
    #[inline]
    fn angle_snap_radians(&self) -> f64 {
        (2.0 * self.unit_roundoff).sqrt()
    }

    /// Converts a canonical-space point into a t-parameterized equivalent on the arc using
    /// an explicit angular endpoint allowance `snap_radians`.
    /// Returns `None` if it does not lie on the arc.
    fn unit_point_to_param_with_snap(
        &self,
        canonical_point: Point,
        snap_radians: f64,
    ) -> Option<f64> {
        let total_sweep = Angle::radians(self.sweep_angle.radians.abs());
        if total_sweep.radians == 0.0 || !total_sweep.radians.is_finite() {
            return None;
        }
        // Cap endpoint snap to half the arc's own sweep so tiny arcs cannot absorb hits
        // orders of magnitude past their endpoints.
        let snap = Angle::radians(snap_radians.min(total_sweep.radians * 0.5));
        let point_angle = Angle::radians(canonical_point.y.atan2(canonical_point.x));

        // Measure the angular offset from start_angle in the direction of sweep:
        let angular_offset = if self.sweep_angle.radians.is_sign_positive() {
            point_angle - self.start_angle
        } else {
            self.start_angle - point_angle
        }
        .positive();

        // If the point falls in the complementary gap `(total_sweep, 2π)`, snap to `start` (0)
        // only when it is closer to `2π` than to `total_sweep` (preventing `t = 1` on a
        // nearly-full `2π - δ` arc from wrapping back to `t = 0`).
        let angular_offset = if angular_offset > total_sweep {
            let dist_to_end = angular_offset - total_sweep;
            let dist_to_start = Angle::two_pi() - angular_offset;
            if dist_to_start <= snap && dist_to_start < dist_to_end {
                Angle::zero()
            } else {
                angular_offset
            }
        } else {
            angular_offset
        };

        if angular_offset <= total_sweep + snap {
            Some((angular_offset / total_sweep).clamp(0.0, 1.0))
        } else {
            None
        }
    }

    /// Converts a world-space point into a t-parameterized equivalent on the arc using
    /// an explicit angular endpoint allowance `snap_radians`.
    fn world_point_to_param_with_snap(&self, pt: Point, snap_radians: f64) -> Option<f64> {
        let canonical_point = self.map_point(pt);
        self.unit_point_to_param_with_snap(canonical_point, snap_radians)
    }

    /// Converts a world-space point into a t-parameterized equivalent on the arc.
    /// Returns `None` if it does not lie on the arc.
    fn world_point_to_param(&self, pt: Point) -> Option<f64> {
        self.world_point_to_param_with_snap(pt, self.angle_snap_radians())
    }

    /// Finds the t-parameterized intersections of the given world-space line segment
    /// with the arc if any, returning pairs `(t_arc, u_segment)`.
    fn intersect_world_line(&self, segment: &LineSegment) -> SmallVec<[(f64, f64); 2]> {
        let canonical_segment = LineSegment {
            from: self.map_point(segment.from),
            to: self.map_point(segment.to),
        };
        // Forward roundoff of `canonical_segment.sample(u)` scales with the canonical endpoint
        // magnitude `seg_scale` when a long segment crosses a small-radius arc.
        let seg_scale = canonical_segment
            .from
            .x
            .abs()
            .max(canonical_segment.from.y.abs())
            .max(canonical_segment.to.x.abs())
            .max(canonical_segment.to.y.abs())
            .max(1.0);
        let radial_tol = self
            .unit_roundoff
            .max(PAIR_EVAL_ROUNDOFF * seg_scale)
            .min(EPS_POW_1_4);
        let snap_tol = (2.0 * radial_tol).sqrt();
        let line_dir = canonical_segment.to_vector();
        let seg_len = line_dir.length();
        Self::intersect_unit_circle_line(&canonical_segment, radial_tol, snap_tol)
            .into_iter()
            .filter_map(|u| {
                let canonical_point = canonical_segment.sample(u);
                // Crossing angle `sin(θ)` between the line and the unit-circle tangent equals
                // `|unit_dir · radial_normal|`; angular uncertainty is linear (`4·δ / sin θ`)
                // for transverse crossings and `√(2δ)` only at tangency (`sin θ -> 0`).
                let sin_theta = if seg_len > 0.0 {
                    (line_dir.dot(canonical_point.to_vector()) / seg_len)
                        .abs()
                        .min(1.0)
                } else {
                    0.0
                };
                let angle_snap = if sin_theta > SQRT_EPSILON {
                    (4.0 * radial_tol / sin_theta).min(snap_tol)
                } else {
                    snap_tol
                };
                let t = self.unit_point_to_param_with_snap(canonical_point, angle_snap)?;
                let (sin_a, cos_a) =
                    (self.start_angle.radians + t * self.sweep_angle.radians).sin_cos();
                let canonical_arc_pt = Point::new(cos_a, sin_a);
                let radial_err = (canonical_point.to_vector().length() - 1.0).abs();
                if radial_err <= radial_tol
                    && (canonical_point - canonical_arc_pt).square_length()
                        <= angle_snap * angle_snap
                {
                    Some((t, u))
                } else {
                    None
                }
            })
            .collect()
    }

    /// Find intersections of the unit circle with a line segment in canonical space.
    /// Returns the parameter values `u` along the line segment where intersections occur.
    ///
    /// Does not calculate arc t-values.
    fn intersect_unit_circle_line(
        canonical_seg: &LineSegment,
        radial_tol: f64,
        snap_tol: f64,
    ) -> SmallVec<[f64; 2]> {
        let line_start = canonical_seg.from;
        let line_dir = canonical_seg.to_vector();
        let seg_len_sq = canonical_seg.square_length();
        if seg_len_sq == 0.0 || !seg_len_sq.is_finite() {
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
        // Unit circle is x^2 + y^2 = 1; `(1 + δ)^2 - 1 ≈ 2δ` for radial roundoff `δ`.
        if closest_point_dist_sq > 1.0 + 2.0 * radial_tol {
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
        let seg_len = seg_len_sq.sqrt();
        let half_chord_len = (1.0 - closest_point_dist_sq).max(0.0).sqrt();
        let half_chord_delta_u = half_chord_len / seg_len;

        let u_line_intersections: SmallVec<[f64; 2]> = if half_chord_len <= radial_tol {
            // No chord, line is tangent
            smallvec![u_closest]
        } else {
            // Line is secant. Use Citardauq's formula (u_small = c / (a * u_big)) to avoid
            // catastrophic cancellation when `|u_closest| ≈ half_chord_delta_u >> 1`
            // (short segment crossing a large-radius arc).
            let u_big = if u_closest >= 0.0 {
                u_closest + half_chord_delta_u
            } else {
                u_closest - half_chord_delta_u
            };
            let c = line_start.to_vector().square_length() - 1.0;
            let u_small = c / (seg_len_sq * u_big);
            if u_small <= u_big {
                smallvec![u_small, u_big]
            } else {
                smallvec![u_big, u_small]
            }
        };

        // A canonical-space perturbation up to `snap_tol` corresponds to `snap_tol / seg_len`
        // in segment parameter `u`; post-clamping radial/chord checks reject non-hits.
        let u_tol = (snap_tol / seg_len).min(0.5);
        u_line_intersections
            .into_iter()
            // We parameterized by u on the line segment FT, filter out
            // intersections on the line but not in the segment.
            .filter(|&u| (-u_tol..=1.0 + u_tol).contains(&u))
            .map(|u| u.clamp(0.0, 1.0))
            .collect()
    }

    /// Given a good initial approximation `u` of a canonical-space Bézier's intersection with the
    /// unit circle, refines the approximation to an actual intersection.
    fn refine_unit_bezier_intersection<C: ParamCurve>(
        &self,
        canonical_curve: &C,
        mut u: f64,
    ) -> f64 {
        // In canonical space, the arc is the unit circle |b(u)|^2 - 1 = 0,
        // with derivative 2 * (b(u) . b'(u)).
        let f_tol = 2.0 * self.unit_roundoff;
        for _ in 0..NEWTON_MAX_ITERATIONS {
            let point = canonical_curve.sample(u).to_vector();
            let derivative = canonical_curve.derivative(u);

            let f_u = point.square_length() - 1.0;
            let f_u_deriv = 2.0 * point.dot(derivative);

            if f_u.abs() <= f_tol || f_u_deriv.abs() < NEWTON_EPSILON {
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

/// Recursive unit-circle Bézier solver: zooms into `[-1, 1]²` via de Casteljau halving when
/// `bezier_scale > 16` so `bx² + by² - 1.0` never suffers O(B²) catastrophic cancellation.
fn intersect_unit_circle_bezier<C: BezierCurve>(
    arc: &Arc,
    to_unit: &UnitCircleFrame,
    b: &C,
    depth: u8,
) -> SmallVec<[(f64, f64); 3]> {
    const MAX_ZOOM_DEPTH: u8 = 16;
    let ctrl = b.control_points();
    let bx: SmallVec<[f64; 4]> = ctrl.iter().map(|p| p.x).collect();
    let by: SmallVec<[f64; 4]> = ctrl.iter().map(|p| p.y).collect();
    let bezier_scale = bx
        .iter()
        .chain(&by)
        .fold(1.0_f64, |acc, &v| acc.max(v.abs()));
    let radial_tol = (to_unit.unit_roundoff * 4.0)
        .max(ARC_BEZIER_POLY_ROUNDOFF * bezier_scale)
        .min(EPS_POW_1_4);

    let unit_box = Box2D::new(Point::new(-1.0, -1.0), Point::new(1.0, 1.0));
    if !b
        .fast_bounds()
        .intersects_with_margin(&unit_box, radial_tol)
    {
        return smallvec![];
    }
    if depth < MAX_ZOOM_DEPTH && bezier_scale > 16.0 {
        let (left, right) = b.split(0.5);
        let mut out = SmallVec::<[(f64, f64); 3]>::new();
        out.extend(
            intersect_unit_circle_bezier(arc, to_unit, &left, depth + 1)
                .into_iter()
                .map(|(t, u)| (t, 0.5 * u)),
        );
        out.extend(
            intersect_unit_circle_bezier(arc, to_unit, &right, depth + 1)
                .into_iter()
                .map(|(t, u)| (t, 0.5 + 0.5 * u)),
        );
        return out;
    }

    // Express |b(u)|^2 - 1 = b_x(u)^2 + b_y(u)^2 - 1 directly in degree-4 (QBS) or degree-6
    // (CBS) Bernstein basis to avoid power-basis cancellation and unnecessary degree elevation.
    let bx2 = bernstein_mul(&bx, &bx);
    let by2 = bernstein_mul(&by, &by);
    let coeffs: SmallVec<[f64; 7]> = bx2
        .iter()
        .zip(&by2)
        .map(|(&x2, &y2)| x2 + y2 - 1.0)
        .collect();

    let snap_tol = (2.0 * radial_tol).sqrt();

    let mut seeds = solve_bernstein_on_unit_interval(&coeffs);
    // When `b` stays very close to the unit circle (e.g. a micro-sweep arc), subtracting
    // `1.0` in `coeffs` cancels digits and can make `solve_bernstein_on_unit_interval`
    // amplify 1-ULP endpoint roundoff past `NORMALIZED_ZERO_TOL`; seed exact endpoint hits.
    for end_u in [0.0, 1.0] {
        if (b.sample(end_u).to_vector().length() - 1.0).abs() <= radial_tol {
            seeds.push(end_u);
        }
    }

    let dedup_tol = 4.0 * SQRT_EPSILON;
    let mut results: SmallVec<[(f64, f64); 3]> = SmallVec::new();
    for u_seed in seeds {
        let u = to_unit.refine_unit_bezier_intersection(b, u_seed);
        let canon_pt = b.sample(u);
        let deriv = b.derivative(u);
        let deriv_len = deriv.length();
        let sin_theta = if deriv_len > 0.0 {
            (deriv.dot(canon_pt.to_vector()) / deriv_len).abs().min(1.0)
        } else {
            0.0
        };
        let angle_snap = if sin_theta > SQRT_EPSILON {
            (4.0 * radial_tol / sin_theta).min(snap_tol)
        } else {
            snap_tol
        };
        if let Some(t_arc) = to_unit.unit_point_to_param_with_snap(canon_pt, angle_snap) {
            let (sin_a, cos_a) =
                (arc.start_angle.radians + t_arc * arc.sweep_angle.radians).sin_cos();
            let canon_arc_pt = Point::new(cos_a, sin_a);
            let radial_err = (canon_pt.to_vector().length() - 1.0).abs();
            if radial_err <= radial_tol
                && (canon_pt - canon_arc_pt).square_length() <= angle_snap * angle_snap
                && !results.iter().any(|&(existing_t, existing_u)| {
                    (existing_t - t_arc).abs() < dedup_tol && (existing_u - u).abs() < dedup_tol
                })
            {
                results.push((t_arc, u));
            }
        }
    }

    results
}

/// Shared `SvgArc × QuadraticBezierSegment` (degree 4) and `SvgArc × CubicBezierSegment`
/// (degree 6) intersection solver in canonical unit-circle Bernstein form.
fn intersect_arc_bezier<C: BezierCurve>(svg_arc: &SvgArc, curve: &C) -> SmallVec<[(f64, f64); 3]> {
    if svg_arc.is_straight_line() {
        return curve
            .intersections(&LineSegment {
                from: svg_arc.from,
                to: svg_arc.to,
            })
            .into_iter()
            .map(|(u, t)| (t, u))
            .collect();
    }
    let arc = svg_arc.to_arc();
    if arc.sweep_angle.radians == 0.0 || !arc.sweep_angle.radians.is_finite() {
        return smallvec![];
    }

    // Fast world-space AABB rejection (accounting for SVG F.6.5 near-semicircle center drift).
    let b1 = arc.bounding_box();
    let b2 = curve.fast_bounds();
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
    let max_r = arc.radii.x.abs().max(arc.radii.y.abs());
    let margin = (4.0 * svg_arc_center_roundoff(&arc, coord_scale))
        .min(EPS_POW_1_4 * max_r)
        .max(PAIR_EVAL_ROUNDOFF * coord_scale);
    if !b1.intersects_with_margin(&b2, margin) {
        return smallvec![];
    }

    let to_unit = UnitCircleFrame::from_arc(&arc);
    let b = curve.map_points(|pt| to_unit.map_point(pt));
    let raw = intersect_unit_circle_bezier(&arc, &to_unit, &b, 0);
    let dedup_tol = 4.0 * SQRT_EPSILON;
    let mut results: SmallVec<[(f64, f64); 3]> = SmallVec::new();
    for (t_arc, u) in raw {
        if !results.iter().any(|&(existing_t, existing_u)| {
            (existing_t - t_arc).abs() < dedup_tol && (existing_u - u).abs() < dedup_tol
        }) {
            results.push((t_arc, u));
        }
    }
    enforce_bezout_bound(&arc, curve, results, 2 * C::DEGREE)
}

impl Intersections<LineSegment> for SvgArc {
    fn intersections(&self, line_seg: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        if self.is_straight_line() {
            return LineSegment {
                from: self.from,
                to: self.to,
            }
            .intersections(line_seg);
        }
        let arc = self.to_arc();
        if arc.sweep_angle.radians == 0.0 || !arc.sweep_angle.radians.is_finite() {
            return smallvec![];
        }
        let to_unit = UnitCircleFrame::from_arc(&arc);
        super::clean_intersections(to_unit.intersect_world_line(line_seg))
    }
}

impl Intersections<QuadraticBezierSegment> for SvgArc {
    fn intersections(&self, qbs: &QuadraticBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        intersect_arc_bezier(self, qbs)
    }
}

impl Intersections<CubicBezierSegment> for SvgArc {
    fn intersections(&self, cbs: &CubicBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        intersect_arc_bezier(self, cbs)
    }
}

/// SVG F.6.5 center reconstruction amplifies endpoint roundoff by `1 / |sin(sweep)|`
/// near `0`/`2π` and near-semicircles, except exact semicircles (`|sweep| ≈ π`, where
/// `scale >= 1` places the center directly at the midpoint with no amplification).
fn svg_arc_center_roundoff(arc: &Arc, coord_scale: f64) -> f64 {
    let mag = arc.sweep_angle.radians.abs();
    let sin_factor = if (mag - core::f64::consts::PI).abs() <= SQRT_EPSILON {
        1.0
    } else {
        mag.sin().abs().max(SQRT_EPSILON)
    };
    UNIT_FRAME_ROUNDOFF * coord_scale / sin_factor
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

    // C1C2 — rescale by `max(r1, r2, |C1C2|)` before squaring to prevent overflow/underflow
    // outside `[1e-154, 1e154]`.
    let baseline = center2 - center1;
    let center_dist = baseline.x.hypot(baseline.y);
    let r_scale = r1.max(r2);
    let coord_scale = r_scale
        .max(center1.x.abs())
        .max(center1.y.abs())
        .max(center2.x.abs())
        .max(center2.y.abs());
    let scale = r_scale.max(center_dist);
    if scale == 0.0 || !scale.is_finite() {
        return smallvec![];
    }
    let center_roundoff = svg_arc_center_roundoff(circle1, coord_scale)
        .max(svg_arc_center_roundoff(circle2, coord_scale));
    let concentric_tol = center_roundoff.min(EPS_POW_2_3 * r_scale);
    if center_dist <= concentric_tol {
        // Circles are concentric or identical
        return smallvec![];
    }
    let inv_scale = 1.0 / scale;
    let d_s = center_dist * inv_scale;
    let r1_s = r1 * inv_scale;
    let r2_s = r2 * inv_scale;

    // Use `ε^(2/3)` for tangency margin (matching `solve_quartic`), since near-semicircle
    // `SvgArc::to_arc()` center reconstruction has O(sqrt(eps)) drift.
    let tangent_margin = EPS_POW_2_3 * (r1_s + r2_s);
    if
    // |C1C2| = r1 + r2 when externally tangent
    // |C1C2| < r1 + r2 maybe secant
    // |C1C2| > r1 + r2 when externally disjoint
    d_s - r1_s - r2_s > tangent_margin
        // if r1 >= r2
        //  |C1C2| = r1 - r2 when internally tangent
        //  |C1C2| < r1 - r2 when internally disjoint
        //  |C1C2| > r1 - r2 maybe secant
        // if r1 < r2
        //  |C1C2| = r2 - r1 ""
        //  |C1C2| < r2 - r1 ""
        //  |C1C2| > r2 - r1 ""
        || d_s - (r1_s - r2_s).abs() < -tangent_margin
    {
        return smallvec![];
    }

    // Heron's factored altitude formula avoids catastrophic `r1^2 - d^2` cancellation when
    // one circle is orders of magnitude larger than the other (`r1 >> r2`).
    let delta = d_s - r1_s;
    let r1_minus_d1 = ((r2_s - delta) * (r2_s + delta)) / (2.0 * d_s);
    let r1_plus_d1 = ((d_s + r1_s - r2_s) * (d_s + r1_s + r2_s)) / (2.0 * d_s);
    let half_chord_s = (r1_minus_d1 * r1_plus_d1).max(0.0).sqrt();
    // C1C2 / |C1C2|
    let baseline_unit_vector = vector(
        (baseline.x * inv_scale) / d_s,
        (baseline.y * inv_scale) / d_s,
    );
    // Anchor M from the smaller circle's center so we step by O(min(r1, r2)) instead of O(max(r1, r2)).
    let chord_midpoint = if r2_s < r1_s {
        let d2_s = delta + r1_minus_d1;
        center2 - baseline_unit_vector * (d2_s * scale)
    } else {
        let d1_s = r1_s - r1_minus_d1;
        center1 + baseline_unit_vector * (d1_s * scale)
    };
    let half_chord_len = half_chord_s * scale;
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

    let to_unit1 = UnitCircleFrame::from_arc(circle1);
    let to_unit2 = UnitCircleFrame::from_arc(circle2);

    // Analytical position uncertainty of the circle-circle intersection point `p`:
    // radial/center roundoff is `δ_world = 16ε · coord_scale`; dividing by `sin(θ)` (crossing
    // angle, approximated by `half_chord / min_r`) amplifies transverse uncertainty linearly,
    // transitioning smoothly to `√(2 · r_i · unit_roundoff)` at tangency (`sin(θ) -> 0`).
    let min_r = r1.min(r2);
    let sin_theta = (half_chord_len / min_r).min(1.0);
    let delta_world = 4.0 * center_roundoff;
    let snap_for = |r: f64, to_canon: &UnitCircleFrame| -> f64 {
        let tangent_snap = to_canon.angle_snap_radians();
        if sin_theta > SQRT_EPSILON {
            (delta_world / (r * sin_theta)).min(tangent_snap)
        } else {
            tangent_snap
        }
    };
    let snap1 = snap_for(r1, &to_unit1);
    let snap2 = snap_for(r2, &to_unit2);

    // Validate that the arcs themselves intersect, not just the circles
    super::clean_intersections(candidate_points.into_iter().filter_map(|p| {
        if let (Some(t), Some(u)) = (
            to_unit1.world_point_to_param_with_snap(p, snap1),
            to_unit2.world_point_to_param_with_snap(p, snap2),
        ) {
            Some((t, u))
        } else {
            None
        }
    }))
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
    let max_radius = arc1
        .radii
        .x
        .abs()
        .max(arc1.radii.y.abs())
        .max(arc2.radii.x.abs())
        .max(arc2.radii.y.abs());
    let min_radius = arc1
        .radii
        .x
        .abs()
        .min(arc1.radii.y.abs())
        .min(arc2.radii.x.abs())
        .min(arc2.radii.y.abs());
    let coord_scale = max_radius
        .max(arc1.center.x.abs())
        .max(arc1.center.y.abs())
        .max(arc2.center.x.abs())
        .max(arc2.center.y.abs());
    let center_roundoff = svg_arc_center_roundoff(arc1, coord_scale)
        .max(svg_arc_center_roundoff(arc2, coord_scale))
        .min(EPS_POW_1_4 * min_radius);
    let linear_tolerance = (PAIR_EVAL_ROUNDOFF * coord_scale)
        .max(EPS_POW_3_4 * max_radius)
        .max(center_roundoff);

    let mut tangent_break = false;
    for _ in 0..NEWTON_MAX_ITERATIONS {
        let f1_t = arc1.sample(t);
        let f2_u = arc2.sample(u);
        let error = f2_u - f1_t;
        if error.length() <= linear_tolerance {
            return Some((t, u));
        }

        let f1_prime = arc1.derivative(t);
        let f2_prime = arc2.derivative(u);
        let cross = f1_prime.cross(f2_prime);

        let deriv_scale_sq = f1_prime.square_length().max(f2_prime.square_length());
        if cross.abs() < NEWTON_EPSILON * deriv_scale_sq {
            tangent_break = true;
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
    // Overflow-free tangential uncertainty `sqrt(2 * min_radius * linear_tolerance)` so small
    // arcs far from the origin never accept near-misses larger than their own radius.
    let final_tol = if tangent_break {
        (core::f64::consts::SQRT_2 * min_radius.sqrt() * linear_tolerance.sqrt())
            .max(linear_tolerance)
    } else {
        linear_tolerance
    };
    if (p1 - p2).length() <= final_tol {
        Some((t, u))
    } else {
        None
    }
}

/// Intersects two elliptical arcs by mapping `arc1` to the canonical unit circle and solving
/// the exact Weierstrass quartic for `arc2`.
fn intersect_elliptical_arcs(arc1: &Arc, arc2: &Arc) -> SmallVec<[(f64, f64); 3]> {
    let sweep2 = arc2.sweep_angle.radians;
    let to_unit1 = UnitCircleFrame::from_arc(arc1);

    // Map arc2 into arc1's canonical unit-circle frame:
    // P(theta_mid + alpha) = center + u_mid * cos(alpha) + v_mid * sin(alpha).
    let (sin_phi2, cos_phi2) = arc2.x_rotation.sin_cos();
    let center2 = to_unit1.map_point(arc2.center).to_vector();
    let u_axis = to_unit1.map_vector(vector(arc2.radii.x * cos_phi2, arc2.radii.x * sin_phi2));
    let v_axis = to_unit1.map_vector(vector(-arc2.radii.y * sin_phi2, arc2.radii.y * cos_phi2));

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

    // Reject coincident ellipses where `|P(s)|^2 - 1` vanishes identically to roundoff
    // (otherwise `solve_quartic` normalizes O(ε) noise to O(1) and emits spurious roots).
    let p_scale = p_0.dot(p_0).max(p_1.dot(p_1)).max(p_2.dot(p_2)).max(1.0);
    let q_max = q4
        .abs()
        .max(q3.abs())
        .max(q2.abs())
        .max(q1.abs())
        .max(q0.abs());
    let coincident_tol = (4.0 * to_unit1.unit_roundoff).max(EPS_POW_3_4);
    if q_max <= coincident_tol * p_scale {
        return smallvec![];
    }

    let t2_margin = (to_unit1.angle_snap_radians() / sweep2.abs()).min(0.5);
    let half_alpha_max = (0.25 + 0.5 * t2_margin) * sweep2.abs();
    let s_roots = if half_alpha_max < core::f64::consts::FRAC_PI_2 - 1e-3 {
        let s_bound = half_alpha_max.tan() + SQRT_EPSILON;
        solve_quartic_on(q4, q3, q2, q1, q0, -s_bound, s_bound)
    } else {
        solve_quartic(q4, q3, q2, q1, q0)
    };
    let mut candidate_t2 = SmallVec::<[f64; 6]>::new();
    for s in s_roots {
        let alpha = 2.0 * s.atan();
        let t2 = 0.5 + alpha / sweep2;
        if (-t2_margin..=1.0 + t2_margin).contains(&t2) {
            candidate_t2.push(t2.clamp(0.0, 1.0));
        }
    }
    // Check the s = ±∞ Weierstrass pole (alpha = ±π) for full-turn arcs only when
    // q4 drops below `solve_quartic`'s leading-coefficient threshold (`64 * ε`, so
    // `solve_quartic` returns ≤ 3 roots). The pole is a single point on the ellipse, so
    // seed only the closer of the two seam endpoints (0.0 or 1.0).
    if sweep2.abs() >= TAU - SQRT_EPSILON && q4.abs() <= DEGENERATE_COEFF_TOL * q_max {
        let p0 = to_unit1.map_point(arc2.sample(0.0));
        let p1 = to_unit1.map_point(arc2.sample(1.0));
        let err0 = (p0.to_vector().square_length() - 1.0).abs();
        let err1 = (p1.to_vector().square_length() - 1.0).abs();
        candidate_t2.push(if err0 <= err1 { 0.0 } else { 1.0 });
    }

    let mut results: SmallVec<[(f64, f64); 3]> = SmallVec::new();
    for seed_t2 in candidate_t2 {
        let pt = arc2.sample(seed_t2);
        if let Some(seed_t1) = to_unit1.world_point_to_param(pt)
            && let Some((t1, t2)) = refine_arc_arc(arc1, arc2, seed_t1, seed_t2)
            && !results.iter().any(|&(existing_t1, existing_t2)| {
                (existing_t1 - t1).abs() < SQRT_EPSILON && (existing_t2 - t2).abs() < SQRT_EPSILON
            })
        {
            results.push((t1, t2));
        }
    }

    results
}

impl Intersections<SvgArc> for SvgArc {
    fn intersections(&self, rhs: &SvgArc) -> SmallVec<[(f64, f64); 3]> {
        match (self.is_straight_line(), rhs.is_straight_line()) {
            (true, true) => {
                return LineSegment {
                    from: self.from,
                    to: self.to,
                }
                .intersections(&LineSegment {
                    from: rhs.from,
                    to: rhs.to,
                });
            }
            (true, false) => {
                return rhs
                    .intersections(&LineSegment {
                        from: self.from,
                        to: self.to,
                    })
                    .into_iter()
                    .map(|(u, t)| (t, u))
                    .collect();
            }
            (false, true) => {
                return self.intersections(&LineSegment {
                    from: rhs.from,
                    to: rhs.to,
                });
            }
            (false, false) => {}
        }

        let arc1 = self.to_arc();
        let arc2 = rhs.to_arc();

        if arc1.sweep_angle.radians == 0.0 || arc2.sweep_angle.radians == 0.0 {
            return smallvec![];
        }

        // Fast AABB rejection (padded for SVG F.6.5 near-semicircle center drift).
        let b1 = arc1.bounding_box();
        let b2 = arc2.bounding_box();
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
        let r_scale = arc1
            .radii
            .x
            .abs()
            .max(arc1.radii.y.abs())
            .max(arc2.radii.x.abs())
            .max(arc2.radii.y.abs());
        let center_drift = svg_arc_center_roundoff(&arc1, coord_scale)
            .max(svg_arc_center_roundoff(&arc2, coord_scale));
        let margin = (4.0 * center_drift)
            .min(EPS_POW_1_4 * r_scale)
            .max(PAIR_EVAL_ROUNDOFF * coord_scale);
        if !b1.intersects_with_margin(&b2, margin) {
            return smallvec![];
        }

        if arc1.is_circular() && arc2.is_circular() {
            return intersect_circles(&arc1, &arc2);
        }

        // Map the better-conditioned (less eccentric) ellipse to the canonical unit circle
        // so high-aspect-ratio ellipses don't stretch the quartic coefficients unnecessarily.
        let min1 = arc1.radii.x.abs().min(arc1.radii.y.abs());
        let max1 = arc1.radii.x.abs().max(arc1.radii.y.abs());
        let min2 = arc2.radii.x.abs().min(arc2.radii.y.abs());
        let max2 = arc2.radii.x.abs().max(arc2.radii.y.abs());
        if min1 == 0.0 || min2 == 0.0 {
            return smallvec![];
        }

        if max2 / min2 < max1 / min1 {
            intersect_elliptical_arcs(&arc2, &arc1)
                .into_iter()
                .map(|(t2, t1)| (t1, t2))
                .collect()
        } else {
            intersect_elliptical_arcs(&arc1, &arc2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{
        curves::ArcFlags,
        primitives::{point, vector},
        traits::Transformable,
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

    #[hegel::test]
    fn arc_bezier_intersections_rejects_near_miss_false_positive(tc: hegel::TestCase) {
        use core::f64::consts::{FRAC_PI_2, PI};

        use hegel::generators as gs;

        use crate::geom::test_generators::coord;

        match tc.draw(gs::integers::<u8>().min_value(0).max_value(2)) {
            0 => {
                // Tangent-parallel `Arc × Cubic` separated outward by `gap ∈ [1e-9, 1e-3] * r`.
                tc.event("near_miss/arc_cubic_radial");
                let r = tc.draw(coord(1.0, 50.0));
                let gap = r * 10.0_f64.powf(tc.draw(coord(-9.0, -3.0)));
                let rot = Angle::radians(tc.draw(coord(0.0, TAU)));
                let tx = tc.draw(coord(-100.0, 100.0));
                let ty = tc.draw(coord(-100.0, 100.0));
                let xform = Transform::rotation(rot).then_translate(vector(tx, ty));

                let arc = Arc {
                    center: Point::zero(),
                    radii: vector(r, r),
                    start_angle: Angle::radians(-PI * 0.25),
                    sweep_angle: Angle::radians(PI * 0.5),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc()
                .transformed(&xform);

                let x = r + gap;
                let span = r * 0.6;
                let cbs = CubicBezierSegment {
                    from: point(x, -span),
                    ctrl1: point(x, -span / 3.0),
                    ctrl2: point(x, span / 3.0),
                    to: point(x, span),
                }
                .transformed(&xform);

                let hits = arc.intersections(&cbs);
                assert!(
                    hits.is_empty(),
                    "near-miss gap={gap:e} (r={r}) produced false positive {hits:?}"
                );
            }
            1 => {
                // Far-from-origin (`offset ∈ [1, 1e9]`) `Arc × Line` crossing cleanly past the
                // arc's endpoints: transverse snap must stay O(δ), not O(√δ).
                tc.event("near_miss/arc_line_far_endpoint");
                let r = tc.draw(coord(0.5, 20.0));
                let offset = 10.0_f64.powf(tc.draw(coord(0.0, 9.0)));
                let roundoff = UNIT_FRAME_ROUNDOFF * (offset + r);
                // Stay well above the linear O(δ) roundoff band (and below the O(√δ) band).
                let min_gap = (20.0 * roundoff).max(1e-7 * r);
                let gap = r * 10.0_f64.powf(tc.draw(coord((min_gap / r).log10(), -2.0)));
                let rot = Angle::radians(tc.draw(coord(0.0, TAU)));
                let xform = Transform::rotation(rot).then_translate(vector(offset, offset));

                let arc = Arc {
                    center: Point::zero(),
                    radii: vector(r, r),
                    start_angle: Angle::zero(),
                    sweep_angle: Angle::radians(PI),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc()
                .transformed(&xform);
                let line = LineSegment {
                    from: point(-2.0 * r, -gap),
                    to: point(2.0 * r, -gap),
                }
                .transformed(&xform);

                let hits = arc.intersections(&line);
                assert!(
                    hits.is_empty(),
                    "far-endpoint arc×line miss (offset={offset:e}, gap={gap:e}, r={r}) gave {hits:?}"
                );
            }
            _ => {
                // High-radius-ratio (`r_big ∈ [1e2, 1e6] * r_small`) `Arc × Arc` (including exact
                // semicircles) crossing cleanly past `small`'s start endpoint.
                tc.event("near_miss/circle_circle_endpoint");
                let r_small = tc.draw(coord(0.5, 5.0));
                let ratio = 10.0_f64.powf(tc.draw(coord(2.0, 6.0)));
                let r_big = r_small * ratio;
                let big_sweep = if tc.draw(gs::booleans()) {
                    PI
                } else {
                    tc.draw(coord(0.3, PI - 0.3))
                };
                let rot = Angle::radians(tc.draw(coord(0.0, TAU)));
                let xform = Transform::rotation(rot);

                let big = Arc {
                    center: point(-r_big, 0.0),
                    radii: vector(r_big, r_big),
                    start_angle: Angle::radians(-0.5 * big_sweep),
                    sweep_angle: Angle::radians(big_sweep),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc()
                .transformed(&xform);
                // Anchor `small` to `big.to_arc()`'s actual midpoint and tangent so any SVG F.6.5
                // semicircle center drift from rotating `big` does not turn the miss into a hit.
                let big_arc = big.to_arc();
                let mag = big_arc.sweep_angle.radians.abs();
                let sin_factor = if (mag - PI).abs() <= SQRT_EPSILON {
                    1.0
                } else {
                    mag.sin().abs().max(SQRT_EPSILON)
                };
                let min_ang = (20.0 * UNIT_FRAME_ROUNDOFF * ratio / sin_factor).max(1e-7);
                if min_ang >= 1e-2 {
                    return;
                }
                let ang_gap = 10.0_f64.powf(tc.draw(coord(min_ang.log10(), -2.0)));
                let mid = big_arc.sample(0.5);
                let tan = big_arc.derivative(0.5).normalize();
                let tan_angle = tan.y.atan2(tan.x);
                let small_center = mid + tan * r_small;
                let small = Arc {
                    center: small_center,
                    radii: vector(r_small, r_small),
                    start_angle: Angle::radians(tan_angle - PI + ang_gap),
                    sweep_angle: Angle::radians(FRAC_PI_2),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc();

                let hits = big.intersections(&small);
                assert!(
                    hits.is_empty(),
                    "circle×circle endpoint miss (ratio={ratio:e}, ang_gap={ang_gap:e}, sweep={big_sweep}) gave {hits:?}"
                );
            }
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
