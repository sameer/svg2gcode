//! Elliptical and circular arc intersections with lines, Béziers, and arcs.
//!
//! Uses a canonical unit-circle transform to reduce `Arc × Line` to a chord equation,
//! `Arc × Quad`/`Arc × Cubic` to a degree-4/degree-6 Bernstein polynomial, and elliptical
//! `Arc × Arc` to an exact quartic via the Weierstrass (tangent half-angle) substitution.
//!
//! <https://en.wikipedia.org/wiki/Tangent_half-angle_substitution>

use smallvec::{SmallVec, smallvec};

use super::{
    Intersections,
    bezier::{
        BezierCurve, DdBezierCtrl, enforce_bezout_bound, initial_ctrl_errors, split_ctrl_errors,
    },
    blended_endpoint_scale, clean_intersections, local_pair_roundoff, pair_world_scale,
};
use crate::geom::{
    EPS_POW_2_3, EPS_POW_3_4, NORMAL_SQUARE_FLOOR, PAIR_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{
        CubicBezierSegment, DoubleDoubleArc, DoubleDoubleArcFrame, LineSegment,
        QuadraticBezierSegment, SvgArc, polish_curve_pair_with_deriv, project_point_onto_curve,
        roots::{
            bernstein_mul, eval_bernstein, solve_bernstein_non_crossing_extrema,
            solve_bernstein_on_unit_interval, solve_cubic, solve_cubic_on, solve_quartic,
            solve_quartic_on,
        },
    },
    primitives::{
        Box2D, DoubleDouble, Point, Scalar, Vec2, Vector, diff_of_products, sum_of_products,
    },
    traits::{BoundingBox, ParamCurve},
};

/// Canonical-space position roundoff (`4·ε`) when mapping `f64` arc or Bézier coordinates
/// into the canonical `UnitCircleFrame`.
const UNIT_FRAME_ROUNDOFF: f64 = 4.0 * f64::EPSILON;

/// Upper sanity cap (`1e-6`, 1 ppm of radius) on canonical-space roundoff and world-space center
/// drift so extreme `coord_scale / min_radius` or `1 / sin(sweep)` ratios never inflate tolerances.
const MAX_ROUNDOFF_FRACTION: f64 = 1e-6;

/// Coordinate transformation mapping world space into the canonical unit-circle space of an
/// ellipse in ~106-bit [`DoubleDouble`], coupled with the angular bounds and analytical roundoff
/// of the arc.
struct UnitCircleFrame {
    center: Vec2<DoubleDouble>,
    rx: DoubleDouble,
    ry: DoubleDouble,
    inv_rx: DoubleDouble,
    inv_ry: DoubleDouble,
    sin_phi: DoubleDouble,
    cos_phi: DoubleDouble,
    start_angle: DoubleDouble,
    sweep_angle: DoubleDouble,
    from: Point,
    to: Point,
    /// ~106-bit [`DoubleDouble`] world-space evaluation roundoff of `center` and `radii`.
    dd_world_err: f64,
    /// Interior world-space center-reconstruction roundoff from `f64` input quantization of
    /// `from`/`to` (capped at `MAX_ROUNDOFF_FRACTION * min_radius`). Zero at exact endpoints.
    center_roundoff: f64,
    /// Analytical canonical-space position roundoff: combines `f64` input quantization of the
    /// arc's endpoints (`UNIT_FRAME_ROUNDOFF * endpoint_scale / min_radius`) with ~106-bit
    /// [`DoubleDouble`] evaluation roundoff of `center` and `max_radius`, capped at
    /// `MAX_ROUNDOFF_FRACTION`.
    unit_roundoff: f64,
}

/// Candidate curve-arc contact in canonical unit-circle coordinates paired with its world-space
/// point, tangent, and verification tolerances.
struct UnitContact {
    canon_pt: Vec2<DoubleDouble>,
    u: f64,
    world_pt: Point,
    deriv: Vector,
    radial_tol: f64,
    snap_tol: f64,
}

impl UnitCircleFrame {
    fn from_arc(arc: &DoubleDoubleArc) -> Self {
        let rx = arc.radii.x.abs();
        let ry = arc.radii.y.abs();
        let min_radius = rx.min(ry).to_f64();
        let max_radius = rx.max(ry).to_f64();
        let endpoint_scale = arc.from.max_abs().max(arc.to.max_abs());
        let dd_coord_scale = arc.center.x.abs().max(arc.center.y.abs()).to_f64() + max_radius;
        let dd_world_err = DoubleDouble::EPSILON.mul_pow2(64.0).to_f64() * dd_coord_scale;
        let ep_roundoff = UNIT_FRAME_ROUNDOFF * (endpoint_scale / min_radius).max(1.0);
        let dd_roundoff = dd_world_err / min_radius;
        // Precondition (`classify_svg_arc`): curved arcs always have strictly positive radii.
        let unit_roundoff = ep_roundoff.max(dd_roundoff).min(MAX_ROUNDOFF_FRACTION);
        let sweep_mag = arc.sweep_angle.to_f64().abs();
        let sin_factor = if (sweep_mag - core::f64::consts::PI).abs() <= SQRT_EPSILON {
            1.0
        } else {
            sweep_mag.sin().abs().max(SQRT_EPSILON)
        };
        let center_roundoff = (UNIT_FRAME_ROUNDOFF * endpoint_scale / sin_factor)
            .min(MAX_ROUNDOFF_FRACTION * min_radius);
        Self {
            center: arc.center,
            rx,
            ry,
            inv_rx: DoubleDouble::ONE / rx,
            inv_ry: DoubleDouble::ONE / ry,
            sin_phi: arc.sin_phi,
            cos_phi: arc.cos_phi,
            start_angle: arc.start_angle,
            sweep_angle: arc.sweep_angle,
            from: arc.from,
            to: arc.to,
            dd_world_err,
            center_roundoff,
            unit_roundoff,
        }
    }

    #[inline]
    fn unmap_coords(&self, canon: Vec2<DoubleDouble>) -> Vec2<DoubleDouble> {
        let local_x = self.rx * canon.x;
        let local_y = self.ry * canon.y;
        Vec2::new(
            self.center.x + (self.cos_phi * local_x - self.sin_phi * local_y),
            self.center.y + (self.sin_phi * local_x + self.cos_phi * local_y),
        )
    }

    #[inline]
    fn sample_world_and_deriv_dd(
        &self,
        t: DoubleDouble,
    ) -> (Vec2<DoubleDouble>, Vec2<DoubleDouble>) {
        let angle = self.start_angle + self.sweep_angle * t;
        let (sin_a, cos_a) = angle.sin_cos();
        let pos = self.unmap_coords(Vec2::new(cos_a, sin_a));
        let dx = -self.rx * sin_a;
        let dy = self.ry * cos_a;
        let deriv = Vec2::new(
            self.cos_phi * dx - self.sin_phi * dy,
            self.sin_phi * dx + self.cos_phi * dy,
        )
        .scale(self.sweep_angle);
        (pos, deriv)
    }

    /// Canonical-space roundoff from a propagated world-space quantization error `world_err`
    /// (`1 ULP` of the curve's active control polygon): scales by `4 / min(rx, ry)` matching
    /// `UNIT_FRAME_ROUNDOFF` without overflowing on subnormal radii.
    #[inline]
    fn world_err_roundoff(&self, world_err: f64) -> f64 {
        let min_r = self.rx.min(self.ry).to_f64();
        let scaled = if self.inv_rx.is_finite() && self.inv_ry.is_finite() {
            (4.0 * world_err) * self.inv_rx.max(self.inv_ry).to_f64()
        } else {
            (4.0 * world_err) / min_r
        };
        self.unit_roundoff.max(scaled).min(MAX_ROUNDOFF_FRACTION)
    }

    #[inline]
    fn map_vector(&self, v: Vec2<DoubleDouble>) -> Vec2<DoubleDouble> {
        let rx_proj = self.cos_phi * v.x + self.sin_phi * v.y;
        let ry_proj = self.cos_phi * v.y - self.sin_phi * v.x;
        let x = if self.inv_rx.is_finite() {
            rx_proj * self.inv_rx
        } else {
            rx_proj / self.rx
        };
        let y = if self.inv_ry.is_finite() {
            ry_proj * self.inv_ry
        } else {
            ry_proj / self.ry
        };
        Vec2::new(x, y)
    }

    #[inline]
    fn map_coords(&self, pt: Vec2<DoubleDouble>) -> Vec2<DoubleDouble> {
        self.map_vector(pt - self.center)
    }

    /// Analytical canonical-space roundoff for world-space `f64` coordinates of magnitude
    /// `world_scale`: isotropic `f64` input quantization `O(ε · world_scale)` amplifies by the
    /// canonical map's operator norm `‖M‖₂ = 1 / min(rx, ry)` along the minor axis.
    #[inline]
    fn world_scale_roundoff(&self, world_scale: f64) -> f64 {
        let min_r = self.rx.min(self.ry).to_f64();
        let ratio = if self.inv_rx.is_finite() && self.inv_ry.is_finite() {
            world_scale * self.inv_rx.max(self.inv_ry).to_f64()
        } else {
            world_scale / min_r
        };
        self.unit_roundoff
            .max(UNIT_FRAME_ROUNDOFF * ratio.max(1.0))
            .min(MAX_ROUNDOFF_FRACTION)
    }

    /// Analytical angular uncertainty on the unit circle for a radial perturbation of
    /// `self.unit_roundoff`: `arccos(1 - δ) ≈ √(2δ)`.
    #[inline]
    fn angle_snap_radians(&self) -> f64 {
        (2.0 * self.unit_roundoff).sqrt()
    }

    /// World-space endpoint-quantization drift of this arc at parameter `t ∈ [0, 1]`:
    /// equals `UNIT_FRAME_ROUNDOFF * from_scale` at `t = 0` and `UNIT_FRAME_ROUNDOFF * to_scale`
    /// at `t = 1` (where SVG endpoints are exact), ramping with chord-angle factor
    /// `min(t, 1 - t) · |sweep| <= 1` toward `self.center_roundoff` in the interior.
    #[inline]
    fn center_roundoff_at(&self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        let ep_blend = blended_endpoint_scale(self.from, self.to, t);
        let sweep_mag = self.sweep_angle.to_f64().abs();
        let interior = (t.min(1.0 - t) * sweep_mag).min(1.0);
        let min_r = self.rx.min(self.ry).to_f64();
        (UNIT_FRAME_ROUNDOFF * ep_blend)
            .max((interior * self.center_roundoff).min(MAX_ROUNDOFF_FRACTION * min_r))
    }

    /// Converts a canonical-space point in ~106-bit [`DoubleDouble`] into `(t, snapped)` on the
    /// arc using an explicit angular endpoint allowance `snap_radians`, where `snapped == true`
    /// indicates `canonical_point` fell outside `[0, |sweep|]` and was clamped to `t = 0` or `1`.
    fn unit_point_to_param_dd(
        &self,
        canonical_point: Vec2<DoubleDouble>,
        snap_radians: f64,
    ) -> Option<(DoubleDouble, bool)> {
        // Precondition (`classify_svg_arc`): curved arcs always have finite `|sweep| >= √ε`.
        let total_sweep = self.sweep_angle.abs();
        // Cap endpoint snap to half the arc's own sweep so tiny arcs cannot absorb hits
        // orders of magnitude past their endpoints.
        let snap = DoubleDouble::from_f64(snap_radians.min(total_sweep.to_f64() * 0.5));
        let point_angle = canonical_point.y.atan2(canonical_point.x);

        // Measure the angular offset from start_angle in the direction of sweep in `[0, 2π)`.
        let mut angular_offset = if self.sweep_angle >= DoubleDouble::ZERO {
            point_angle - self.start_angle
        } else {
            self.start_angle - point_angle
        };
        while angular_offset < DoubleDouble::ZERO {
            angular_offset = angular_offset + DoubleDouble::TAU;
        }
        while angular_offset >= DoubleDouble::TAU {
            angular_offset = angular_offset - DoubleDouble::TAU;
        }

        // If the point falls in the complementary gap `(total_sweep, 2π)`, snap to `start` (0)
        // only when it is closer to `2π` than to `total_sweep` (preventing `t = 1` on a
        // nearly-full `2π - δ` arc from wrapping back to `t = 0`).
        if angular_offset > total_sweep {
            let dist_to_end = angular_offset - total_sweep;
            let dist_to_start = DoubleDouble::TAU - angular_offset;
            if dist_to_start <= snap && dist_to_start < dist_to_end {
                Some((DoubleDouble::ZERO, true))
            } else if dist_to_end <= snap {
                Some((DoubleDouble::ONE, true))
            } else {
                None
            }
        } else {
            Some(((angular_offset / total_sweep).clamp_unit(), false))
        }
    }

    fn unit_point_to_param_with_snap(
        &self,
        canonical_point: Vec2<DoubleDouble>,
        snap_radians: f64,
    ) -> Option<f64> {
        self.unit_point_to_param_dd(canonical_point, snap_radians)
            .map(|(t, _)| t.to_f64())
    }

    /// Verifies that canonical-space candidate `contact` lies on this unit-circle arc within
    /// radial tolerance `contact.radial_tol`, crossing-angle-scaled angular snap
    /// `<= contact.snap_tol`, and world-space Euclidean quantization tolerance (eliminating
    /// `rx / ry` anisotropy amplification on high-aspect ellipses), returning `(t_arc, u)` on
    /// success. When `contact.canon_pt` lies past the arc's sweep and snaps to `from`/`to`,
    /// projects that arc endpoint onto the other curve via `project_endpoint` (closing
    /// `ULP / sin θ` grazing overhang along `curve`) before verifying world-space distance.
    fn verify_unit_contact(
        &self,
        contact: &UnitContact,
        project_endpoint: impl FnOnce(Point, f64) -> (f64, Point),
        curve_err_and_deriv: impl Fn(f64) -> (f64, f64),
    ) -> Option<(f64, f64)> {
        let &UnitContact {
            canon_pt,
            u: u_f64,
            world_pt,
            deriv,
            radial_tol,
            snap_tol,
        } = contact;
        let radial_err = (canon_pt.length() - DoubleDouble::ONE).abs().to_f64();
        if radial_err > radial_tol {
            return None;
        }
        let deriv_len = deriv.length();
        let cp_f64 = canon_pt.to_point();
        // Crossing angle `sin(θ)` between the curve tangent and the unit-circle tangent equals
        // `|unit_deriv · radial_normal|`; angular uncertainty is linear (`2·δ / sin θ` for two
        // curves each perturbed by `δ`) for transverse crossings and `√(2δ)` at tangency.
        let sin_theta = if deriv_len > 0.0 {
            (deriv.dot(cp_f64.to_vector()) / deriv_len).abs().min(1.0)
        } else {
            0.0
        };
        let angle_snap = if sin_theta > SQRT_EPSILON {
            (2.0 * radial_tol / sin_theta).min(snap_tol)
        } else {
            snap_tol
        };
        let (t_dd, snapped) = self.unit_point_to_param_dd(canon_pt, angle_snap)?;
        let (sin_a, cos_a) = (self.start_angle + self.sweep_angle * t_dd).sin_cos();
        let canon_arc_pt = Vec2::new(cos_a, sin_a);
        if (canon_pt - canon_arc_pt).square_length().to_f64() > angle_snap * angle_snap {
            return None;
        }
        let world_tol_for = |u: f64, p1: Point, p2: Point| {
            let (curve_err, curve_deriv_len) = curve_err_and_deriv(u);
            let u_quant = if u > 0.0 && u < 1.0 && curve_deriv_len.is_finite() {
                f64::EPSILON * u * curve_deriv_len
            } else {
                0.0
            };
            4.0 * local_pair_roundoff(p1, p2) + 32.0 * curve_err + self.dd_world_err + u_quant
        };
        if snapped {
            let ep = if t_dd == DoubleDouble::ZERO {
                self.from
            } else {
                self.to
            };
            let (u_ep, ep_pt) = project_endpoint(ep, u_f64);
            let d_world = (world_pt - ep).length();
            let d_ep = (ep_pt - ep).length();
            let (u_best, best_pt, best_dist) = if d_ep <= d_world {
                (u_ep, ep_pt, d_ep)
            } else {
                (u_f64, world_pt, d_world)
            };
            if best_dist > world_tol_for(u_best, best_pt, ep) {
                return None;
            }
            Some((t_dd.to_f64(), u_best))
        } else {
            let mut best_t = t_dd;
            let mut best_pt = self.unmap_coords(canon_arc_pt).to_point();
            let mut best_dist = (world_pt - best_pt).length();
            let world_tol = |t: DoubleDouble, p: Point| {
                world_tol_for(u_f64, world_pt, p).max(self.center_roundoff_at(t.to_f64()))
            };
            if best_dist > world_tol(best_t, best_pt) {
                // On high-aspect ellipses (`rx >> ry`), canonical radial projection slides
                // tangentially by up to `O(rx / ry)` relative to the world-space normal; polish
                // `t` in world space before rejecting.
                let (proj_t, proj_pos, proj_dist) = project_point_onto_curve(
                    |t_eval| self.sample_world_and_deriv_dd(t_eval),
                    Vec2::from_point(world_pt),
                    best_t,
                );
                if proj_dist.to_f64() < best_dist {
                    best_t = proj_t;
                    best_pt = proj_pos.to_point();
                    best_dist = (world_pt - best_pt).length();
                }
                if best_dist > world_tol(best_t, best_pt) {
                    return None;
                }
            }
            Some((best_t.to_f64(), u_f64))
        }
    }

    /// Finds the t-parameterized intersections of the given world-space line segment
    /// with the arc in ~106-bit [`DoubleDouble`], returning pairs `(t_arc, u_segment)`.
    fn intersect_world_line(&self, segment: &LineSegment) -> SmallVec<[(f64, f64); 2]> {
        let from = self.map_coords(Vec2::from_point(segment.from));
        let to = self.map_coords(Vec2::from_point(segment.to));
        let seg_err = [
            f64::EPSILON * segment.from.max_abs(),
            f64::EPSILON * segment.to.max_abs(),
        ];
        let seg_world_scale = segment.from.max_abs().max(segment.to.max_abs());
        let seg_deriv_len = (segment.to - segment.from).length();
        let seg_canon_scale = from
            .x
            .abs()
            .max(from.y.abs())
            .max(to.x.abs())
            .max(to.y.abs())
            .to_f64()
            .max(1.0);
        let radial_tol = self
            .world_scale_roundoff(seg_world_scale)
            .max(UNIT_FRAME_ROUNDOFF * seg_canon_scale)
            .min(MAX_ROUNDOFF_FRACTION);
        let snap_tol = (2.0 * radial_tol).sqrt();
        let line_dir = (to - from).to_vec();
        Self::intersect_unit_circle_line(from, to, radial_tol, snap_tol)
            .into_iter()
            .filter_map(|u| {
                let canonical_point = from.lerp(to, u);
                let u_f64 = u.to_f64();
                let world_pt = segment.sample(u_f64);
                self.verify_unit_contact(
                    &UnitContact {
                        canon_pt: canonical_point,
                        u: u_f64,
                        world_pt,
                        deriv: line_dir,
                        radial_tol,
                        snap_tol,
                    },
                    |ep, u_init| {
                        let a = Vec2::<DoubleDouble>::from_point(segment.from);
                        let b = Vec2::<DoubleDouble>::from_point(segment.to);
                        let v = b - a;
                        let len = v.length();
                        let ep_dd = Vec2::<DoubleDouble>::from_point(ep);
                        let u_ep = if len > DoubleDouble::ZERO && len.is_finite() {
                            let dir = Vec2::new(v.x / len, v.y / len);
                            ((ep_dd - a).dot(dir) / len).clamp_unit().to_f64()
                        } else {
                            u_init
                        };
                        (u_ep, segment.sample(u_ep))
                    },
                    |u_eval| (eval_bernstein(&seg_err, u_eval), seg_deriv_len),
                )
            })
            .collect()
    }

    /// Finds intersections of the unit circle with a canonical-space line segment in ~106-bit
    /// [`DoubleDouble`], returning segment parameters `u ∈ [0, 1]`.
    fn intersect_unit_circle_line(
        line_start: Vec2<DoubleDouble>,
        line_end: Vec2<DoubleDouble>,
        radial_tol: f64,
        snap_tol: f64,
    ) -> SmallVec<[DoubleDouble; 2]> {
        let line_dir = line_end - line_start;
        let seg_len = line_dir.length();
        if seg_len == DoubleDouble::ZERO || !seg_len.is_finite() {
            return smallvec![];
        }
        let dir = Vec2::new(line_dir.x / seg_len, line_dir.y / seg_len);

        let s_closest = -line_start.dot(dir);
        let u_closest = s_closest / seg_len;
        let closest_pt = if u_closest.is_finite() {
            line_start.lerp(line_end, u_closest)
        } else {
            line_start + dir.scale(s_closest)
        };
        let closest_res = closest_pt.unit_circle_residual();
        // Unit circle is x² + y² = 1; `(1 + δ)² - 1 ≈ 2δ` for radial roundoff `δ`.
        let radial_tol_dd = DoubleDouble::from_f64(radial_tol);
        if closest_res > radial_tol_dd.mul_pow2(2.0) {
            return smallvec![];
        }

        let half_chord_len = (-closest_res).max(DoubleDouble::ZERO).sqrt();
        let u_line_intersections: SmallVec<[DoubleDouble; 2]> = if half_chord_len <= radial_tol_dd {
            // Line is tangent to the unit circle.
            smallvec![u_closest]
        } else {
            // Line is secant; Citardauq's formula avoids cancellation when `|s_closest| ≈ half_chord_len`
            // (which only occurs for `|line_start| <= 3`, where `c` is strictly finite).
            let s_big = if s_closest >= DoubleDouble::ZERO {
                s_closest + half_chord_len
            } else {
                s_closest - half_chord_len
            };
            let c = line_start.unit_circle_residual();
            let s_small = if c.is_finite() {
                c / s_big
            } else if s_closest >= DoubleDouble::ZERO {
                s_closest - half_chord_len
            } else {
                s_closest + half_chord_len
            };
            let u1 = s_small / seg_len;
            let u2 = s_big / seg_len;
            if u1 <= u2 {
                smallvec![u1, u2]
            } else {
                smallvec![u2, u1]
            }
        };

        let u_tol = DoubleDouble::from_f64((snap_tol / seg_len.to_f64()).min(0.5));
        let lo = -u_tol;
        let hi = DoubleDouble::ONE + u_tol;
        u_line_intersections
            .into_iter()
            .filter(|&u| u >= lo && u <= hi)
            .map(|u| u.clamp(DoubleDouble::ZERO, DoubleDouble::ONE))
            .collect()
    }

    /// Polishes a candidate intersection parameter `u` of a canonical-space Bézier `ctrl`
    /// with the unit circle `f(u) = |b(u)|² - 1 = 0` via strictly monotone damped 1D polishing
    /// in ~106-bit [`DoubleDouble`], returning `(u, b(u), b'(u))` from a single de Casteljau pass.
    fn refine_unit_bezier_intersection(
        ctrl: &DdBezierCtrl,
        u_init: DoubleDouble,
    ) -> (DoubleDouble, Vec2<DoubleDouble>, Vec2<DoubleDouble>) {
        const MAX_ITERS: usize = 16;
        const F_TOL: DoubleDouble = DoubleDouble::EPSILON.mul_pow2(2.0);
        let tight = <DoubleDouble as Scalar>::TIGHT_TOL;
        let mut u = u_init.clamp(DoubleDouble::ZERO, DoubleDouble::ONE);
        let (mut pt, mut derivative) = ctrl.eval_and_deriv(u);
        let mut f_u = pt.unit_circle_residual();

        for _ in 0..MAX_ITERS {
            if f_u.abs() <= F_TOL {
                break;
            }
            let f_u_deriv = pt.dot(derivative).mul_pow2(2.0);
            let deriv_scale = pt.length() * derivative.length();
            if !f_u_deriv.is_finite()
                || f_u_deriv.abs() <= tight * deriv_scale.max(DoubleDouble::ONE)
            {
                break;
            }

            let raw_step = f_u / f_u_deriv;
            if !raw_step.is_finite() {
                break;
            }

            let mut step = raw_step.clamp(-DoubleDouble::ONE, DoubleDouble::ONE);
            let mut accepted = false;
            for _ in 0..8 {
                let u_try = (u - step).clamp(DoubleDouble::ZERO, DoubleDouble::ONE);
                let (pt_try, deriv_try) = ctrl.eval_and_deriv(u_try);
                let f_try = pt_try.unit_circle_residual();
                if f_try.abs() < f_u.abs() {
                    let moved = (u_try - u).abs();
                    u = u_try;
                    pt = pt_try;
                    derivative = deriv_try;
                    f_u = f_try;
                    accepted = true;
                    if moved < DoubleDouble::from_f64(f64::EPSILON) {
                        return (u, pt, derivative);
                    }
                    break;
                }
                step = step.mul_pow2(0.5);
            }
            if !accepted {
                break;
            }
        }
        (u, pt, derivative)
    }
}

/// Recursive unit-circle Bézier solver in ~106-bit [`DoubleDouble`]: zooms into `[-1, 1]²` via
/// de Casteljau halving when `bezier_scale > 16` so extreme coordinates stay well-conditioned
/// and overflow-free, propagating per-control-point `f64` input quantization `ctrl_err` so
/// zooming into a small endpoint of a huge curve shrinks `radial_tol` accurately while retaining
/// exact midpoint cancellation bounds.
fn intersect_unit_circle_bezier<C: BezierCurve>(
    to_unit: &UnitCircleFrame,
    curve: &C,
    ctrl: &DdBezierCtrl,
    ctrl_err: &[f64],
    depth: u8,
) -> SmallVec<[(f64, f64); 3]> {
    const MAX_ZOOM_DEPTH: u8 = 16;
    const MAX_ZOOM_SCALE: f64 = 16.0;
    let ctrl_slice = ctrl.as_slice();
    let bx: SmallVec<[DoubleDouble; 4]> = ctrl_slice.iter().map(|p| p.x).collect();
    let by: SmallVec<[DoubleDouble; 4]> = ctrl_slice.iter().map(|p| p.y).collect();
    let bezier_scale = bx
        .iter()
        .chain(&by)
        .fold(1.0_f64, |acc, v| acc.max(v.abs().to_f64()));
    let max_ctrl_err = ctrl_err.iter().copied().fold(0.0_f64, f64::max);
    let radial_tol = to_unit
        .world_err_roundoff(max_ctrl_err)
        .max(UNIT_FRAME_ROUNDOFF * bezier_scale)
        .min(MAX_ROUNDOFF_FRACTION);

    let mut min_pt = Point::new(f64::INFINITY, f64::INFINITY);
    let mut max_pt = Point::new(f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in ctrl_slice {
        let pt = p.to_point();
        min_pt = min_pt.min(pt);
        max_pt = max_pt.max(pt);
    }
    let unit_box = Box2D::new(Point::new(-1.0, -1.0), Point::new(1.0, 1.0));
    if !Box2D::new(min_pt, max_pt).intersects_with_margin(&unit_box, radial_tol) {
        return smallvec![];
    }
    if depth < MAX_ZOOM_DEPTH && bezier_scale > MAX_ZOOM_SCALE {
        let (left_curve, right_curve) = curve.split(0.5);
        let (left, right) = ctrl.split_half();
        let (left_err, right_err) = split_ctrl_errors(curve, &left_curve, &right_curve, ctrl_err);
        return intersect_unit_circle_bezier(to_unit, &left_curve, &left, &left_err, depth + 1)
            .into_iter()
            .map(|(t, u)| (t, 0.5 * u))
            .chain(
                intersect_unit_circle_bezier(to_unit, &right_curve, &right, &right_err, depth + 1)
                    .into_iter()
                    .map(|(t, u)| (t, 0.5 + 0.5 * u)),
            )
            .collect();
    }

    // Express |b(u)|^2 - 1 = b_x(u)^2 + b_y(u)^2 - 1 directly in degree-4 (QBS) or
    // degree-6 (CBS) Bernstein basis.
    let bx2 = bernstein_mul(&bx, &bx);
    let by2 = bernstein_mul(&by, &by);
    let coeffs: SmallVec<[DoubleDouble; 7]> = bx2
        .iter()
        .zip(&by2)
        .map(|(&x2, &y2)| x2 + y2 - DoubleDouble::ONE)
        .collect();

    let snap_tol = (2.0 * radial_tol).sqrt();
    let endpoint_seeds = [
        (DoubleDouble::ZERO, ctrl.start()),
        (DoubleDouble::ONE, ctrl.end()),
    ]
    .into_iter()
    .filter(|&(_, pt)| (pt.length() - DoubleDouble::ONE).abs().to_f64() <= radial_tol)
    .map(|(end_u, _)| end_u);

    solve_bernstein_on_unit_interval(&coeffs)
        .into_iter()
        .chain(solve_bernstein_non_crossing_extrema(
            &coeffs,
            DoubleDouble::from_f64(radial_tol).mul_pow2(2.0),
        ))
        .chain(endpoint_seeds)
        .filter_map(|u_seed| {
            let (u_refined, canon_pt, deriv_dd) =
                UnitCircleFrame::refine_unit_bezier_intersection(ctrl, u_seed);
            let deriv = deriv_dd.to_vec();
            let u_f64 = u_refined.to_f64();
            let world_pt = curve.sample(u_f64);
            to_unit.verify_unit_contact(
                &UnitContact {
                    canon_pt,
                    u: u_f64,
                    world_pt,
                    deriv,
                    radial_tol,
                    snap_tol,
                },
                |ep, u_init| {
                    let u = u_init.clamp(0.0, 1.0);
                    let mut best_u = u;
                    let mut best_pt = curve.sample(u);
                    let mut best_dist = (best_pt - ep).length();
                    for (end_u, end_pt) in [(0.0, curve.start()), (1.0, curve.end())] {
                        let d_end = (end_pt - ep).length();
                        if d_end < best_dist {
                            best_dist = d_end;
                            best_u = end_u;
                            best_pt = end_pt;
                        }
                    }
                    let (proj_u, proj_pos, proj_dist) = project_point_onto_curve(
                        |u_eval| {
                            let p = curve.sample(u_eval);
                            let d = curve.derivative(u_eval);
                            (Vec2::from_point(p), Vec2::new(d.x, d.y))
                        },
                        Vec2::from_point(ep),
                        u,
                    );
                    if proj_dist < best_dist {
                        (proj_u, proj_pos.to_point())
                    } else {
                        (best_u, best_pt)
                    }
                },
                |u_eval| {
                    (
                        eval_bernstein(ctrl_err, u_eval),
                        curve.derivative(u_eval).length(),
                    )
                },
            )
        })
        .collect()
}

/// Classifies an [`SvgArc`] for intersection dispatch without computing `DoubleDouble::atan2`:
/// - Degenerate (non-finite coordinates/radii or zero chord): no intersections.
/// - Chord (`is_straight_line()` or zero-sagitta `|sweep| < √ε`, where `1 - cos(sweep/2) < ε/8`
///   matches `FlattenWithArcs` and the arc is indistinguishable from its chord in `f64`).
/// - Curved [`DoubleDoubleArcFrame`] ready for trig-free AABB / unit-circle hull pruning before
///   completing Step 4 (`atan2`) via [`DoubleDoubleArcFrame::into_double_double_arc`].
enum ArcFrameGeometry {
    Degenerate,
    Chord {
        seg: LineSegment,
        explicit_line: bool,
    },
    Frame(DoubleDoubleArcFrame),
}

fn classify_svg_arc_frame(arc: &SvgArc) -> ArcFrameGeometry {
    let seg = arc.baseline();
    if arc.is_straight_line() {
        return ArcFrameGeometry::Chord {
            seg,
            explicit_line: true,
        };
    }
    if let Some(frame) = arc.to_double_double_frame() {
        if frame.is_zero_sagitta_chord(arc.flags.large_arc) {
            return ArcFrameGeometry::Chord {
                seg,
                explicit_line: false,
            };
        }
        return ArcFrameGeometry::Frame(frame);
    }
    if arc.from.x.is_finite()
        && arc.from.y.is_finite()
        && arc.to.x.is_finite()
        && arc.to.y.is_finite()
        && arc.radii.x.is_finite()
        && arc.radii.y.is_finite()
        && arc.x_rotation.radians.is_finite()
    {
        ArcFrameGeometry::Chord {
            seg,
            explicit_line: false,
        }
    } else {
        ArcFrameGeometry::Degenerate
    }
}

/// Trig-free SVG F.6.5 center reconstruction roundoff matching [`UnitCircleFrame::from_arc`]
/// via the exact double-angle identity `|sin(sweep)| = 2 · sin(α_minor) · cos(α_minor)`.
fn frame_center_roundoff(frame: &DoubleDoubleArcFrame, coord_scale: f64) -> f64 {
    let sin_factor = if frame.cos_half_minor <= 0.5 * SQRT_EPSILON {
        1.0
    } else {
        let s = frame.scale.to_f64().min(1.0);
        (2.0 * s * frame.cos_half_minor).max(SQRT_EPSILON)
    };
    UNIT_FRAME_ROUNDOFF * coord_scale / sin_factor
}

/// Exact canonical-space convex-hull separation check using the already-computed ~106-bit
/// [`DoubleDoubleArcFrame`] (before running Step 4 `DoubleDouble::atan2`), returning `true`
/// only when the line segment (`is_line == true`) or Bézier control polygon (`pts`) is provably
/// disjoint from the unit-circle arc beyond the solver's own analytical `snap_tol` plus `f64`
/// projection roundoff.
fn frame_disjoint_from_hull(
    frame: &DoubleDoubleArcFrame,
    svg_arc: &SvgArc,
    pts: &[Point],
    is_line: bool,
) -> bool {
    let rx = frame.radii.x.to_f64();
    let ry = frame.radii.y.to_f64();
    let min_r = rx.min(ry);
    let max_r = rx.max(ry);
    let inv_rx = 1.0 / rx;
    let inv_ry = 1.0 / ry;
    if !inv_rx.is_finite() || !inv_ry.is_finite() || min_r <= 0.0 {
        return false;
    }
    let center = frame.center.to_point();
    let center_scale = center.max_abs();
    let endpoint_scale = svg_arc.from.max_abs().max(svg_arc.to.max_abs());
    let mut other_scale = 0.0_f64;
    for &p in pts {
        if !p.x.is_finite() || !p.y.is_finite() {
            return false;
        }
        other_scale = other_scale.max(p.max_abs());
    }

    let axis_aligned = svg_arc.x_rotation.radians == 0.0;
    let sin_phi = frame.sin_phi.to_f64();
    let cos_phi = frame.cos_phi.to_f64();

    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut canon_scale = 1.0_f64;
    let Some(u_pts): Option<SmallVec<[Vector; 4]>> = pts
        .iter()
        .map(|&p| {
            let d = p - center;
            let u = if axis_aligned {
                Vector::new(d.x * inv_rx, d.y * inv_ry)
            } else {
                Vector::new(
                    sum_of_products(cos_phi, d.x, sin_phi, d.y) * inv_rx,
                    diff_of_products(cos_phi, d.y, sin_phi, d.x) * inv_ry,
                )
            };
            if !u.x.is_finite() || !u.y.is_finite() {
                return None;
            }
            min_x = min_x.min(u.x);
            max_x = max_x.max(u.x);
            min_y = min_y.min(u.y);
            max_y = max_y.max(u.y);
            canon_scale = canon_scale.max(u.x.abs()).max(u.y.abs());
            Some(u)
        })
        .collect()
    else {
        return false;
    };

    // Analytical canonical margin matching `UnitCircleFrame`'s `snap_tol` (`√(2 · radial_tol)`)
    // plus worst-case `f64` projection error (`p - center_f64` scaled by `1 / min_r`).
    let ep_roundoff = UNIT_FRAME_ROUNDOFF * (endpoint_scale / min_r).max(1.0);
    let dd_roundoff =
        DoubleDouble::EPSILON.mul_pow2(64.0).to_f64() * ((center_scale + max_r) / min_r);
    let other_roundoff = UNIT_FRAME_ROUNDOFF * (other_scale / min_r).max(1.0);
    let radial_tol = ep_roundoff
        .max(dd_roundoff)
        .max(other_roundoff)
        .max(UNIT_FRAME_ROUNDOFF * canon_scale)
        .min(MAX_ROUNDOFF_FRACTION);
    // Worst-case `f64` canonical projection error: `<= 7.60·ε` per axis (`<= 10.75·ε` in 2D
    // Euclidean norm, dominated by `3 * UNIT_FRAME_ROUNDOFF = 12·ε`).
    let f64_map_err =
        3.0 * UNIT_FRAME_ROUNDOFF * (other_scale.max(center_scale) / min_r).max(canon_scale);
    let margin = (2.0 * radial_tol).sqrt() + 2.0 * f64_map_err;
    if !margin.is_finite() || margin >= 0.5 {
        return false;
    }
    let outer_sq = (1.0 + margin) * (1.0 + margin);
    let inner_sq = (1.0 - margin) * (1.0 - margin);

    // 1. Entire convex hull strictly inside the unit disk, or AABB disjoint from `[-1, 1]²`.
    if u_pts.iter().all(|u| u.square_length() < inner_sq)
        || max_x < -(1.0 + margin)
        || min_x > 1.0 + margin
        || max_y < -(1.0 + margin)
        || min_y > 1.0 + margin
    {
        return true;
    }

    // 2. For a line segment, also check exact segment-to-origin distance against `1 + margin`.
    if is_line && let [u0, u1] = u_pts.as_slice() {
        let dir = *u1 - *u0;
        let len_sq = dir.square_length();
        if len_sq >= NORMAL_SQUARE_FLOOR && len_sq.is_finite() {
            let t = (-u0.dot(dir) / len_sq).clamp(0.0, 1.0);
            let closest = *u0 + dir * t;
            if closest.square_length() > outer_sq {
                return true;
            }
        }
    }

    // 3. For a minor arc (`!large_arc && scale < 1`), every point on the arc lies inside the
    //    exact oriented box `p · arc_mid ∈ [cos_half_minor, 1]` and `p · c_hat ∈ [-s, s]`.
    if !svg_arc.flags.large_arc && frame.scale < DoubleDouble::ONE {
        let s = frame.scale.to_f64();
        let m = frame.arc_mid;
        let c = m.perp();
        let mut min_m = f64::INFINITY;
        let mut max_m = f64::NEG_INFINITY;
        let mut min_c = f64::INFINITY;
        let mut max_c = f64::NEG_INFINITY;
        for &u in &u_pts {
            let pm = u.dot(m);
            let pc = u.dot(c);
            min_m = min_m.min(pm);
            max_m = max_m.max(pm);
            min_c = min_c.min(pc);
            max_c = max_c.max(pc);
        }
        if max_m < frame.cos_half_minor - margin
            || min_m > 1.0 + margin
            || max_c < -(s + margin)
            || min_c > s + margin
        {
            return true;
        }
    }

    false
}

/// Conservative world-space AABB pre-check using [`SvgArc::fast_bounding_box`] (Thales' theorem
/// and ellipse operator norm, zero trig / zero `DoubleDouble`) before invoking
/// [`SvgArc::to_double_double_frame`]. Returns `true` whenever the boxes overlap within the
/// solver's exact upper-bound tolerance or any bound is non-finite.
fn fast_arc_boxes_overlap(arc: &SvgArc, b1: Box2D, b2: Box2D) -> bool {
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
    let raw_max_r = arc.radii.x.abs().max(arc.radii.y.abs());
    let r_bound = raw_max_r.max(0.5 * b1.width().max(b1.height()));
    // `2 * PAIR_ROUNDOFF_EPSILON * coord_scale` (`16ε · coord_scale`) strictly dominates both
    // `PAIR_ROUNDOFF_EPSILON * coord_scale` and `CROSS_ROUNDOFF_EPSILON * max_len` (`<= 12ε`).
    let margin = (MAX_ROUNDOFF_FRACTION * r_bound).max(2.0 * PAIR_ROUNDOFF_EPSILON * coord_scale);
    !margin.is_finite() || b1.intersects_with_margin(&b2, margin)
}

/// Shared `SvgArc × QuadraticBezierSegment` (degree 4) and `SvgArc × CubicBezierSegment`
/// (degree 6) intersection solver in canonical unit-circle Bernstein form in ~106-bit
/// [`DoubleDouble`].
fn intersect_arc_bezier<C: BezierCurve>(svg_arc: &SvgArc, curve: &C) -> SmallVec<[(f64, f64); 3]> {
    let b2 = curve.fast_bounding_box();
    if !svg_arc.is_straight_line()
        && !fast_arc_boxes_overlap(svg_arc, svg_arc.fast_bounding_box(), b2)
    {
        return smallvec![];
    }
    let ctrl_pts = curve.control_points();
    let frame = match classify_svg_arc_frame(svg_arc) {
        ArcFrameGeometry::Degenerate => return smallvec![],
        ArcFrameGeometry::Chord { seg, .. } => {
            return curve
                .intersections(&seg)
                .into_iter()
                .map(|(u, t)| (t, u))
                .collect();
        }
        ArcFrameGeometry::Frame(frame) => frame,
    };
    if frame_disjoint_from_hull(&frame, svg_arc, &ctrl_pts, false) {
        return smallvec![];
    }

    // Trig-free world-space AABB rejection (padded for SVG F.6.5 near-semicircle center drift)
    // before paying for `DoubleDouble::atan2`.
    let b1 = frame.bounding_box(*svg_arc);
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
    let max_r = frame.radii.x.abs().max(frame.radii.y.abs()).to_f64();
    let margin = (2.0 * frame_center_roundoff(&frame, coord_scale))
        .min(MAX_ROUNDOFF_FRACTION * max_r)
        .max(PAIR_ROUNDOFF_EPSILON * coord_scale);
    if !b1.intersects_with_margin(&b2, margin) {
        return smallvec![];
    }

    if !ctrl_pts.iter().all(|p| p.x.is_finite() && p.y.is_finite()) {
        return smallvec![];
    }
    let exact_arc = frame.into_double_double_arc(*svg_arc);
    let sweep = exact_arc.sweep_angle.to_f64();
    if !sweep.is_finite() {
        return smallvec![];
    }
    if sweep.abs() < SQRT_EPSILON {
        return curve
            .intersections(&svg_arc.baseline())
            .into_iter()
            .map(|(u, t)| (t, u))
            .collect();
    }
    let arc = exact_arc.to_arc();
    let to_unit = UnitCircleFrame::from_arc(&exact_arc);
    let ctrl = curve.map_dd_ctrl(|pt| to_unit.map_coords(Vec2::from_point(pt)));
    let ctrl_err = initial_ctrl_errors(curve);
    let raw = intersect_unit_circle_bezier(&to_unit, curve, &ctrl, &ctrl_err, 0);
    let results = clean_intersections(raw);
    enforce_bezout_bound(&arc, curve, results, 2 * C::DEGREE)
}

impl Intersections<LineSegment> for SvgArc {
    fn intersections(&self, line_seg: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        if !self.is_straight_line()
            && !fast_arc_boxes_overlap(self, self.fast_bounding_box(), line_seg.bounding_box())
        {
            return smallvec![];
        }
        let frame = match classify_svg_arc_frame(self) {
            ArcFrameGeometry::Degenerate => return smallvec![],
            ArcFrameGeometry::Chord { seg, .. } => return seg.intersections(line_seg),
            ArcFrameGeometry::Frame(frame) => frame,
        };
        if frame_disjoint_from_hull(&frame, self, &[line_seg.from, line_seg.to], true) {
            return smallvec![];
        }
        let exact_arc = frame.into_double_double_arc(*self);
        let sweep = exact_arc.sweep_angle.to_f64();
        if !sweep.is_finite() {
            return smallvec![];
        }
        if sweep.abs() < SQRT_EPSILON {
            return self.baseline().intersections(line_seg);
        }
        let to_unit = UnitCircleFrame::from_arc(&exact_arc);
        clean_intersections(to_unit.intersect_world_line(line_seg))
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

/// Finds the parameterized intersections of two world-space circular arcs.
fn intersect_circles(
    exact1: &DoubleDoubleArc,
    exact2: &DoubleDoubleArc,
) -> SmallVec<[(f64, f64); 3]> {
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
    let center1 = exact1.center;
    let center2 = exact2.center;
    let r1_dd = exact1.radii.x.abs();
    let r2_dd = exact2.radii.x.abs();
    let r1 = r1_dd.to_f64();
    let r2 = r2_dd.to_f64();

    // C1C2 — compute in ~106-bit `DoubleDouble` (already available from `exact1`/`exact2`) so
    // near-concentric equal circles (`|C2 - C1| << r`) do not suffer catastrophic cancellation
    // in `center2 - center1`, and rescale by `max(r1, r2, |C1C2|)` to prevent overflow/underflow.
    let baseline = center2 - center1;
    let center_dist_dd = baseline.length();
    let center_dist = center_dist_dd.to_f64();
    let r_min = r1.min(r2);
    let scale_dd = r1_dd.max(r2_dd).max(center_dist_dd);
    let scale = scale_dd.to_f64();
    if !scale.is_finite() {
        return smallvec![];
    }
    let to_unit1 = UnitCircleFrame::from_arc(exact1);
    let to_unit2 = UnitCircleFrame::from_arc(exact2);
    let pair_center_roundoff = to_unit1
        .center_roundoff
        .max(to_unit2.center_roundoff)
        .min(MAX_ROUNDOFF_FRACTION * r_min);
    let dd_world_err = to_unit1.dd_world_err.max(to_unit2.dd_world_err);
    let concentric_tol = pair_center_roundoff
        .max(EPS_POW_3_4 * r_min)
        .min(EPS_POW_2_3 * r_min);
    if center_dist <= concentric_tol {
        // Circles are concentric or identical
        return smallvec![];
    }
    let inv_scale = DoubleDouble::ONE / scale_dd;
    let (d_s, r1_s, r2_s) = if inv_scale.is_finite() {
        (
            center_dist_dd * inv_scale,
            r1_dd * inv_scale,
            r2_dd * inv_scale,
        )
    } else {
        (
            center_dist_dd / scale_dd,
            r1_dd / scale_dd,
            r2_dd / scale_dd,
        )
    };

    // Scale tangency margin by the smaller radius and true endpoint-derived center roundoff
    // rather than `r1 + r2`, so a huge-radius arc paired with a small circle cannot fabricate a
    // tangency across a multi-unit gap.
    let world_tangent_tol = (2.0 * pair_center_roundoff)
        .max(dd_world_err)
        .max(EPS_POW_2_3 * r_min);
    let tangent_margin = DoubleDouble::from_f64(world_tangent_tol) / scale_dd;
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
    let two_d_s = d_s.mul_pow2(2.0);
    let r1_minus_d1 = ((r2_s - delta) * (r2_s + delta)) / two_d_s;
    let r1_plus_d1 = ((d_s + r1_s - r2_s) * (d_s + r1_s + r2_s)) / two_d_s;
    let half_chord_s = (r1_minus_d1 * r1_plus_d1).max(DoubleDouble::ZERO).sqrt();
    // C1C2 / |C1C2|
    let baseline_unit_vector = Vec2::new(baseline.x / center_dist_dd, baseline.y / center_dist_dd);
    // Anchor M symmetrically at the midpoint when radii match, or from the smaller circle's
    // center so we step by O(min(r1, r2)) instead of O(max(r1, r2)).
    let chord_midpoint = if r1_s == r2_s {
        center1.midpoint(center2)
    } else if r2_s < r1_s {
        let d2_s = delta + r1_minus_d1;
        center2 - baseline_unit_vector.scale(d2_s * scale_dd)
    } else {
        let d1_s = r1_s - r1_minus_d1;
        center1 + baseline_unit_vector.scale(d1_s * scale_dd)
    };
    let half_chord_len = half_chord_s * scale_dd;
    // AM unit vector (perpendicular to baseline)
    let chord_norm_unit_vector = Vec2::new(-baseline_unit_vector.y, baseline_unit_vector.x);

    let candidate_points: SmallVec<[Vec2<DoubleDouble>; 2]> =
        if half_chord_len == DoubleDouble::ZERO {
            // Tangent when the chord has no length, the intersection points are coincident.
            smallvec![chord_midpoint]
        } else {
            let offset = chord_norm_unit_vector.scale(half_chord_len);
            // Circles intersect at two points (secant)
            smallvec![
                // A = M + AM
                chord_midpoint + offset,
                // B = M - AM
                chord_midpoint - offset,
            ]
        };

    // Analytical position uncertainty of the circle-circle intersection point `p`:
    // two circles each drifting by `pair_center_roundoff` give `δ_world = 2 · pair_center_roundoff`;
    // dividing by the exact crossing angle `sin(θ) = (d · half_chord) / (r1 · r2)` (from
    // `2 · Area(ΔC1 P C2) = d · h = r1 · r2 · sin θ`) amplifies transverse uncertainty linearly
    // (including for near-concentric circles where `d << r` and `h ≈ r`), transitioning smoothly
    // to `√(2 · unit_roundoff)` at tangency.
    let sin_theta = ((d_s * half_chord_s) / (r1_s * r2_s)).to_f64().min(1.0);
    let delta_world = 2.0 * pair_center_roundoff;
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

    let ep_point = |exact: &DoubleDoubleArc, t_dd: DoubleDouble| -> Vec2<DoubleDouble> {
        if t_dd == DoubleDouble::ZERO {
            Vec2::from_point(exact.from)
        } else if t_dd == DoubleDouble::ONE {
            Vec2::from_point(exact.to)
        } else {
            exact.sample(t_dd)
        }
    };
    let is_tangent = half_chord_len == DoubleDouble::ZERO;

    // Validate that the arcs themselves intersect, not just the circles, verifying snapped
    // endpoints and clamped tangencies in world space so a huge-radius arc's angular snap
    // cannot absorb a multi-unit miss across its complementary gap.
    clean_intersections(candidate_points.into_iter().filter_map(|p| {
        let (t_dd, snapped1) = to_unit1.unit_point_to_param_dd(to_unit1.map_coords(p), snap1)?;
        let (u_dd, snapped2) = to_unit2.unit_point_to_param_dd(to_unit2.map_coords(p), snap2)?;
        if !is_tangent && !snapped1 && !snapped2 {
            return Some((t_dd.to_f64(), u_dd.to_f64()));
        }
        let p1 = ep_point(exact1, t_dd);
        let p2 = ep_point(exact2, u_dd);
        let base_tol = local_pair_roundoff(p1.to_point(), p2.to_point()).max(dd_world_err);
        match (snapped1, snapped2) {
            (true, false) => {
                let u = project_endpoint_onto_arc(exact2, p1, u_dd.to_f64(), |u_val| {
                    base_tol.max(
                        to_unit2
                            .center_roundoff_at(u_val)
                            .min(MAX_ROUNDOFF_FRACTION * r_min),
                    )
                })?;
                Some((t_dd.to_f64(), u))
            }
            (false, true) => {
                let t = project_endpoint_onto_arc(exact1, p2, t_dd.to_f64(), |t_val| {
                    base_tol.max(
                        to_unit1
                            .center_roundoff_at(t_val)
                            .min(MAX_ROUNDOFF_FRACTION * r_min),
                    )
                })?;
                Some((t, u_dd.to_f64()))
            }
            (true, true) => {
                ((p1 - p2).length().to_f64() <= base_tol).then_some((t_dd.to_f64(), u_dd.to_f64()))
            }
            (false, false) => {
                let local_center_err = to_unit1
                    .center_roundoff_at(t_dd.to_f64())
                    .max(to_unit2.center_roundoff_at(u_dd.to_f64()))
                    .min(MAX_ROUNDOFF_FRACTION * r_min);
                let world_tol = base_tol.max(2.0 * local_center_err);
                ((p1 - p2).length().to_f64() <= world_tol).then_some((t_dd.to_f64(), u_dd.to_f64()))
            }
        }
    }))
}

/// Polishes an intersection seed `(t, u)` between two elliptical arcs via scale-invariant
/// Levenberg–Marquardt in ~106-bit [`DoubleDouble`] so extreme-aspect ellipses (`rx >> ry`) do
/// not suffer `f64` center/angle cancellation, and accepts if the converged residual lies within
/// the local analytical tolerance.
fn refine_arc_arc(
    exact1: &DoubleDoubleArc,
    exact2: &DoubleDoubleArc,
    to_unit1: &UnitCircleFrame,
    to_unit2: &UnitCircleFrame,
    t: f64,
    u: f64,
) -> Option<(f64, f64)> {
    let arc1 = exact1.to_arc();
    let arc2 = exact2.to_arc();
    let max_r1 = arc1.radii.x.abs().max(arc1.radii.y.abs());
    let max_r2 = arc2.radii.x.abs().max(arc2.radii.y.abs());
    let min_arc_max_r = max_r1.min(max_r2);
    let min_radius = arc1
        .radii
        .x
        .abs()
        .min(arc1.radii.y.abs())
        .min(arc2.radii.x.abs())
        .min(arc2.radii.y.abs());
    let global_coord_scale = max_r1
        .max(max_r2)
        .max(arc1.center.x.abs())
        .max(arc1.center.y.abs())
        .max(arc2.center.x.abs())
        .max(arc2.center.y.abs());
    let (t_dd, u_dd, p1, p2) = polish_curve_pair_with_deriv(
        |s| exact1.sample_and_derivative(s),
        |s| exact2.sample_and_derivative(s),
        DoubleDouble::from_f64(t),
        DoubleDouble::from_f64(u),
        DoubleDouble::EPSILON
            .mul_pow2(8.0)
            .mul_f64(global_coord_scale),
    );
    let t_f64 = t_dd.to_f64();
    let u_f64 = u_dd.to_f64();
    let local_coord_scale = pair_world_scale(p1.to_point(), p2.to_point());
    let dd_roundoff = DoubleDouble::EPSILON.mul_pow2(64.0).to_f64() * global_coord_scale;
    let center_roundoff = to_unit1
        .center_roundoff_at(t_f64)
        .max(to_unit2.center_roundoff_at(u_f64))
        .min(MAX_ROUNDOFF_FRACTION * min_radius);
    let local_ep_scale = blended_endpoint_scale(exact1.from, exact1.to, t_f64)
        .max(blended_endpoint_scale(exact2.from, exact2.to, u_f64))
        .max(local_coord_scale);
    let min_arc_scale = min_arc_max_r.min(local_ep_scale);
    let linear_tolerance = local_pair_roundoff(p1.to_point(), p2.to_point())
        .max(dd_roundoff)
        .max(EPS_POW_3_4 * min_arc_scale)
        .max(center_roundoff);
    if (p1 - p2).length().to_f64() <= linear_tolerance {
        Some((t_f64, u_f64))
    } else {
        None
    }
}

/// Refines a closest-point seed `t_seed ∈ [0, 1]` on `exact` to fixed endpoint `target` in
/// ~106-bit [`DoubleDouble`] via up to 4 monotone 1D Gauss–Newton steps and returns `Some(t)` if
/// `|exact(t) - target| <= tol_at(t)`.
///
/// Keeping `target` pinned (rather than running unconstrained 2D `polish_curve_pair_generic`)
/// prevents a distant endpoint whose angle happens to lie inside a near-full `2π - δ` arc from
/// sliding across the ellipse and fabricating an unconverged duplicate crossing.
fn project_endpoint_onto_arc(
    exact: &DoubleDoubleArc,
    target: Vec2<DoubleDouble>,
    t_seed: f64,
    tol_at: impl Fn(f64) -> f64,
) -> Option<f64> {
    let (best_t, _, best_err) = project_point_onto_curve(
        |t| exact.sample_and_derivative(t),
        target,
        DoubleDouble::from_f64(t_seed),
    );
    let best_t_f64 = best_t.to_f64();
    (best_err.to_f64() <= tol_at(best_t_f64)).then_some(best_t_f64)
}

/// Intersects two elliptical arcs by mapping `arc1` to the canonical unit circle and solving
/// the exact Weierstrass quartic for `arc2` in ~106-bit [`DoubleDouble`].
fn intersect_elliptical_arcs(
    exact1: &DoubleDoubleArc,
    exact2: &DoubleDoubleArc,
) -> SmallVec<[(f64, f64); 3]> {
    let arc1 = exact1.to_arc();
    let arc2 = exact2.to_arc();
    let sweep2 = arc2.sweep_angle.radians;
    let to_unit1 = UnitCircleFrame::from_arc(exact1);
    let to_unit2 = UnitCircleFrame::from_arc(exact2);

    // Map arc2 into arc1's canonical unit-circle frame using the exact relative angle
    // `Δφ = φ2 - φ1` before scaling by `radii2 / radii1`: avoids `O(ε_dd · ry2 / rx1)`
    // cancellation on aligned extreme-aspect ellipses (making `sin(Δφ) == 0` bit-exact when
    // `φ1 == φ2`) so identical/coincident high-aspect ellipses never fabricate spurious roots.
    let center2 = to_unit1.map_coords(exact2.center);
    let cos_dphi = exact1.cos_phi * exact2.cos_phi + exact1.sin_phi * exact2.sin_phi;
    let sin_dphi = exact2.sin_phi * exact1.cos_phi - exact2.cos_phi * exact1.sin_phi;
    let u_axis = Vec2::new(
        (exact2.radii.x / to_unit1.rx) * cos_dphi,
        (exact2.radii.x / to_unit1.ry) * sin_dphi,
    );
    let v_axis = Vec2::new(
        -(exact2.radii.y / to_unit1.rx) * sin_dphi,
        (exact2.radii.y / to_unit1.ry) * cos_dphi,
    );

    let theta_mid = exact2.start_angle + exact2.sweep_angle.mul_pow2(0.5);
    let (sin_m, cos_m) = theta_mid.sin_cos();
    let u_mid = u_axis.scale(cos_m) + v_axis.scale(sin_m);
    let v_mid = v_axis.scale(cos_m) - u_axis.scale(sin_m);

    // Weierstrass substitution s = tan(alpha / 2):
    // P(s) = (p_0 + p_1*s + p_2*s^2) / (1 + s^2),
    // |P(s)|^2 = 1  <=>  |p_0 + p_1*s + p_2*s^2|^2 - (1 + s^2)^2 = 0.
    let p_0 = center2 + u_mid;
    let p_1 = v_mid.scale(DoubleDouble::TWO);
    let p_2 = center2 - u_mid;
    let q0 = p_0.unit_circle_residual();
    let q1 = p_0.dot(p_1).mul_pow2(2.0);
    let q2 = p_1.square_length() + p_0.dot(p_2).mul_pow2(2.0) - DoubleDouble::TWO;
    let q3 = p_1.dot(p_2).mul_pow2(2.0);
    let q4 = p_2.unit_circle_residual();

    // Reject coincident ellipses where `|P(s)|^2 - 1` vanishes identically to roundoff.
    let p_scale = p_0
        .square_length()
        .max(p_1.square_length())
        .max(p_2.square_length())
        .max(DoubleDouble::ONE);
    let q_max = q4
        .abs()
        .max(q3.abs())
        .max(q2.abs())
        .max(q1.abs())
        .max(q0.abs());
    let coincident_tol = DoubleDouble::from_f64((4.0 * to_unit1.unit_roundoff).max(EPS_POW_3_4));
    if q_max <= coincident_tol * p_scale {
        return smallvec![];
    }

    const WEIERSTRASS_POLE_MARGIN: f64 = 1e-3;
    let arc2_world_scale =
        arc2.center.x.abs().max(arc2.center.y.abs()) + arc2.radii.x.abs().max(arc2.radii.y.abs());
    let pair_angle_snap = (2.0 * to_unit1.world_scale_roundoff(arc2_world_scale)).sqrt();
    let t2_margin = (pair_angle_snap / sweep2.abs()).min(0.5);
    let half_alpha_max = (0.25 + 0.5 * t2_margin) * sweep2.abs();
    let (s_roots, s_extrema) =
        if half_alpha_max < core::f64::consts::FRAC_PI_2 - WEIERSTRASS_POLE_MARGIN {
            let s_bound = DoubleDouble::from_f64(half_alpha_max.tan() + SQRT_EPSILON);
            (
                solve_quartic_on(q4, q3, q2, q1, q0, -s_bound, s_bound),
                solve_cubic_on(
                    q4.mul_pow2(4.0),
                    q3.mul_f64(3.0),
                    q2.mul_pow2(2.0),
                    q1,
                    -s_bound,
                    s_bound,
                ),
            )
        } else {
            (
                solve_quartic(q4, q3, q2, q1, q0),
                solve_cubic(q4.mul_pow2(4.0), q3.mul_f64(3.0), q2.mul_pow2(2.0), q1),
            )
        };

    // Include non-crossing local extrema (`Q(s)` and `Q''(s)` not strictly opposite in sign) so
    // an `f64`-quantized grazing contact pushed off zero by `O(ULP · coord_scale / min_radius)`
    // (orders of magnitude above `DoubleDouble::NORMALIZED_ZERO_TOL`) is still verified against
    // `linear_tolerance` by `refine_arc_arc`.
    let q4_12 = q4.mul_f64(12.0);
    let q3_6 = q3.mul_f64(6.0);
    let q2_2 = q2.mul_pow2(2.0);
    let non_crossing_extrema = s_extrema.into_iter().filter(|&s| {
        let q_val = q4
            .mul_add(s, q3)
            .mul_add(s, q2)
            .mul_add(s, q1)
            .mul_add(s, q0);
        let q_dd = q4_12.mul_add(s, q3_6).mul_add(s, q2_2);
        (q_val >= DoubleDouble::ZERO && q_dd >= DoubleDouble::ZERO)
            || (q_val <= DoubleDouble::ZERO && q_dd <= DoubleDouble::ZERO)
    });

    let mut hits: SmallVec<[(f64, f64); 3]> = s_roots
        .into_iter()
        .chain(non_crossing_extrema)
        .filter_map(|s| {
            let alpha = 2.0 * s.to_f64().atan();
            let t2 = 0.5 + alpha / sweep2;
            (-t2_margin..=1.0 + t2_margin)
                .contains(&t2)
                .then(|| t2.clamp(0.0, 1.0))
        })
        .filter_map(|seed_t2| {
            let pt = exact2.sample(DoubleDouble::from_f64(seed_t2));
            let seed_t1 =
                to_unit1.unit_point_to_param_with_snap(to_unit1.map_coords(pt), pair_angle_snap)?;
            refine_arc_arc(exact1, exact2, &to_unit1, &to_unit2, seed_t1, seed_t2)
        })
        .collect();

    // Also check both arcs' exact endpoints `{0.0, 1.0}` directly (pinning the endpoint fixed)
    // so grazing contacts or roots near the `s = ±∞` Weierstrass pole (where `(1 + s^2)^2`
    // amplification hides a tiny negative radial roundoff dip on a nearly-full arc) are never
    // dropped. Each endpoint is checked against only the *other* arc's local center drift so a
    // near-full arc's own `1 / sin(sweep / 2)` center uncertainty or a faraway opposite endpoint
    // cannot absorb a near-miss as a false positive.
    let min_r1 = arc1.radii.x.abs().min(arc1.radii.y.abs());
    let min_r2 = arc2.radii.x.abs().min(arc2.radii.y.abs());
    let min_radius = min_r1.min(min_r2);
    let max_r1 = arc1.radii.x.abs().max(arc1.radii.y.abs());
    let max_r2 = arc2.radii.x.abs().max(arc2.radii.y.abs());
    let global_coord_scale = max_r1
        .max(max_r2)
        .max(arc1.center.x.abs())
        .max(arc1.center.y.abs())
        .max(arc2.center.x.abs())
        .max(arc2.center.y.abs());
    let dd_roundoff = DoubleDouble::EPSILON.mul_pow2(64.0).to_f64() * global_coord_scale;
    for u_end in [0.0, 1.0] {
        let pt = exact2.sample(DoubleDouble::from_f64(u_end));
        let mapped = to_unit1.map_coords(pt);
        let base_tol = (PAIR_ROUNDOFF_EPSILON * pt.to_point().max_abs()).max(dd_roundoff);
        let max_ep_tol = base_tol.max(
            to_unit1
                .center_roundoff
                .min(MAX_ROUNDOFF_FRACTION * min_radius),
        );
        // Exact operator-norm lower bound: for every point `q` on ellipse 1 (`|M(q - c1)| = 1`),
        // `|pt - q| >= min_r1 * ||M(pt - c1)| - 1|`.
        if min_r1 * (mapped.length() - DoubleDouble::ONE).abs().to_f64() <= 2.0 * max_ep_tol
            && let Some(seed_t1) = to_unit1.unit_point_to_param_with_snap(mapped, pair_angle_snap)
            && let Some(t1) = project_endpoint_onto_arc(exact1, pt, seed_t1, |t_val| {
                base_tol.max(
                    to_unit1
                        .center_roundoff_at(t_val)
                        .min(MAX_ROUNDOFF_FRACTION * min_radius),
                )
            })
        {
            hits.push((t1, u_end));
        }
    }
    let arc1_world_scale =
        arc1.center.x.abs().max(arc1.center.y.abs()) + arc1.radii.x.abs().max(arc1.radii.y.abs());
    let snap_on_2 = (2.0 * to_unit2.world_scale_roundoff(arc1_world_scale)).sqrt();
    for t_end in [0.0, 1.0] {
        let pt = exact1.sample(DoubleDouble::from_f64(t_end));
        let mapped = to_unit2.map_coords(pt);
        let base_tol = (PAIR_ROUNDOFF_EPSILON * pt.to_point().max_abs()).max(dd_roundoff);
        let max_ep_tol = base_tol.max(
            to_unit2
                .center_roundoff
                .min(MAX_ROUNDOFF_FRACTION * min_radius),
        );
        if min_r2 * (mapped.length() - DoubleDouble::ONE).abs().to_f64() <= 2.0 * max_ep_tol
            && let Some(seed_t2) = to_unit2.unit_point_to_param_with_snap(mapped, snap_on_2)
            && let Some(t2) = project_endpoint_onto_arc(exact2, pt, seed_t2, |u_val| {
                base_tol.max(
                    to_unit2
                        .center_roundoff_at(u_val)
                        .min(MAX_ROUNDOFF_FRACTION * min_radius),
                )
            })
        {
            hits.push((t_end, t2));
        }
    }

    enforce_bezout_bound(&arc1, &arc2, clean_intersections(hits), 4)
}

/// Strict total lexicographic order on [`SvgArc`] parameters, used to break exact conditioning
/// ties canonically so `a.intersections(&b) == swap(b.intersections(&a))`.
fn cmp_svg_arc(lhs: &SvgArc, rhs: &SvgArc) -> core::cmp::Ordering {
    lhs.from
        .x
        .total_cmp(&rhs.from.x)
        .then_with(|| lhs.from.y.total_cmp(&rhs.from.y))
        .then_with(|| lhs.to.x.total_cmp(&rhs.to.x))
        .then_with(|| lhs.to.y.total_cmp(&rhs.to.y))
        .then_with(|| lhs.radii.x.total_cmp(&rhs.radii.x))
        .then_with(|| lhs.radii.y.total_cmp(&rhs.radii.y))
        .then_with(|| lhs.x_rotation.radians.total_cmp(&rhs.x_rotation.radians))
        .then_with(|| lhs.flags.large_arc.cmp(&rhs.flags.large_arc))
        .then_with(|| lhs.flags.sweep.cmp(&rhs.flags.sweep))
}

impl Intersections<SvgArc> for SvgArc {
    fn intersections(&self, rhs: &SvgArc) -> SmallVec<[(f64, f64); 3]> {
        if !self.is_straight_line() && !rhs.is_straight_line() {
            let b1 = self.fast_bounding_box();
            let b2 = rhs.fast_bounding_box();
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
            let r_bound = self
                .radii
                .x
                .abs()
                .max(self.radii.y.abs())
                .max(rhs.radii.x.abs())
                .max(rhs.radii.y.abs())
                .max(0.5 * b1.width().max(b1.height()))
                .max(0.5 * b2.width().max(b2.height()));
            let margin =
                (MAX_ROUNDOFF_FRACTION * r_bound).max(2.0 * PAIR_ROUNDOFF_EPSILON * coord_scale);
            if margin.is_finite() && !b1.intersects_with_margin(&b2, margin) {
                return smallvec![];
            }
        }
        let (frame1, frame2) = match (classify_svg_arc_frame(self), classify_svg_arc_frame(rhs)) {
            (ArcFrameGeometry::Degenerate, _) | (_, ArcFrameGeometry::Degenerate) => {
                return smallvec![];
            }
            (
                ArcFrameGeometry::Chord {
                    seg: s1,
                    explicit_line: e1,
                },
                ArcFrameGeometry::Chord {
                    seg: s2,
                    explicit_line: e2,
                },
            ) => {
                let hits = s1.intersections(&s2);
                // Two non-explicit zero-sagitta arcs follow the coincident-curve contract (`[]` on
                // collinear overlap, uniquely indicated by `Line × Line` returning 2 endpoints);
                // explicit straight-line `SvgArc`s match `SvgArc × LineSegment`.
                return if !e1 && !e2 && hits.len() == 2 {
                    smallvec![]
                } else {
                    hits
                };
            }
            (ArcFrameGeometry::Chord { seg, .. }, ArcFrameGeometry::Frame(frame2)) => {
                if frame_disjoint_from_hull(&frame2, rhs, &[seg.from, seg.to], true) {
                    return smallvec![];
                }
                let exact2 = frame2.into_double_double_arc(*rhs);
                let sweep2 = exact2.sweep_angle.to_f64();
                if !sweep2.is_finite() {
                    return smallvec![];
                }
                if sweep2.abs() < SQRT_EPSILON {
                    return seg.intersections(&rhs.baseline());
                }
                let to_unit = UnitCircleFrame::from_arc(&exact2);
                return clean_intersections(to_unit.intersect_world_line(&seg))
                    .into_iter()
                    .map(|(u, t)| (t, u))
                    .collect();
            }
            (ArcFrameGeometry::Frame(frame1), ArcFrameGeometry::Chord { seg, .. }) => {
                if frame_disjoint_from_hull(&frame1, self, &[seg.from, seg.to], true) {
                    return smallvec![];
                }
                let exact1 = frame1.into_double_double_arc(*self);
                let sweep1 = exact1.sweep_angle.to_f64();
                if !sweep1.is_finite() {
                    return smallvec![];
                }
                if sweep1.abs() < SQRT_EPSILON {
                    return self.baseline().intersections(&seg);
                }
                let to_unit = UnitCircleFrame::from_arc(&exact1);
                return clean_intersections(to_unit.intersect_world_line(&seg));
            }
            (ArcFrameGeometry::Frame(f1), ArcFrameGeometry::Frame(f2)) => (f1, f2),
        };

        // Trig-free AABB rejection (padded for SVG F.6.5 near-semicircle center drift) before
        // paying for 4 `DoubleDouble::atan2` calls.
        let b1 = frame1.bounding_box(*self);
        let b2 = frame2.bounding_box(*rhs);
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
        let r_scale = frame1
            .radii
            .x
            .abs()
            .max(frame1.radii.y.abs())
            .max(frame2.radii.x.abs())
            .max(frame2.radii.y.abs())
            .to_f64();
        let center_drift = frame_center_roundoff(&frame1, coord_scale)
            .max(frame_center_roundoff(&frame2, coord_scale));
        let margin = (2.0 * center_drift)
            .min(MAX_ROUNDOFF_FRACTION * r_scale)
            .max(PAIR_ROUNDOFF_EPSILON * coord_scale);
        if !b1.intersects_with_margin(&b2, margin) {
            return smallvec![];
        }

        let exact1 = frame1.into_double_double_arc(*self);
        let exact2 = frame2.into_double_double_arc(*rhs);
        let sweep1 = exact1.sweep_angle.to_f64();
        let sweep2 = exact2.sweep_angle.to_f64();
        if !sweep1.is_finite() || !sweep2.is_finite() {
            return smallvec![];
        }
        let c1_chord = sweep1.abs() < SQRT_EPSILON;
        let c2_chord = sweep2.abs() < SQRT_EPSILON;
        match (c1_chord, c2_chord) {
            (true, true) => {
                let hits = self.baseline().intersections(&rhs.baseline());
                return if hits.len() == 2 { smallvec![] } else { hits };
            }
            (true, false) => {
                let to_unit = UnitCircleFrame::from_arc(&exact2);
                return clean_intersections(to_unit.intersect_world_line(&self.baseline()))
                    .into_iter()
                    .map(|(u, t)| (t, u))
                    .collect();
            }
            (false, true) => {
                let to_unit = UnitCircleFrame::from_arc(&exact1);
                return clean_intersections(to_unit.intersect_world_line(&rhs.baseline()));
            }
            (false, false) => {}
        }
        let arc1 = exact1.to_arc();
        let arc2 = exact2.to_arc();

        if arc1.is_circular() && arc2.is_circular() {
            let rhs_first = match arc1.radii.x.abs().total_cmp(&arc2.radii.x.abs()) {
                core::cmp::Ordering::Less => true,
                core::cmp::Ordering::Greater => false,
                core::cmp::Ordering::Equal => cmp_svg_arc(self, rhs).is_lt(),
            };
            return if rhs_first {
                intersect_circles(&exact2, &exact1)
                    .into_iter()
                    .map(|(t2, t1)| (t1, t2))
                    .collect()
            } else {
                intersect_circles(&exact1, &exact2)
            };
        }

        // Map the better-conditioned (less eccentric) ellipse to the canonical unit circle
        // so high-aspect-ratio ellipses don't stretch the quartic coefficients unnecessarily,
        // breaking exact eccentricity ties canonically so `a ∩ b == swap(b ∩ a)` holds identically.
        let min1 = arc1.radii.x.abs().min(arc1.radii.y.abs());
        let max1 = arc1.radii.x.abs().max(arc1.radii.y.abs());
        let min2 = arc2.radii.x.abs().min(arc2.radii.y.abs());
        let max2 = arc2.radii.x.abs().max(arc2.radii.y.abs());

        let rhs_first = match (max2 / min2).total_cmp(&(max1 / min1)) {
            core::cmp::Ordering::Less => true,
            core::cmp::Ordering::Greater => false,
            core::cmp::Ordering::Equal => cmp_svg_arc(self, rhs).is_lt(),
        };
        if rhs_first {
            intersect_elliptical_arcs(&exact2, &exact1)
                .into_iter()
                .map(|(t2, t1)| (t1, t2))
                .collect()
        } else {
            intersect_elliptical_arcs(&exact1, &exact2)
        }
    }
}

#[cfg(test)]
mod tests {
    use core::f64::consts::TAU;

    use super::*;
    use crate::geom::{
        curves::{Arc, ArcFlags},
        primitives::{Angle, Transform, point, vector},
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

    /// Targeted double-double regime oracle:
    /// 1. High-eccentricity (`100:1..1000:1`) skinny-on-skinny `Ellipse × Ellipse` crossings
    ///    where `f64` canonical mapping stretches `|P(s)|² - 1` by `O(10^6)`.
    /// 2. Near-semicircle `SvgArc::to_arc()` (`|sweep| = π - δ`, `δ ∈ [1e-10, 1e-4]`) where `f64`
    ///    `1 - scale` loses half its mantissa bits.
    #[hegel::test]
    fn skinny_ellipse_and_near_semicircle_dd_regimes(tc: hegel::TestCase) {
        use core::f64::consts::{FRAC_PI_2, PI, TAU};

        use crate::geom::test_generators::coord;

        // 1. Two orthogonal 100:1..1000:1 skinny ellipses centered at the origin with rotated frame:
        //    E1 has semi-axes (R, r), E2 has semi-axes (r, R), so they cross cleanly at all 4
        //    exact symmetric points (±x*, ±x*) where x* = R*r / sqrt(R² + r²).
        let big_r = tc.draw(coord(5.0, 50.0));
        let aspect = 10.0_f64.powf(tc.draw(coord(2.0, 3.0)));
        let small_r = big_r / aspect;
        let rot = Angle::radians(tc.draw(coord(0.0, TAU)));
        let tx = tc.draw(coord(-50.0, 50.0));
        let ty = tc.draw(coord(-50.0, 50.0));
        let xform = Transform::rotation(rot).then_translate(vector(tx, ty));

        let x_star = (big_r * small_r) / big_r.hypot(small_r);
        let expected_pt = xform.transform_point(point(x_star, x_star));

        let e1 = Arc {
            center: Point::zero(),
            radii: vector(big_r, small_r),
            start_angle: Angle::radians(-0.05),
            sweep_angle: Angle::radians(FRAC_PI_2 + 0.1),
            x_rotation: Angle::zero(),
        }
        .to_svg_arc()
        .transformed(&xform);
        let e2 = Arc {
            center: Point::zero(),
            radii: vector(small_r, big_r),
            start_angle: Angle::radians(-0.05),
            sweep_angle: Angle::radians(FRAC_PI_2 + 0.1),
            x_rotation: Angle::zero(),
        }
        .to_svg_arc()
        .transformed(&xform);

        let hits = e1.intersections(&e2);
        let e1_arc = e1.to_arc();
        let e2_arc = e2.to_arc();
        assert!(
            hits.iter()
                .any(|&(t, _)| (e1_arc.sample(t) - expected_pt).length() <= 1e-6 * big_r),
            "missed {aspect:.0}:1 skinny-on-skinny ellipse crossing at {expected_pt:?}: got {hits:?}"
        );
        for &(t, u) in &hits {
            assert!(
                (e1_arc.sample(t) - e2_arc.sample(u)).length() <= 1e-6 * big_r,
                "unsound skinny ellipse hit ({t}, {u})"
            );
        }

        // 2. Near-semicircle `SvgArc::to_arc` center reconstruction (`half_x = r * (1 - eps_gap)`
        //    with `eps_gap ∈ [1e-14, 1e-4]`, well past `f64` `1 - scale²` cancellation).
        let r = tc.draw(coord(1.0, 100.0));
        let eps_gap = 10.0_f64.powf(tc.draw(coord(-14.0, -4.0)));
        let half_x = r * (1.0 - eps_gap);
        if half_x >= r {
            return;
        }
        let expected_cy = (r - half_x).sqrt() * (r + half_x).sqrt();
        let expected_sweep = PI - 2.0 * expected_cy.atan2(half_x);
        let near_semi = SvgArc {
            from: point(-half_x, 0.0),
            to: point(half_x, 0.0),
            radii: vector(r, r),
            x_rotation: Angle::zero(),
            flags: ArcFlags {
                large_arc: false,
                sweep: true,
            },
        };
        let reconstructed = near_semi.to_arc();
        assert!(
            reconstructed.center.x.abs() <= 1e-14 * r
                && (reconstructed.center.y - expected_cy).abs() <= 1e-12 * r
                && (reconstructed.sweep_angle.radians - expected_sweep).abs() <= 1e-12,
            "near-semicircle center drift for eps_gap={eps_gap:e}, r={r}: got {reconstructed:?}, expected_cy={expected_cy:e}"
        );
    }
}
