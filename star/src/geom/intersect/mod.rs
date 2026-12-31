//! Parametric `(t, u)` intersections between 2D curve and line primitives.

mod arc;
mod bezier;

use bezier::BezierCurve;
use smallvec::{SmallVec, smallvec};

use crate::geom::{
    CROSS_ROUNDOFF_EPSILON, EPS_POW_2_3, NORMAL_SQUARE_FLOOR, PAIR_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{
        CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc, project_point_onto_curve,
    },
    primitives::{Point, Vec2, Vector},
    traits::{BoundingBox, ParamCurve},
};

/// Computes exact parametric `(t, u) ∈ [0, 1]²` intersections between `self` and `Rhs`.
///
/// # Edge cases
/// - Endpoint contacts (`t ∈ {0, 1}` or `u ∈ {0, 1}`) are reported uniformly across all curve
///   and line pairs.
/// - Overlapping collinear [`LineSegment`]×[`LineSegment`] pairs report the endpoints of their
///   shared interval.
/// - Identical, coincident, or collinear overlapping curved segments (where the implicit distance
///   polynomial vanishes identically) return no isolated intersections (`[]`).
pub trait Intersections<Rhs = Self> {
    /// Returns the tuple `(t, u)` of intersections with respect to `self` and `rhs`.
    fn intersections(&self, rhs: &Rhs) -> SmallVec<[(f64, f64); 3]>;

    /// Returns whether `self` and `rhs` have any intersection.
    #[inline]
    fn intersects(&self, rhs: &Rhs) -> bool {
        !self.intersections(rhs).is_empty()
    }
}

/// Strict total lexicographic order on point slices using `f64::total_cmp`, used to break exact
/// conditioning ties canonically so `a.intersections(&b) == swap(b.intersections(&a))`.
pub(super) fn cmp_points(lhs: &[Point], rhs: &[Point]) -> core::cmp::Ordering {
    for (a, b) in lhs.iter().zip(rhs) {
        let ord = a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y));
        if ord.is_ne() {
            return ord;
        }
    }
    lhs.len().cmp(&rhs.len())
}

/// Linearly blended endpoint coordinate scale at parameter `t ∈ [0, 1]`, avoiding global
/// scale inflation from a faraway opposite endpoint.
#[inline]
pub(super) fn blended_endpoint_scale(from: Point, to: Point, t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    (1.0 - t) * from.max_abs() + t * to.max_abs()
}

/// Local world-space `L∞` coordinate magnitude at a candidate contact pair `(p1, p2)`.
#[inline]
pub(super) fn pair_world_scale(p1: Point, p2: Point) -> f64 {
    p1.max_abs().max(p2.max_abs())
}

/// Local `PAIR_ROUNDOFF_EPSILON` Euclidean position tolerance at a candidate contact `(p1, p2)`.
#[inline]
pub(super) fn local_pair_roundoff(p1: Point, p2: Point) -> f64 {
    PAIR_ROUNDOFF_EPSILON * pair_world_scale(p1, p2)
}

/// Clamps finite pairs to `[0, 1]` and deduplicates within `√ε` (double-root parameter resolution).
pub(super) fn clean_intersections(
    pairs: impl IntoIterator<Item = (f64, f64)>,
) -> SmallVec<[(f64, f64); 3]> {
    let mut out: SmallVec<[(f64, f64); 3]> = SmallVec::new();
    for (t, u) in pairs {
        if !t.is_finite() || !u.is_finite() {
            continue;
        }
        let (t, u) = (t.clamp(0.0, 1.0), u.clamp(0.0, 1.0));
        if !out.iter().any(|&(other_t, other_u)| {
            (other_t - t).abs() < SQRT_EPSILON && (other_u - u).abs() < SQRT_EPSILON
        }) {
            out.push((t, u));
        }
    }
    out
}

impl Intersections<LineSegment> for LineSegment {
    fn intersections(&self, rhs: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        let b1 = self.bounding_box();
        let b2 = rhs.bounding_box();
        let coord_scale = b1.max_abs().max(b2.max_abs());
        let v1 = self.to_vector();
        let v2 = rhs.to_vector();
        let self_len = v1.length();
        let rhs_len = v2.length();
        if self_len == 0.0 || rhs_len == 0.0 || !self_len.is_finite() || !rhs_len.is_finite() {
            return smallvec![];
        }

        // Canonicalize `(long, short)` up front (breaking equal-length ties canonically via
        // `cmp_points`) so both the transverse/collinear boundary and collinear overlap checks
        // use local overlap scale rather than inflating tolerances from a faraway endpoint on
        // `long`, while preserving exact argument-order symmetry `a ∩ b == swap(b ∩ a)`.
        let rhs_first = match self_len.total_cmp(&rhs_len) {
            core::cmp::Ordering::Less => true,
            core::cmp::Ordering::Greater => false,
            core::cmp::Ordering::Equal => {
                cmp_points(&[self.from, self.to], &[rhs.from, rhs.to]).is_lt()
            }
        };
        let (long, short, long_len, short_len, swapped) = if rhs_first {
            (rhs, self, rhs_len, self_len, true)
        } else {
            (self, rhs, self_len, rhs_len, false)
        };

        let aabb_margin =
            (CROSS_ROUNDOFF_EPSILON * long_len).max(PAIR_ROUNDOFF_EPSILON * coord_scale);
        if !b1.intersects_with_margin(&b2, aabb_margin) {
            return smallvec![];
        }

        let long_v = long.to_vector();
        let long_unit = long_v.normalize();
        let near_span = (short.from - long.from)
            .max_abs()
            .min((short.from - long.to).max_abs())
            .max(
                (short.to - long.from)
                    .max_abs()
                    .min((short.to - long.to).max_abs()),
            );
        let short_mid = short.from.lerp(short.to, 0.5);
        let t_mid = {
            let df = short_mid - long.from;
            let dt = short_mid - long.to;
            if df.max_abs() <= dt.max_abs() {
                (df / long_len).dot(long_unit).clamp(0.0, 1.0)
            } else {
                (1.0 - (-dt / long_len).dot(long_unit).clamp(0.0, 1.0)).clamp(0.0, 1.0)
            }
        };
        let overlap_scale = short
            .from
            .max_abs()
            .max(short.to.max_abs())
            .max(blended_endpoint_scale(long.from, long.to, t_mid));
        let dist_tol = (CROSS_ROUNDOFF_EPSILON * near_span.max(short_len))
            .max(PAIR_ROUNDOFF_EPSILON * overlap_scale);

        let det = v1.cross(v2);
        let len_prod = self_len * rhs_len;
        let use_fast = det.is_finite()
            && len_prod >= NORMAL_SQUARE_FLOOR
            && len_prod.is_finite()
            && (long_len * long_len).is_finite()
            && (short_len * short_len) >= NORMAL_SQUARE_FLOOR;
        // Match `dist_tol` so the transverse and collinear branches share an exact boundary
        // with zero dead zone: since `dist_tol >= CROSS_ROUNDOFF_EPSILON * short_len`, whenever
        // `|det| <= dist_tol * long_len`, the shorter segment's endpoint deviation
        // `|det| / long_len` is guaranteed `<= dist_tol`.
        let (is_transverse, u1, u2, unit_det) = if use_fast {
            let det_tol = dist_tol * long_len;
            (det.abs() > det_tol, Vector::zero(), Vector::zero(), 0.0)
        } else {
            let u1 = v1.normalize();
            let u2 = v2.normalize();
            let unit_det = u1.cross(u2);
            let unit_det_tol = dist_tol / short_len;
            (
                unit_det.is_finite() && unit_det.abs() > unit_det_tol,
                u1,
                u2,
                unit_det,
            )
        };
        if is_transverse {
            let local_snap_tol = |t_val: f64, u_val: f64| -> f64 {
                PAIR_ROUNDOFF_EPSILON
                    * blended_endpoint_scale(self.from, self.to, t_val)
                        .max(blended_endpoint_scale(rhs.from, rhs.to, u_val))
            };
            // Anchor `diff = p_b - p_a` at the closest endpoint pair (with symmetric tie-breaking)
            // so a faraway endpoint on a huge segment does not cancel digits near the crossing.
            let dist_inf = |a: Point, b: Point| (a - b).max_abs();
            let d00 = dist_inf(self.from, rhs.from);
            let d11 = dist_inf(self.to, rhs.to);
            let d01 = dist_inf(self.from, rhs.to);
            let d10 = dist_inf(self.to, rhs.from);
            let (sym_d, sym_pair) = if d00 <= d11 {
                (d00, (false, false))
            } else {
                (d11, (true, true))
            };
            let (cross_d, cross_pair) = match d01.total_cmp(&d10) {
                core::cmp::Ordering::Less => (d01, (false, true)),
                core::cmp::Ordering::Greater => (d10, (true, false)),
                core::cmp::Ordering::Equal => {
                    if cmp_points(&[self.from, self.to], &[rhs.from, rhs.to]).is_lt() {
                        (d01, (false, true))
                    } else {
                        (d10, (true, false))
                    }
                }
            };
            let (a_is_to, b_is_to) = if sym_d <= cross_d {
                sym_pair
            } else {
                cross_pair
            };
            let pa = if a_is_to { self.to } else { self.from };
            let pb = if b_is_to { rhs.to } else { rhs.from };
            let diff = pb - pa;
            let raw_t = if use_fast {
                diff.cross(v2) / det
            } else {
                (diff / self_len).cross(u2) / unit_det
            };
            let (t_in, t_finite, tc) = if a_is_to {
                let s_t = -raw_t;
                (
                    (0.0..=1.0).contains(&s_t),
                    s_t.is_finite(),
                    (1.0 - s_t.clamp(0.0, 1.0)).clamp(0.0, 1.0),
                )
            } else {
                (
                    (0.0..=1.0).contains(&raw_t),
                    raw_t.is_finite(),
                    raw_t.clamp(0.0, 1.0),
                )
            };
            let raw_u = if use_fast {
                diff.cross(v1) / det
            } else {
                (diff / rhs_len).cross(u1) / unit_det
            };
            let (u_in, u_finite, uc) = if b_is_to {
                let s_u = -raw_u;
                (
                    (0.0..=1.0).contains(&s_u),
                    s_u.is_finite(),
                    (1.0 - s_u.clamp(0.0, 1.0)).clamp(0.0, 1.0),
                )
            } else {
                (
                    (0.0..=1.0).contains(&raw_u),
                    raw_u.is_finite(),
                    raw_u.clamp(0.0, 1.0),
                )
            };
            if t_in && u_in {
                return smallvec![(tc, uc)];
            }
            if t_finite && u_finite {
                if (self.sample(tc) - rhs.sample(uc)).length() <= local_snap_tol(tc, uc) {
                    return smallvec![(tc, uc)];
                }
                let closest_param_on_seg =
                    |seg: &LineSegment, v: Vector, seg_len: f64, p: Point| -> f64 {
                        let df = p - seg.from;
                        let dt = p - seg.to;
                        let v_sq = v.square_length();
                        if df.max_abs() <= dt.max_abs() {
                            let dot = df.dot(v);
                            if v_sq >= NORMAL_SQUARE_FLOOR && v_sq.is_finite() && dot.is_finite() {
                                (dot / v_sq).clamp(0.0, 1.0)
                            } else {
                                (df / seg_len).dot(v.normalize()).clamp(0.0, 1.0)
                            }
                        } else {
                            let dot = -dt.dot(v);
                            if v_sq >= NORMAL_SQUARE_FLOOR && v_sq.is_finite() && dot.is_finite() {
                                (1.0 - (dot / v_sq).clamp(0.0, 1.0)).clamp(0.0, 1.0)
                            } else {
                                (1.0 - (-dt / seg_len).dot(v.normalize()).clamp(0.0, 1.0))
                                    .clamp(0.0, 1.0)
                            }
                        }
                    };
                // At grazing crossings (`sin θ << 1`), a 1-ULP shift slides the infinite-line
                // root along the segment by `ULP / sin θ`; project each clamped endpoint onto
                // the other segment and pick the closer valid contact symmetrically.
                let cand_u = if u_in {
                    None
                } else {
                    let ep = rhs.sample(uc);
                    let t_ep = closest_param_on_seg(self, v1, self_len, ep);
                    let d = (self.sample(t_ep) - ep).length();
                    (d <= local_snap_tol(t_ep, uc)).then_some((d, (t_ep, uc)))
                };
                let cand_t = if t_in {
                    None
                } else {
                    let ep = self.sample(tc);
                    let u_ep = closest_param_on_seg(rhs, v2, rhs_len, ep);
                    let d = (ep - rhs.sample(u_ep)).length();
                    (d <= local_snap_tol(tc, u_ep)).then_some((d, (tc, u_ep)))
                };
                match (cand_u, cand_t) {
                    (Some((du, hu)), Some((dt, ht))) => {
                        let pick_u = match du.total_cmp(&dt) {
                            core::cmp::Ordering::Less => true,
                            core::cmp::Ordering::Greater => false,
                            core::cmp::Ordering::Equal => {
                                cmp_points(&[self.from, self.to], &[rhs.from, rhs.to]).is_lt()
                            }
                        };
                        return smallvec![if pick_u { hu } else { ht }];
                    }
                    (Some((_, h)), None) | (None, Some((_, h))) => return smallvec![h],
                    (None, None) => {}
                }
            }
            return smallvec![];
        }

        // Parallel / collinear: anchor perpendicular distance at whichever endpoint of `long` is
        // closer to each endpoint of `short` so a faraway endpoint on `long` cannot cancel digits.
        let long_dist = |p: Point| -> f64 {
            let df = p - long.from;
            let dt = p - long.to;
            let rel = if df.max_abs() <= dt.max_abs() { df } else { dt };
            rel.cross(long_unit).abs()
        };
        if long_dist(short.from) > dist_tol || long_dist(short.to) > dist_tol {
            return smallvec![];
        }

        let param_on = |seg: &LineSegment, seg_len: f64, p: Point| {
            let v = seg.to_vector();
            let len_sq = v.square_length();
            let df = p - seg.from;
            let dt = p - seg.to;
            if df.max_abs() <= dt.max_abs() {
                let dot = df.dot(v);
                if len_sq >= NORMAL_SQUARE_FLOOR && len_sq.is_finite() && dot.is_finite() {
                    dot / len_sq
                } else {
                    (df / seg_len).dot(v.normalize())
                }
            } else {
                let dot = dt.dot(v);
                let delta =
                    if len_sq >= NORMAL_SQUARE_FLOOR && len_sq.is_finite() && dot.is_finite() {
                        dot / len_sq
                    } else {
                        (dt / seg_len).dot(v.normalize())
                    };
                1.0 + delta
            }
        };

        let [t_from, t_to] = [short.from, short.to].map(|p| param_on(long, long_len, p));
        if !t_from.is_finite() || !t_to.is_finite() {
            return smallvec![];
        }
        let (t_min, u_min, t_max, u_max) = if t_from <= t_to {
            (t_from, 0.0, t_to, 1.0)
        } else {
            (t_to, 1.0, t_from, 0.0)
        };

        // Disjoint collinear (check longitudinal separation against `dist_tol`).
        let t_margin = dist_tol / long_len;
        if t_min > 1.0 + t_margin || t_max < -t_margin {
            return smallvec![];
        }
        let (t_low, u_low) = if t_min < 0.0 {
            (0.0, param_on(short, short_len, long.from).clamp(0.0, 1.0))
        } else if t_min > 1.0 {
            (1.0, param_on(short, short_len, long.to).clamp(0.0, 1.0))
        } else {
            (t_min, u_min)
        };
        let (t_high, u_high) = if t_max < 0.0 {
            (0.0, param_on(short, short_len, long.from).clamp(0.0, 1.0))
        } else if t_max > 1.0 {
            (1.0, param_on(short, short_len, long.to).clamp(0.0, 1.0))
        } else {
            (t_max, u_max)
        };
        // Reject L∞-passing / L2-failing corner near-misses past `long`'s endpoints.
        if (t_min > 1.0 || t_max < 0.0)
            && (long.sample(t_low) - short.sample(u_low)).length() > dist_tol
        {
            return smallvec![];
        }

        let emit = |t: f64, u: f64| if swapped { (u, t) } else { (t, u) };
        if (t_high - t_low) * long_len <= SQRT_EPSILON * short_len
            || (t_high - t_low < SQRT_EPSILON && (u_high - u_low).abs() < SQRT_EPSILON)
        {
            // Single shared contact (or indistinguishable within `√ε` on both segments)
            smallvec![emit(t_low, u_low)]
        } else {
            // Overlapping collinear interval
            smallvec![emit(t_low, u_low), emit(t_high, u_high)]
        }
    }
}

/// Projects candidate curve-line roots `t ∈ [0, 1]` onto `line_seg`, polishing each solver
/// root in shifted Bernstein coordinates relative to the closer endpoint of `line_seg`
/// (eliminating both `coord_scale >> extent` translation cancellation and far-endpoint scale
/// inflation) and verifying segment bounds against the local evaluation residual.
fn filter_line_segment_roots<C: BezierCurve>(
    curve: &C,
    line_seg: &LineSegment,
    line_len: f64,
    unit_dir: Vector,
    overlap_extent: f64,
    roots: impl IntoIterator<Item = f64>,
) -> SmallVec<[(f64, f64); 3]> {
    let line_vec = line_seg.to_vector();
    let unit_normal = unit_dir.perp();
    let from_mag = line_seg.from.max_abs();
    let to_mag = line_seg.to.max_abs();
    let ctrl = curve.control_points();
    // Shift control points relative to both line endpoints so roots near `from` (`u ≈ 0`) and
    // roots near `to` (`u ≈ 1`) both evaluate without catastrophic cancellation.
    let ctrl_rel_from: SmallVec<[Vector; 4]> = ctrl.iter().map(|&p| p - line_seg.from).collect();
    let ctrl_rel_to: SmallVec<[Vector; 4]> = ctrl.iter().map(|&p| p - line_seg.to).collect();
    let eval_rel = |rel: &[Vector], anchor: Point, t: f64| -> Vector {
        let s = 1.0 - t;
        match rel {
            [v0, v1, v2] => *v0 * (s * s) + *v1 * (2.0 * s * t) + *v2 * (t * t),
            [v0, v1, v2, v3] => {
                *v0 * (s * s * s)
                    + *v1 * (3.0 * s * s * t)
                    + *v2 * (3.0 * s * t * t)
                    + *v3 * (t * t * t)
            }
            _ => curve.sample(t) - anchor,
        }
    };
    let deriv_rel = |rel: &[Vector], t: f64| -> Vector {
        let s = 1.0 - t;
        match rel {
            [v0, v1, v2] => (*v1 - *v0) * (2.0 * s) + (*v2 - *v1) * (2.0 * t),
            [v0, v1, v2, v3] => {
                (*v1 - *v0) * (3.0 * s * s)
                    + (*v2 - *v1) * (6.0 * s * t)
                    + (*v3 - *v2) * (3.0 * t * t)
            }
            _ => curve.derivative(t),
        }
    };
    let curve_eval_scale = |t: f64| -> f64 {
        let s = 1.0 - t;
        match ctrl.as_slice() {
            [p0, p1, p2] => {
                (s * s) * p0.max_abs() + (2.0 * s * t) * p1.max_abs() + (t * t) * p2.max_abs()
            }
            [p0, p1, p2, p3] => {
                (s * s * s) * p0.max_abs()
                    + (3.0 * s * s * t) * p1.max_abs()
                    + (3.0 * s * t * t) * p2.max_abs()
                    + (t * t * t) * p3.max_abs()
            }
            _ => from_mag.max(to_mag),
        }
    };
    let closer_to_from = |t: f64| -> bool {
        let pf = eval_rel(&ctrl_rel_from, line_seg.from, t);
        let pt = eval_rel(&ctrl_rel_to, line_seg.to, t);
        pf.max_abs() <= pt.max_abs()
    };
    let polish_signed_dist = |t_init: f64, rel: &[Vector], anchor: Point| -> f64 {
        let mut t = t_init;
        let mut best_t = t;
        let mut best_d = eval_rel(rel, anchor, t).dot(unit_normal).abs();
        for _ in 0..4 {
            let f = eval_rel(rel, anchor, t).dot(unit_normal);
            let df = deriv_rel(rel, t).dot(unit_normal);
            if df == 0.0 || !df.is_finite() {
                break;
            }
            let dt = -f / df;
            if !dt.is_finite() {
                break;
            }
            let next_t = (t + dt).clamp(0.0, 1.0);
            let next_d = eval_rel(rel, anchor, next_t).dot(unit_normal).abs();
            if next_d >= best_d {
                break;
            }
            best_d = next_d;
            best_t = next_t;
            if (next_t - t).abs() <= f64::EPSILON {
                break;
            }
            t = next_t;
        }
        best_t
    };
    let check_t = |t: f64, is_solver_root: bool| -> Option<(f64, f64)> {
        if !(-SQRT_EPSILON..=1.0 + SQRT_EPSILON).contains(&t) {
            return None;
        }
        let mut tc = t.clamp(0.0, 1.0);
        if is_solver_root {
            let (rel, anchor) = if closer_to_from(tc) {
                (ctrl_rel_from.as_slice(), line_seg.from)
            } else {
                (ctrl_rel_to.as_slice(), line_seg.to)
            };
            tc = polish_signed_dist(tc, rel, anchor);
        }
        let (rel, anchor, param, in_seg, uc, ep_rel, clamped_err, perp_err, line_eval_scale) =
            if closer_to_from(tc) {
                let rel = ctrl_rel_from.as_slice();
                let pt_rel = eval_rel(rel, line_seg.from, tc);
                let u = pt_rel.dot(unit_dir) / line_len;
                if !u.is_finite() {
                    return None;
                }
                let uc = u.clamp(0.0, 1.0);
                let ep_rel = line_vec * uc;
                (
                    rel,
                    line_seg.from,
                    u,
                    (0.0..=1.0).contains(&u),
                    uc,
                    ep_rel,
                    (pt_rel - ep_rel).length(),
                    (pt_rel - line_vec * u).length(),
                    (1.0 - uc) * from_mag + uc * to_mag,
                )
            } else {
                let rel = ctrl_rel_to.as_slice();
                let pt_rel = eval_rel(rel, line_seg.to, tc);
                // `s = 1 - u` retains full 53-bit precision near `u = 1` (`line_seg.to`).
                let s = -pt_rel.dot(unit_dir) / line_len;
                if !s.is_finite() {
                    return None;
                }
                let sc = s.clamp(0.0, 1.0);
                let uc = (1.0 - sc).clamp(0.0, 1.0);
                let ep_rel = -line_vec * sc;
                (
                    rel,
                    line_seg.to,
                    s,
                    (0.0..=1.0).contains(&s),
                    uc,
                    ep_rel,
                    (pt_rel - ep_rel).length(),
                    (pt_rel + line_vec * s).length(),
                    sc * from_mag + (1.0 - sc) * to_mag,
                )
            };
        let local_tol = |t_val: f64| -> f64 {
            let local_scale = curve_eval_scale(t_val).max(line_eval_scale);
            let param_quant = f64::EPSILON * t_val * deriv_rel(rel, t_val).length();
            if is_solver_root {
                (EPS_POW_2_3 * overlap_extent)
                    .max(PAIR_ROUNDOFF_EPSILON * local_scale)
                    .max(param_quant)
            } else {
                PAIR_ROUNDOFF_EPSILON * local_scale
            }
        };
        let tol = local_tol(tc);
        if (-SQRT_EPSILON..=1.0 + SQRT_EPSILON).contains(&param) && clamped_err <= tol {
            return Some((tc, uc));
        }
        // When `pt` lies on the infinite line but `u` slightly overhangs `[0, 1]` at a grazing
        // crossing (`sin θ << 1`), ULP noise slides `pt` along the line by `ULP / sin θ`.
        // Project the clamped line endpoint `ep` onto `curve` via up to 4 Gauss–Newton steps
        // (so non-zero curvature/acceleration `O(dt² · |C''|)` converges quadratically) and
        // accept only if the true Euclidean distance `|curve(t_ep) - ep| <= tol`.
        if !in_seg && perp_err <= tol {
            let (best_t, _, best_err) = project_point_onto_curve(
                |t_eval| {
                    let p = eval_rel(rel, anchor, t_eval);
                    let d = deriv_rel(rel, t_eval);
                    (Vec2::new(p.x, p.y), Vec2::new(d.x, d.y))
                },
                Vec2::new(ep_rel.x, ep_rel.y),
                tc,
            );
            if best_err <= local_tol(best_t) {
                return Some((best_t, uc));
            }
        }
        None
    };
    let hits = clean_intersections(
        roots
            .into_iter()
            .filter_map(|t| check_t(t, true))
            .chain([0.0, 1.0].into_iter().filter_map(|t| check_t(t, false))),
    );
    // Bézout bound: a non-collinear degree-`C::DEGREE` curve intersects a line at most
    // `C::DEGREE` times; merge the closest `(t, u)` duplicate cluster (e.g. an endpoint seed
    // paired with a ULP-perturbed solver root at huge offsets) rather than truncating by residual.
    bezier::enforce_bezout_bound(curve, line_seg, hits, C::DEGREE)
}

/// Shared `Quad × LineSegment` and `Cubic × LineSegment` intersection pipeline:
/// bounding-box early exit, collinear rejection, degree-2/degree-3 signed-distance solve,
/// and root projection/filtering.
fn intersect_bezier_line<C: BezierCurve>(
    curve: &C,
    line_seg: &LineSegment,
) -> SmallVec<[(f64, f64); 3]> {
    if !line_seg.from.x.is_finite()
        || !line_seg.from.y.is_finite()
        || !line_seg.to.x.is_finite()
        || !line_seg.to.y.is_finite()
        || !curve
            .control_points()
            .iter()
            .all(|p| p.x.is_finite() && p.y.is_finite())
    {
        return smallvec![];
    }
    let b1 = curve.fast_bounding_box();
    let b2 = line_seg.bounding_box();
    let coord_scale = b1.max_abs().max(b2.max_abs());
    if !b1.intersects_with_margin(&b2, PAIR_ROUNDOFF_EPSILON * coord_scale) {
        return smallvec![];
    }
    let line_vec = line_seg.to_vector();
    let line_len = line_vec.length();
    if line_len == 0.0 || !line_len.is_finite() {
        return smallvec![];
    }
    let unit_dir = line_vec.normalize();
    let unit_normal = unit_dir.perp();
    // Anchor signed-distance evaluation at whichever line endpoint is closer to the curve so a
    // faraway endpoint does not inject catastrophic cancellation into `p - anchor`.
    let c_mid = Point::new(
        f64::midpoint(b1.min.x, b1.max.x),
        f64::midpoint(b1.min.y, b1.max.y),
    );
    let anchor = if (c_mid - line_seg.from).max_abs() <= (c_mid - line_seg.to).max_abs() {
        line_seg.from
    } else {
        line_seg.to
    };
    let anchor_scale = b1.max_abs().max(anchor.max_abs());
    let max_dist = curve
        .control_points()
        .iter()
        .map(|&p| (p - anchor).dot(unit_normal).abs())
        .fold(0.0_f64, f64::max);
    let overlap_extent = b1.width().max(b1.height()).min(line_len);
    let collinear_tol = (EPS_POW_2_3 * overlap_extent).max(PAIR_ROUNDOFF_EPSILON * anchor_scale);
    if max_dist <= collinear_tol {
        return smallvec![];
    }

    filter_line_segment_roots(
        curve,
        line_seg,
        line_len,
        unit_dir,
        overlap_extent,
        curve.solve_signed_distance(anchor, unit_normal),
    )
}

impl Intersections<QuadraticBezierSegment> for LineSegment {
    fn intersections(&self, quad: &QuadraticBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        quad.intersections(self)
            .into_iter()
            .map(|(t, u)| (u, t))
            .collect()
    }
}

impl Intersections<CubicBezierSegment> for LineSegment {
    fn intersections(&self, cubic: &CubicBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        cubic
            .intersections(self)
            .into_iter()
            .map(|(t, u)| (u, t))
            .collect()
    }
}

impl Intersections<SvgArc> for LineSegment {
    fn intersections(&self, svg_arc: &SvgArc) -> SmallVec<[(f64, f64); 3]> {
        svg_arc
            .intersections(self)
            .into_iter()
            .map(|(t, u)| (u, t))
            .collect()
    }
}

impl Intersections<LineSegment> for CubicBezierSegment {
    fn intersections(&self, line_seg: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        intersect_bezier_line(self, line_seg)
    }
}

impl Intersections<LineSegment> for QuadraticBezierSegment {
    fn intersections(&self, line_seg: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        intersect_bezier_line(self, line_seg)
    }
}

impl Intersections<SvgArc> for CubicBezierSegment {
    fn intersections(&self, svg_arc: &SvgArc) -> SmallVec<[(f64, f64); 3]> {
        svg_arc
            .intersections(self)
            .into_iter()
            .map(|(t, u)| (u, t))
            .collect()
    }
}

impl Intersections<SvgArc> for QuadraticBezierSegment {
    fn intersections(&self, svg_arc: &SvgArc) -> SmallVec<[(f64, f64); 3]> {
        svg_arc
            .intersections(self)
            .into_iter()
            .map(|(t, u)| (u, t))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::primitives::point;

    #[test]
    fn cubic_intersections_rejects_near_miss_false_positive() {
        let quad = QuadraticBezierSegment {
            from: point(1.0, 0.0),
            ctrl: point(0.0, 1.0),
            to: point(-0.015_625, -2.775_557_561_562_891_4e-17),
        };
        let cubic = CubicBezierSegment {
            from: point(1.0, 0.0),
            ctrl1: point(0.0, -1.0),
            ctrl2: point(-1.0, 0.0),
            to: point(0.0, 0.0),
        };

        for (t, u) in quad.intersections(&cubic) {
            let dist = (quad.sample(t) - cubic.sample(u)).length();
            assert!(dist <= 1e-6, "false positive at ({t}, {u}): dist={dist}");
        }
    }

    #[test]
    fn near_closed_cubic_spike_is_symmetric() {
        let spike = CubicBezierSegment {
            from: point(0.0, -3.136_978_048_174_959e-11),
            ctrl1: point(0.0, 0.0),
            ctrl2: point(0.0, 35.0),
            to: point(5.595_022_794_059_641e-10, 0.0),
        };
        let other = CubicBezierSegment {
            from: point(-20.0, 0.0),
            ctrl1: point(0.0, 0.0),
            ctrl2: point(11.0, 0.0),
            to: point(0.0, 40.0),
        };
        let forward = spike.intersections(&other);
        let reverse = other.intersections(&spike);
        assert_eq!(forward.len(), 2, "forward={forward:?}");
        assert_eq!(reverse.len(), 2, "reverse={reverse:?}");
    }

    #[test]
    fn cubic_line_intersections_rejects_near_miss_root() {
        let line = LineSegment {
            from: point(0.0, 0.0),
            to: point(2.471_150_033_578_34e-5, 31.0),
        };
        let cubic = CubicBezierSegment {
            from: point(0.0, 0.0),
            ctrl1: point(13.290_301_503_907_045, 0.0),
            ctrl2: point(13.290_301_503_907_045, 2.0),
            to: point(0.0, -1.0),
        };
        for (t, u) in cubic.intersections(&line) {
            let dist = (cubic.sample(t) - line.sample(u)).length();
            assert!(dist <= 1e-6, "bogus root at ({t}, {u}): dist={dist}");
        }
    }

    #[test]
    fn cubic_line_intersections_exact_on_cusp_cubic() {
        let cubic = CubicBezierSegment {
            from: point(0.0, 0.0),
            ctrl1: point(49.0, 3.0),
            ctrl2: point(49.0, 0.0),
            to: point(49.0, 0.0),
        };
        let crossing = cubic.sample(0.25);
        let normal = cubic.derivative(0.25).normalize().perp();
        let line = LineSegment {
            from: crossing - normal,
            to: crossing + normal,
        };
        let isects = cubic.intersections(&line);
        let &[(t, u)] = isects.as_slice() else {
            panic!("expected 1 intersection, got {isects:?}");
        };
        assert!((t - 0.25).abs() < 1e-10, "t={t}");
        assert!((u - 0.5).abs() < 1e-10, "u={u}");
    }

    #[test]
    fn zoomed_slow_endpoint_cubic_collinear_quad_finds_endpoint_crossing() {
        let cubic = CubicBezierSegment {
            from: point(0.0, 0.0),
            ctrl1: point(0.0, 10_666.67),
            ctrl2: point(0.0, 16_000.0),
            to: point(-0.001, 16_000.001),
        };
        let crossing = cubic.to;
        let step = crate::geom::primitives::vector(0.036_64, 0.007_99);
        let quad = QuadraticBezierSegment {
            from: crossing + step,
            ctrl: crossing + step,
            to: crossing - step * 3.0,
        };
        let fwd = cubic.intersections(&quad);
        assert!(
            fwd.iter()
                .any(|&(t, u)| (t - 1.0).abs() <= 1e-6 && (u - 0.5).abs() <= 1e-6),
            "missed zoomed slow-endpoint crossing (1.0, 0.5): got {fwd:?}"
        );
        let rev = quad.intersections(&cubic);
        assert!(
            rev.iter()
                .any(|&(u, t)| (t - 1.0).abs() <= 1e-6 && (u - 0.5).abs() <= 1e-6),
            "missed reversed zoomed slow-endpoint crossing (0.5, 1.0): got {rev:?}"
        );
    }

    #[test]
    fn degenerate_zero_length_line_has_no_intersections() {
        let zero_line = LineSegment {
            from: point(1.0, 1.0),
            to: point(1.0, 1.0),
        };
        let line = LineSegment {
            from: point(0.0, 0.0),
            to: point(2.0, 2.0),
        };
        let quad = QuadraticBezierSegment {
            from: point(0.0, 0.0),
            ctrl: point(1.0, 2.0),
            to: point(2.0, 0.0),
        };
        let cubic = quad.to_cubic();
        assert!(!line.intersects(&zero_line));
        assert!(!quad.intersects(&zero_line));
        assert!(!cubic.intersects(&zero_line));
    }

    #[derive(Clone, Copy, Debug)]
    enum TestCurve {
        Line(LineSegment),
        Quad(QuadraticBezierSegment),
        Cubic(CubicBezierSegment),
        Arc(SvgArc),
    }

    impl TestCurve {
        fn draw(tc: &hegel::TestCase, bounds: crate::geom::primitives::Box2D) -> Self {
            use hegel::generators as gs;

            use crate::geom::test_generators::{
                cubic_bezier, line_segment, quadratic_bezier, straight_line_svg_arc, svg_arc,
            };

            match tc.draw(gs::integers::<u8>().min_value(0).max_value(4)) {
                0 => Self::Line(tc.draw(line_segment(bounds))),
                1 => Self::Quad(tc.draw(quadratic_bezier(bounds))),
                2 => Self::Cubic(tc.draw(cubic_bezier(bounds))),
                3 => Self::Arc(tc.draw(svg_arc(bounds))),
                _ => {
                    tc.event("arc/zero_radius_straight_line");
                    Self::Arc(tc.draw(straight_line_svg_arc(bounds)))
                }
            }
        }

        /// Draws a curve pair mixing same-scale pairs with unbalanced multiscale pairs (one
        /// endpoint stretched to `10^6..10^12` or a huge-radius near-full arc paired with a
        /// normal curve near its gap) to catch global-scale tolerance inflation and far-endpoint
        /// cancellation across all intersection solvers.
        fn draw_multiscale_pair(
            tc: &hegel::TestCase,
            bounds: crate::geom::primitives::Box2D,
        ) -> (Self, Self) {
            use hegel::generators as gs;

            use crate::geom::test_generators::{coord, svg_arc};

            match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
                0 => {
                    tc.event("pair_scale/unbalanced_far_endpoint");
                    let a = Self::draw(tc, bounds);
                    let far = 10.0_f64.powf(tc.draw(coord(6.0, 12.0)));
                    let sign = if tc.draw(gs::booleans()) { 1.0 } else { -1.0 };
                    let stretch_from = tc.draw(gs::booleans());
                    let far_pt = point(sign * far, tc.draw(coord(-10.0, 10.0)));
                    let b = match Self::draw(tc, bounds) {
                        Self::Line(mut l) => {
                            if stretch_from {
                                l.from = far_pt;
                            } else {
                                l.to = far_pt;
                            }
                            Self::Line(l)
                        }
                        Self::Quad(mut q) => {
                            if stretch_from {
                                q.from = far_pt;
                            } else {
                                q.to = far_pt;
                            }
                            Self::Quad(q)
                        }
                        Self::Cubic(mut c) => {
                            if stretch_from {
                                c.from = far_pt;
                            } else {
                                c.to = far_pt;
                            }
                            Self::Cubic(c)
                        }
                        Self::Arc(mut s) => {
                            if stretch_from {
                                s.from = far_pt;
                            } else {
                                s.to = far_pt;
                            }
                            Self::Arc(s)
                        }
                    };
                    if tc.draw(gs::booleans()) {
                        (a, b)
                    } else {
                        (b, a)
                    }
                }
                1 => {
                    tc.event("pair_scale/huge_near_full_arc");
                    let r_big = 10.0_f64.powf(tc.draw(coord(6.0, 11.0)));
                    let mut big_arc = tc.draw(svg_arc(bounds));
                    big_arc.radii = crate::geom::primitives::vector(r_big, r_big);
                    big_arc.flags.large_arc = true;
                    let other = Self::draw(tc, bounds);
                    if tc.draw(gs::booleans()) {
                        (Self::Arc(big_arc), other)
                    } else {
                        (other, Self::Arc(big_arc))
                    }
                }
                _ => (Self::draw(tc, bounds), Self::draw(tc, bounds)),
            }
        }

        fn sample(&self, t: f64) -> Point {
            match self {
                Self::Line(c) => c.sample(t),
                Self::Quad(c) => c.sample(t),
                Self::Cubic(c) => c.sample(t),
                Self::Arc(c) => c.sample(t),
            }
        }

        fn transformed(&self, t: &crate::geom::primitives::Transform) -> Self {
            use crate::geom::traits::Transformable;

            match self {
                Self::Line(c) => Self::Line(c.transformed(t)),
                Self::Quad(c) => Self::Quad(c.transformed(t)),
                Self::Cubic(c) => Self::Cubic(c.transformed(t)),
                Self::Arc(c) => Self::Arc(c.transformed(t)),
            }
        }

        fn derivative(&self, t: f64) -> crate::geom::primitives::Vector {
            match self {
                Self::Line(c) => c.derivative(t),
                Self::Quad(c) => c.derivative(t),
                Self::Cubic(c) => c.derivative(t),
                Self::Arc(c) => c.derivative(t),
            }
        }

        fn bounding_box(&self) -> crate::geom::primitives::Box2D {
            match self {
                Self::Line(c) => c.bounding_box(),
                Self::Quad(c) => c.bounding_box(),
                Self::Cubic(c) => c.bounding_box(),
                Self::Arc(c) => c.bounding_box(),
            }
        }

        fn reversed(&self) -> Self {
            match self {
                Self::Line(c) => Self::Line(c.reversed()),
                Self::Quad(c) => Self::Quad(c.reversed()),
                Self::Cubic(c) => Self::Cubic(c.reversed()),
                Self::Arc(c) => Self::Arc(c.reversed()),
            }
        }

        fn split(&self, s: f64) -> (Self, Self) {
            match self {
                Self::Line(c) => {
                    let (a, b) = c.split(s);
                    (Self::Line(a), Self::Line(b))
                }
                Self::Quad(c) => {
                    let (a, b) = c.split(s);
                    (Self::Quad(a), Self::Quad(b))
                }
                Self::Cubic(c) => {
                    let (a, b) = c.split(s);
                    (Self::Cubic(a), Self::Cubic(b))
                }
                Self::Arc(c) => {
                    let (a, b) = c.split(s);
                    (Self::Arc(a), Self::Arc(b))
                }
            }
        }

        fn split_range(&self, range: core::ops::Range<f64>) -> Self {
            match self {
                Self::Line(c) => Self::Line(c.split_range(range)),
                Self::Quad(c) => Self::Quad(c.split_range(range)),
                Self::Cubic(c) => Self::Cubic(c.split_range(range)),
                Self::Arc(c) => Self::Arc(c.split_range(range)),
            }
        }

        const fn bezout_bound(&self, other: &Self) -> usize {
            let (a, b) = if self.kind_rank() <= other.kind_rank() {
                (self.kind_rank(), other.kind_rank())
            } else {
                (other.kind_rank(), self.kind_rank())
            };
            match (a, b) {
                (0, 0 | 1 | 3) => 2,
                (0, 2) => 3,
                (1, 1 | 3) | (3, 3) => 4,
                (1, 2) | (2, 3) => 6,
                _ => 9,
            }
        }

        const fn kind_rank(&self) -> u8 {
            match self {
                Self::Line(_) => 0,
                Self::Quad(_) => 1,
                Self::Cubic(_) => 2,
                Self::Arc(_) => 3,
            }
        }

        const fn pair_label(&self, other: &Self) -> &'static str {
            let (a, b) = if self.kind_rank() <= other.kind_rank() {
                (self.kind_rank(), other.kind_rank())
            } else {
                (other.kind_rank(), self.kind_rank())
            };
            match (a, b) {
                (0, 0) => "pair/Line×Line",
                (0, 1) => "pair/Line×Quad",
                (0, 2) => "pair/Line×Cubic",
                (0, 3) => "pair/Line×Arc",
                (1, 1) => "pair/Quad×Quad",
                (1, 2) => "pair/Quad×Cubic",
                (1, 3) => "pair/Quad×Arc",
                (2, 2) => "pair/Cubic×Cubic",
                (2, 3) => "pair/Cubic×Arc",
                _ => "pair/Arc×Arc",
            }
        }

        fn intersections(&self, other: &Self) -> SmallVec<[(f64, f64); 3]> {
            match (self, other) {
                (Self::Line(a), Self::Line(b)) => a.intersections(b),
                (Self::Line(a), Self::Quad(b)) => a.intersections(b),
                (Self::Line(a), Self::Cubic(b)) => a.intersections(b),
                (Self::Line(a), Self::Arc(b)) => a.intersections(b),
                (Self::Quad(a), Self::Line(b)) => a.intersections(b),
                (Self::Quad(a), Self::Quad(b)) => a.intersections(b),
                (Self::Quad(a), Self::Cubic(b)) => a.intersections(b),
                (Self::Quad(a), Self::Arc(b)) => a.intersections(b),
                (Self::Cubic(a), Self::Line(b)) => a.intersections(b),
                (Self::Cubic(a), Self::Quad(b)) => a.intersections(b),
                (Self::Cubic(a), Self::Cubic(b)) => a.intersections(b),
                (Self::Cubic(a), Self::Arc(b)) => a.intersections(b),
                (Self::Arc(a), Self::Line(b)) => a.intersections(b),
                (Self::Arc(a), Self::Quad(b)) => a.intersections(b),
                (Self::Arc(a), Self::Cubic(b)) => a.intersections(b),
                (Self::Arc(a), Self::Arc(b)) => a.intersections(b),
            }
        }
    }

    const BOUNDS: crate::geom::primitives::Box2D =
        crate::geom::primitives::Box2D::new(Point::new(-30.0, -30.0), Point::new(30.0, 30.0));

    fn is_transverse(a: &TestCurve, b: &TestCurve, t: f64, u: f64) -> bool {
        let d1 = a.derivative(t);
        let d2 = b.derivative(u);
        let l1 = d1.length();
        let l2 = d2.length();
        l1 >= 0.05 && l2 >= 0.05 && d1.cross(d2).abs() > 0.05 * l1 * l2
    }

    fn is_transverse_interior(a: &TestCurve, b: &TestCurve, t: f64, u: f64) -> bool {
        (1e-3..=1.0 - 1e-3).contains(&t)
            && (1e-3..=1.0 - 1e-3).contains(&u)
            && is_transverse(a, b, t, u)
    }

    /// Soundness, domain `[0, 1]²`, Bézout-bound, and deduplication oracle shared across all
    /// intersection property tests (catches false positives, out-of-range parameters, and
    /// unmerged duplicate roots).
    fn assert_intersections_sound_and_distinct(
        c1: &TestCurve,
        c2: &TestCurve,
        hits: &[(f64, f64)],
        ctx: &str,
    ) {
        assert!(
            hits.len() <= c1.bezout_bound(c2),
            "{ctx}: intersections {} exceeded Bézout bound {} for {c1:?} × {c2:?}: {hits:?}",
            hits.len(),
            c1.bezout_bound(c2)
        );
        let b1 = c1.bounding_box();
        let b2 = c2.bounding_box();
        let e1 = b1.width().max(b1.height());
        let e2 = b2.width().max(b2.height());
        let pair_scale = if e1 > 0.0 && e2 > 0.0 {
            e1.min(e2)
        } else {
            e1.max(e2)
        };
        let is_curved_arc = |c: &TestCurve| match c {
            TestCurve::Arc(a) => a.to_curved_double_double_arc().is_some(),
            _ => false,
        };
        let has_curved_arc = is_curved_arc(c1) || is_curved_arc(c2);

        for (i, &(t, u)) in hits.iter().enumerate() {
            assert!(
                t.is_finite()
                    && u.is_finite()
                    && (0.0..=1.0).contains(&t)
                    && (0.0..=1.0).contains(&u),
                "{ctx}: out-of-range or non-finite intersection ({t}, {u}) for {c1:?} × {c2:?}"
            );
            for &(ot, ou) in hits.iter().skip(i + 1) {
                assert!(
                    (t - ot).abs() >= SQRT_EPSILON || (u - ou).abs() >= SQRT_EPSILON,
                    "{ctx}: duplicate intersection ({t}, {u}) vs ({ot}, {ou}) in {hits:?}"
                );
            }
            let p1 = c1.sample(t);
            let p2 = c2.sample(u);
            let residual = (p1 - p2).length();
            let d1 = c1.derivative(t).length();
            let d2 = c2.derivative(u).length();
            // Account for irreducible 1-ULP quantization of returned `(t: f64, u: f64)`.
            let param_quant = if d1.is_finite() && d2.is_finite() {
                f64::EPSILON * (t * d1 + u * d2)
            } else {
                0.0
            };
            let local_coord_scale = p1.x.abs().max(p1.y.abs()).max(p2.x.abs()).max(p2.y.abs());
            let base_tol = if has_curved_arc {
                (1e-4 * pair_scale).max(1e-9 * local_coord_scale)
            } else {
                (4e-6 * pair_scale).max(1e-10 * local_coord_scale)
            };
            let tol = base_tol + param_quant;
            assert!(
                residual <= tol,
                "{ctx}: unsound intersection ({t}, {u}) residual {residual:e} > {tol:e} (pair_scale={pair_scale:e}, local_scale={local_coord_scale:e}, param_quant={param_quant:e}, p1={p1:?}, p2={p2:?}) for {c1:?} × {c2:?}"
            );
        }
    }

    #[hegel::test]
    fn intersections_are_invariant_under_rigid_transform(tc: hegel::TestCase) {
        use core::f64::consts::TAU;

        use crate::geom::{
            primitives::{Angle, Transform, vector},
            test_generators::{affine_transform, coord},
        };

        let (c1, c2) = TestCurve::draw_multiscale_pair(&tc, BOUNDS);
        tc.event(c1.pair_label(&c2));
        let angle = Angle::radians(tc.draw(coord(-TAU, TAU)));
        // Mix proper rotations (`det = +1`), exact axis swap `(x, y) ↔ (y, x)`, and arbitrary
        // reflections (`det = -1`) to catch `rx/ry` or orientation asymmetries immediately.
        let linear = match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(2),
        ) {
            0 => {
                tc.event("isometry/proper_rotation");
                Transform::rotation(angle)
            }
            1 => {
                tc.event("isometry/axis_swap");
                Transform::new(0.0, 1.0, 1.0, 0.0, 0.0, 0.0)
            }
            _ => {
                tc.event("isometry/reflection");
                Transform::scale(-1.0, 1.0).then_rotate(angle)
            }
        };
        // Mix moderate (`1e2`) through extreme (`1e4`, `1e8`, `1e12`) translations to stress
        // `coord_scale >> extent` conditioning across all solvers.
        let offset_bound = match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(3),
        ) {
            0 => {
                tc.event("offset/moderate");
                100.0
            }
            1 => {
                tc.event("offset/large_1e4");
                1e4
            }
            2 => {
                tc.event("offset/huge_1e8");
                1e8
            }
            _ => {
                tc.event("offset/extreme_1e12");
                1e12
            }
        };
        let tx = tc.draw(coord(-offset_bound, offset_bound));
        let ty = tc.draw(coord(-offset_bound, offset_bound));
        let rigid = linear.then_translate(vector(tx, ty));
        let aff = tc.draw(affine_transform(3.0, 50.0));
        let split_s = tc.draw(coord(0.1, 0.9));

        let orig = c1.intersections(&c2);
        if let (TestCurve::Line(l1), TestCurve::Line(l2)) = (c1, c2) {
            assert_eq!(l1.intersects(&l2), !orig.is_empty());
        }
        // 1. Soundness, domain `[0, 1]²`, Bézout degree bound, and deduplication.
        assert_intersections_sound_and_distinct(&c1, &c2, &orig, "rigid/orig");
        // 2. Disjoint bounding boxes imply empty intersections.
        if !c1
            .bounding_box()
            .intersects_with_margin(&c2.bounding_box(), 1e-5)
        {
            tc.event("isects/disjoint_bbox");
            assert!(
                orig.is_empty(),
                "disjoint bboxes produced intersections {orig:?} for {c1:?} × {c2:?}"
            );
        }

        match orig.len() {
            0 => tc.event("isects/0"),
            1 => tc.event("isects/1"),
            2 => tc.event("isects/2"),
            _ => tc.event("isects/3+"),
        }
        tc.target_labelled(
            f64::from(u32::try_from(orig.len()).expect("intersection count fits in u32")),
            "intersection_count",
        );

        let tc1 = c1.transformed(&rigid);
        let tc2 = c2.transformed(&rigid);
        let moved = tc1.intersections(&tc2);
        let swapped = c2.intersections(&c1);
        let rev_c1_curve = c1.reversed();
        let rev_c1 = rev_c1_curve.intersections(&c2);
        let rev_c2_curve = c2.reversed();
        let rev_c2 = c1.intersections(&rev_c2_curve);
        let (c1_left, c1_right) = c1.split(split_s);
        let left_isects = c1_left.intersections(&c2);
        let right_isects = c1_right.intersections(&c2);
        let ac1 = c1.transformed(&aff);
        let ac2 = c2.transformed(&aff);
        let aff_isects = ac1.intersections(&ac2);

        assert_intersections_sound_and_distinct(&tc1, &tc2, &moved, "rigid/moved");
        assert_intersections_sound_and_distinct(&c2, &c1, &swapped, "rigid/swapped");
        assert_intersections_sound_and_distinct(&rev_c1_curve, &c2, &rev_c1, "rigid/reversed_c1");
        assert_intersections_sound_and_distinct(&c1, &rev_c2_curve, &rev_c2, "rigid/reversed_c2");
        assert_intersections_sound_and_distinct(&c1_left, &c2, &left_isects, "rigid/left");
        assert_intersections_sound_and_distinct(&c1_right, &c2, &right_isects, "rigid/right");
        assert_intersections_sound_and_distinct(&ac1, &ac2, &aff_isects, "rigid/affine");

        // Measure the actual geometric perturbation introduced by `f64` coordinate quantization
        // (including SVG F.6.5 near-semicircle/near-full center reconstruction drift under large
        // `1e8..1e12` offsets) via 5 sample points along each curve, floored by the irreducible
        // `f64::EPSILON * moved_coord_scale` grid step (which cancels out in `sample_drift` when
        // both endpoints land on the same `ULP(tx)` grid point).
        let sample_drift = |orig_c: &TestCurve, moved_c: &TestCurve| -> f64 {
            [0.0, 0.25, 0.5, 0.75, 1.0]
                .into_iter()
                .map(|s| (moved_c.sample(s) - rigid.transform_point(orig_c.sample(s))).length())
                .fold(0.0_f64, f64::max)
        };
        let moved_union = tc1.bounding_box().union(&tc2.bounding_box());
        let moved_coord_scale = moved_union
            .min
            .x
            .abs()
            .max(moved_union.min.y.abs())
            .max(moved_union.max.x.abs())
            .max(moved_union.max.y.abs());
        let geom_drift = sample_drift(&c1, &tc1)
            .max(sample_drift(&c2, &tc2))
            .max(f64::EPSILON * moved_coord_scale);
        let crossing_kinematics = |a: &TestCurve, b: &TestCurve, t: f64, u: f64| -> (f64, f64) {
            let d1 = a.derivative(t);
            let d2 = b.derivative(u);
            let l1 = d1.length();
            let l2 = d2.length();
            let sin_th = if l1 > 0.0 && l2 > 0.0 {
                (d1.cross(d2).abs() / (l1 * l2)).min(1.0)
            } else {
                0.0
            };
            (l1.min(l2), sin_th)
        };

        // Every well-conditioned interior transverse crossing must be preserved across
        // rigid transforms, reflections/axis-swaps, symmetry, reversal, split locality, and
        // general affine transforms.
        for &(t, u) in &orig {
            if is_transverse_interior(&c1, &c2, t, u) {
                tc.event("isects/transverse_interior_checked");
                let (min_speed, sin_th) = crossing_kinematics(&c1, &c2, t, u);
                let param_shift = 2.0 * geom_drift / (min_speed * sin_th);
                let end_margin = 1e-3 + 10.0 * param_shift;
                if param_shift <= 1e-3
                    && (end_margin..=1.0 - end_margin).contains(&t)
                    && (end_margin..=1.0 - end_margin).contains(&u)
                {
                    let param_tol = 1e-4_f64.max(10.0 * param_shift);
                    let pt_tol = 1e-4_f64.max(10.0 * geom_drift / sin_th);
                    let expected_moved_pt = rigid.transform_point(c1.sample(t));
                    assert!(
                        moved.iter().any(|&(mt, mu)| {
                            ((mt - t).abs() <= param_tol && (mu - u).abs() <= param_tol)
                                || ((tc1.sample(mt) - expected_moved_pt).length() <= pt_tol
                                    && (tc2.sample(mu) - expected_moved_pt).length() <= pt_tol)
                        }),
                        "rigid transform dropped transverse crossing ({t}, {u}) (drift={geom_drift:e}, tol={param_tol:e}): orig={orig:?}, moved={moved:?}"
                    );
                }
                assert!(
                    swapped
                        .iter()
                        .any(|&(su, st)| (st - t).abs() <= 1e-4 && (su - u).abs() <= 1e-4),
                    "symmetry dropped transverse crossing ({t}, {u}): orig={orig:?}, swapped={swapped:?}"
                );
                assert!(
                    rev_c1
                        .iter()
                        .any(|&(rt, ru)| (rt - (1.0 - t)).abs() <= 1e-4 && (ru - u).abs() <= 1e-4),
                    "c1 reversal dropped transverse crossing ({t}, {u}): orig={orig:?}, rev={rev_c1:?}"
                );
                assert!(
                    rev_c2
                        .iter()
                        .any(|&(rt, ru)| (rt - t).abs() <= 1e-4 && (ru - (1.0 - u)).abs() <= 1e-4),
                    "c2 reversal dropped transverse crossing ({t}, {u}): orig={orig:?}, rev={rev_c2:?}"
                );
                if t < split_s - 2e-3 {
                    let expected_t = t / split_s;
                    assert!(
                        left_isects.iter().any(|&(lt, lu)| {
                            (lt - expected_t).abs() <= 1e-3 && (lu - u).abs() <= 1e-3
                        }),
                        "split(left, s={split_s}) dropped crossing ({t}, {u}): left={left_isects:?}"
                    );
                } else if t > split_s + 2e-3 {
                    let expected_t = (t - split_s) / (1.0 - split_s);
                    assert!(
                        right_isects.iter().any(|&(rt, ru)| {
                            (rt - expected_t).abs() <= 1e-3 && (ru - u).abs() <= 1e-3
                        }),
                        "split(right, s={split_s}) dropped crossing ({t}, {u}): right={right_isects:?}"
                    );
                }
                // General affine transform may reparameterize SvgArc, so match by mapped world point.
                let expected_pt = aff.transform_point(c1.sample(t));
                let pt_scale = expected_pt.x.abs().max(expected_pt.y.abs()).max(1.0);
                assert!(
                    aff_isects.iter().any(|&(at, au)| {
                        (ac1.sample(at) - expected_pt).length() <= 1e-3 * pt_scale
                            && (ac2.sample(au) - expected_pt).length() <= 1e-3 * pt_scale
                    }),
                    "affine transform dropped crossing ({t}, {u}) -> {expected_pt:?}: aff={aff_isects:?}"
                );
            }
        }
        for &(t, u) in &moved {
            if is_transverse_interior(&tc1, &tc2, t, u) {
                let (min_speed, sin_th) = crossing_kinematics(&tc1, &tc2, t, u);
                let param_shift = 2.0 * geom_drift / (min_speed * sin_th);
                let end_margin = 1e-3 + 10.0 * param_shift;
                if param_shift <= 1e-3
                    && (end_margin..=1.0 - end_margin).contains(&t)
                    && (end_margin..=1.0 - end_margin).contains(&u)
                {
                    let param_tol = 1e-4_f64.max(10.0 * param_shift);
                    let pt_tol = 1e-4_f64.max(10.0 * geom_drift / sin_th);
                    let moved_pt = tc1.sample(t);
                    assert!(
                        orig.iter().any(|&(ot, ou)| {
                            ((ot - t).abs() <= param_tol && (ou - u).abs() <= param_tol)
                                || ((rigid.transform_point(c1.sample(ot)) - moved_pt).length()
                                    <= pt_tol
                                    && (rigid.transform_point(c2.sample(ou)) - moved_pt).length()
                                        <= pt_tol)
                        }),
                        "rigid transform invented transverse crossing ({t}, {u}) (drift={geom_drift:e}, tol={param_tol:e}): orig={orig:?}, moved={moved:?}"
                    );
                }
            }
        }
    }

    #[hegel::test]
    fn planted_transverse_crossing_is_found_for_all_curve_pairs(tc: hegel::TestCase) {
        use core::f64::consts::PI;

        use crate::geom::{
            primitives::{Angle, Transform},
            test_generators::coord,
        };

        // Constructively ensure non-degenerate tangent speed at the crossing parameter:
        // if a curve has a cusp or tiny speed at the drawn parameter, try a fallback interior
        // parameter and scale up if needed.
        let ensure_speed = |mut c: TestCurve, mut s: f64| -> (TestCurve, f64) {
            if c.derivative(s).length() < 1e-6 {
                for cand in [0.5, 0.25, 0.75, 0.37, 0.63] {
                    if c.derivative(cand).length() >= 1e-6 {
                        s = cand;
                        break;
                    }
                }
            }
            let speed = c.derivative(s).length();
            if speed < 0.1 && speed > 0.0 {
                // Cap scale-up so micro-sweep arcs (`1e-11` rad) don't explode coordinates to
                // `1e11` where 1 ULP (`1.5e-5`) exceeds the test's `1e-4` parameter tolerance.
                let factor = (0.15 / speed).min(1e3);
                c = c.transformed(&Transform::scale(factor, factor));
            }
            (c, s)
        };

        let mut grazing_line_mode = false;
        let (raw_c1, raw_c2, prefer_pole_u0) = match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(9),
        ) {
            0 => {
                // Dedicated circle × circle regime to ensure `intersect_circles` crossing paths are hit.
                let mk_circle = |tc: &hegel::TestCase| -> TestCurve {
                    use core::f64::consts::{PI, TAU};

                    use crate::geom::{
                        curves::Arc,
                        primitives::vector,
                        test_generators::{MIN_LEN, point_in},
                    };

                    let r = tc.draw(coord(0.5, 15.0));
                    let start = Angle::radians(tc.draw(coord(0.0, TAU)));
                    let sign = if tc.draw(hegel::generators::booleans()) {
                        1.0
                    } else {
                        -1.0
                    };
                    let sweep = Angle::radians(sign * tc.draw(coord(0.2, TAU - 0.2)));
                    let center = tc.draw(point_in(BOUNDS));
                    let mut arc = Arc {
                        center,
                        radii: vector(r, r),
                        start_angle: start,
                        sweep_angle: sweep,
                        x_rotation: Angle::zero(),
                    };
                    if (arc.end() - arc.start()).length() < MIN_LEN {
                        arc.sweep_angle = Angle::radians(sign * PI);
                    }
                    TestCurve::Arc(arc.to_svg_arc())
                };
                if tc.draw(
                    hegel::generators::integers::<u8>()
                        .min_value(0)
                        .max_value(3),
                ) == 0
                {
                    use core::f64::consts::TAU;

                    use crate::geom::{primitives::vector, traits::Transformable};

                    // Near-concentric equal circles offset by `d ∈ [1e-8, 1e-4] · r`: must find the
                    // crossing rather than falsely treating them as concentric.
                    tc.event("pair/Circle×Circle_near_concentric");
                    let r = tc.draw(coord(0.5, 15.0));
                    let offset = r * 10.0_f64.powf(tc.draw(coord(-8.0, -4.0)));
                    let rot = Angle::radians(tc.draw(coord(0.0, TAU)));
                    let center = tc.draw(crate::geom::test_generators::point_in(BOUNDS));
                    let xform = Transform::rotation(rot).then_translate(center - Point::zero());
                    let c1 = crate::geom::curves::Arc {
                        center: Point::zero(),
                        radii: vector(r, r),
                        start_angle: Angle::zero(),
                        sweep_angle: Angle::radians(PI),
                        x_rotation: Angle::zero(),
                    }
                    .to_svg_arc()
                    .transformed(&xform);
                    let c2 = crate::geom::curves::Arc {
                        center: Point::new(offset, 0.0),
                        radii: vector(r, r),
                        start_angle: Angle::zero(),
                        sweep_angle: Angle::radians(PI),
                        x_rotation: Angle::zero(),
                    }
                    .to_svg_arc()
                    .transformed(&xform);
                    let hits = c1.intersections(&c2);
                    assert_eq!(
                        hits.len(),
                        1,
                        "near-concentric equal circles (r={r}, offset={offset:e}) expected 1 hit, got {hits:?}"
                    );
                    return;
                }
                tc.event("pair/Circle×Circle");
                (mk_circle(&tc), mk_circle(&tc), false)
            }
            1 => {
                // Dedicated dual-eccentric (`100:1..1000:1 × 100:1..1000:1`) ellipse × ellipse
                // regime to stress-test `intersect_elliptical_arcs` Weierstrass conditioning.
                let mk_skinny_ellipse = |tc: &hegel::TestCase| -> TestCurve {
                    use core::f64::consts::{PI, TAU};

                    use crate::geom::{
                        curves::Arc,
                        primitives::vector,
                        test_generators::{MIN_LEN, point_in},
                    };

                    let rx = tc.draw(coord(2.0, 20.0));
                    let aspect = 10.0_f64.powf(tc.draw(coord(2.0, 3.0)));
                    let ry = rx / aspect;
                    let start = Angle::radians(tc.draw(coord(0.0, TAU)));
                    let sign = if tc.draw(hegel::generators::booleans()) {
                        1.0
                    } else {
                        -1.0
                    };
                    let sweep = Angle::radians(sign * tc.draw(coord(0.2, TAU - 0.2)));
                    let x_rotation = Angle::radians(tc.draw(coord(0.0, PI)));
                    let center = tc.draw(point_in(BOUNDS));
                    let mut arc = Arc {
                        center,
                        radii: vector(rx, ry),
                        start_angle: start,
                        sweep_angle: sweep,
                        x_rotation,
                    };
                    if (arc.end() - arc.start()).length() < MIN_LEN {
                        arc.sweep_angle = Angle::radians(sign * PI * 0.75);
                    }
                    TestCurve::Arc(arc.to_svg_arc())
                };
                tc.event("pair/SkinnyEllipse×SkinnyEllipse");
                (mk_skinny_ellipse(&tc), mk_skinny_ellipse(&tc), false)
            }
            2 => {
                // Dedicated nearly-full (`2π - δ`, `δ ∈ [1e-10, 3e-8]`) ellipse × ellipse regime
                // stressing the Weierstrass `s = ±∞` pole (`sweep >= 2π - √ε`) and endpoint wrap.
                use core::f64::consts::{PI, TAU};

                use crate::geom::{curves::Arc, primitives::vector};

                let rx1 = tc.draw(coord(2.0, 15.0));
                let ry1 = rx1 * tc.draw(coord(0.3, 0.85));
                let e1 = Arc {
                    center: Point::zero(),
                    radii: vector(rx1, ry1),
                    start_angle: Angle::radians(tc.draw(coord(0.0, TAU))),
                    sweep_angle: Angle::radians(
                        (if tc.draw(hegel::generators::booleans()) {
                            1.0
                        } else {
                            -1.0
                        }) * tc.draw(coord(0.5, PI)),
                    ),
                    x_rotation: Angle::radians(tc.draw(coord(0.0, PI))),
                }
                .to_svg_arc();
                // Keep `e2` slightly more eccentric than `e1` half the time so `e2` stays the
                // Weierstrass-parameterized arc inside `intersect_elliptical_arcs`.
                // Mix moderate gaps (`1e-9.5..1e-7.5`) with exact-pole gaps (`1e-14..1e-10`) so
                // `q4` also crosses below `DoubleDouble::DEGENERATE_COEFF_TOL`.
                let rx2 = tc.draw(coord(2.0, 15.0));
                let ry2 = rx2 * tc.draw(coord(0.15, 0.7));
                let gap = if tc.draw(hegel::generators::booleans()) {
                    10.0_f64.powf(tc.draw(coord(-9.5, -7.5)))
                } else {
                    10.0_f64.powf(tc.draw(coord(-14.0, -10.0)))
                };
                let e2 = Arc {
                    center: Point::zero(),
                    radii: vector(rx2, ry2),
                    start_angle: Angle::radians(tc.draw(coord(0.0, TAU))),
                    sweep_angle: Angle::radians(
                        (if tc.draw(hegel::generators::booleans()) {
                            1.0
                        } else {
                            -1.0
                        }) * (TAU - gap),
                    ),
                    x_rotation: Angle::radians(tc.draw(coord(0.0, PI))),
                }
                .to_svg_arc();
                tc.event("pair/Ellipse×NearlyFullEllipse");
                (TestCurve::Arc(e1), TestCurve::Arc(e2), true)
            }
            3 => {
                // Dedicated grazing endpoint regime for `Line × Line`, `Quad × Line`,
                // `Cubic × Line`, and `Quad × CollinearCubic`: shifting far from the origin lets
                // `1 ULP / sin θ` overhang exercise tangent endpoint projection on both operands.
                use crate::geom::test_generators::{cubic_bezier, line_segment, quadratic_bezier};
                let (c1, c2) = match tc.draw(
                    hegel::generators::integers::<u8>()
                        .min_value(0)
                        .max_value(3),
                ) {
                    0 => (
                        TestCurve::Line(tc.draw(line_segment(BOUNDS))),
                        TestCurve::Line(tc.draw(line_segment(BOUNDS))),
                    ),
                    1 => (
                        TestCurve::Quad(tc.draw(quadratic_bezier(BOUNDS))),
                        TestCurve::Line(tc.draw(line_segment(BOUNDS))),
                    ),
                    2 => (
                        TestCurve::Cubic(tc.draw(cubic_bezier(BOUNDS))),
                        TestCurve::Line(tc.draw(line_segment(BOUNDS))),
                    ),
                    _ => {
                        let l = tc.draw(line_segment(BOUNDS));
                        let col_cubic = CubicBezierSegment {
                            from: l.from,
                            ctrl1: l.from.lerp(l.to, 1.0 / 3.0),
                            ctrl2: l.from.lerp(l.to, 2.0 / 3.0),
                            to: l.to,
                        };
                        (
                            TestCurve::Quad(tc.draw(quadratic_bezier(BOUNDS))),
                            TestCurve::Cubic(col_cubic),
                        )
                    }
                };
                tc.event("pair/GrazingLineEndpoint");
                grazing_line_mode = true;
                (c1, c2, true)
            }
            _ => (
                TestCurve::draw(&tc, BOUNDS),
                TestCurve::draw(&tc, BOUNDS),
                false,
            ),
        };
        // Mix interior crossings with exact start/end (`t0, u0 ∈ {0.0, 1.0}`) contacts.
        let draw_param = |tc: &hegel::TestCase, tag: &'static str, prefer_end: bool| -> f64 {
            let max_bucket = if prefer_end { 2 } else { 7 };
            match tc.draw(
                hegel::generators::integers::<u8>()
                    .min_value(0)
                    .max_value(max_bucket),
            ) {
                0 => {
                    tc.event(tag);
                    0.0
                }
                1 => {
                    tc.event(tag);
                    1.0
                }
                _ => tc.draw(coord(0.05, 0.95)),
            }
        };
        let (raw_t0, raw_u0) = if grazing_line_mode {
            // Pair one curve's endpoint (`{0, 1}`) against the OTHER curve's interior (`[0.2, 0.8]`)
            // so `1 ULP / sin θ` overhang slides past `[0, 1]` on the endpoint operand while the
            // interior operand stays strictly inside `(0, 1)`.
            let end_val = if tc.draw(hegel::generators::booleans()) {
                0.0
            } else {
                1.0
            };
            let int_val = tc.draw(coord(0.2, 0.8));
            if matches!(raw_c1, TestCurve::Line(_)) && tc.draw(hegel::generators::booleans()) {
                (end_val, int_val)
            } else {
                (int_val, end_val)
            }
        } else {
            (
                draw_param(&tc, "crossing/endpoint_t0", false),
                draw_param(&tc, "crossing/endpoint_u0", prefer_pole_u0),
            )
        };
        // Occasionally shrink either normal-sized `c1` or `c2` by 100:1..10^8:1 to stress
        // extreme size-ratio pairs in both zoom directions (avoiding shrinking micro-sweep arcs).
        let (raw_c1, raw_c2) = if !prefer_pole_u0
            && tc.draw(
                hegel::generators::integers::<u8>()
                    .min_value(0)
                    .max_value(4),
            ) == 0
        {
            let shrink = 10.0_f64.powf(tc.draw(coord(-8.0, -2.0)));
            let tf = Transform::scale(shrink, shrink);
            if tc.draw(hegel::generators::booleans())
                && (raw_c1.sample(1.0) - raw_c1.sample(0.0)).length() >= 1e-2
            {
                tc.event("crossing/extreme_size_ratio_c1");
                (raw_c1.transformed(&tf), raw_c2)
            } else if (raw_c2.sample(1.0) - raw_c2.sample(0.0)).length() >= 1e-2 {
                tc.event("crossing/extreme_size_ratio_c2");
                (raw_c1, raw_c2.transformed(&tf))
            } else {
                (raw_c1, raw_c2)
            }
        } else {
            (raw_c1, raw_c2)
        };
        let (c1, t0) = ensure_speed(raw_c1, raw_t0);
        let (c2, u0) = ensure_speed(raw_c2, raw_u0);

        tc.event(c1.pair_label(&c2));

        // Constructively rotate c2 around c2(u0) to hit a drawn transverse crossing angle,
        // mixing ultra-grazing (0.000002°–3.4°), grazing (3.4°–10°), and general angles (10°–170°).
        let crossing_angle = if grazing_line_mode {
            tc.event("crossing/ultra_grazing");
            10.0_f64.powf(tc.draw(coord(-7.5, -5.0)))
        } else {
            match tc.draw(
                hegel::generators::integers::<u8>()
                    .min_value(0)
                    .max_value(3),
            ) {
                0 => {
                    tc.event("crossing/ultra_grazing");
                    10.0_f64.powf(tc.draw(coord(-6.5, -1.22)))
                }
                1 => {
                    tc.event("crossing/grazing_3_to_10deg");
                    tc.draw(coord(0.06, 0.18))
                }
                _ => {
                    let a = tc.draw(coord(0.18, PI - 0.18));
                    if (a - core::f64::consts::FRAC_PI_2).abs() <= 0.18 {
                        tc.event("crossing/near_orthogonal");
                    } else {
                        tc.event("crossing/oblique");
                    }
                    a
                }
            }
        };
        let flip = if tc.draw(hegel::generators::booleans()) {
            0.0
        } else {
            PI
        };
        tc.event_value("crossing_angle_deg", crossing_angle.to_degrees());

        let d1 = c1.derivative(t0);
        let d2 = c2.derivative(u0);
        let rot_rad = d1.y.atan2(d1.x) - d2.y.atan2(d2.x) + crossing_angle + flip;
        let p2 = c2.sample(u0);
        let crossing_pt = c1.sample(t0);
        // Center `c2` at the origin before rotating so a far-off `p2` (e.g. `x = 4000` after
        // `ensure_speed`) does not suffer `ULP(|p2|)` cancellation inside a composed matrix.
        let c2_centered = c2.transformed(&Transform::translation(-p2.x, -p2.y));
        let c2_rotated = c2_centered.transformed(
            &Transform::rotation(Angle::radians(rot_rad))
                .then_translate(crossing_pt - Point::zero()),
        );
        let residual = crossing_pt - c2_rotated.sample(u0);
        let c2_planted = c2_rotated.transformed(&Transform::translation(residual.x, residual.y));
        // Occasionally translate the entire pair far from the origin (`[-1e4, 1e4]`) so
        // `coord_scale / radius` ratios up to `~1e4` are exercised on interior and endpoint hits.
        let (c1, c2_planted) = if grazing_line_mode
            || tc.draw(
                hegel::generators::integers::<u8>()
                    .min_value(0)
                    .max_value(3),
            ) == 0
        {
            tc.event("crossing/far_from_origin");
            let tx = tc.draw(coord(-1e4, 1e4));
            let ty = tc.draw(coord(-1e4, 1e4));
            let shift = Transform::translation(tx, ty);
            (c1.transformed(&shift), c2_planted.transformed(&shift))
        } else {
            (c1, c2_planted)
        };
        // If either curve is a near-semicircle or skinny SvgArc whose endpoint-parameterized
        // roundtrip drifted during placement/translation, shift the non-curved-arc curve (exact
        // to machine precision) so the planted intersection actually lies on both curves.
        let is_curved_arc = |c: &TestCurve| matches!(c, TestCurve::Arc(a) if !a.is_straight_line());
        let (c1, c2_planted, crossing_pt) = if is_curved_arc(&c1) && !is_curved_arc(&c2_planted) {
            let p1 = c1.sample(t0);
            let drift = p1 - c2_planted.sample(u0);
            let shifted_c2 = if drift.x != 0.0 || drift.y != 0.0 {
                c2_planted.transformed(&Transform::translation(drift.x, drift.y))
            } else {
                c2_planted
            };
            (c1, shifted_c2, p1)
        } else {
            let p2 = c2_planted.sample(u0);
            let drift = p2 - c1.sample(t0);
            let shifted_c1 = if drift.x != 0.0 || drift.y != 0.0 {
                c1.transformed(&Transform::translation(drift.x, drift.y))
            } else {
                c1
            };
            (shifted_c1, c2_planted, p2)
        };
        // When both curves are curved endpoint-parameterized SvgArcs and one sits on an SVG F.6.5
        // center-reconstruction singularity (near-semicircle `scale ≈ 1` or near-full `2π - δ`),
        // a 1-ULP translation can shift its center beyond `f64` endpoint quantization, pushing an
        // endpoint crossing strictly outside the other arc.
        let pair_scale = crossing_pt.x.abs().max(crossing_pt.y.abs()).max(1.0);
        let planted_gap = (c1.sample(t0) - c2_planted.sample(u0)).length();
        tc.assume(planted_gap <= 2.0 * f64::EPSILON * pair_scale);
        // If a micro-sweep curve is so short relative to `pair_scale` that even across its full
        // bounding box its transverse separation `extent * sin(angle)` stays within `f64`
        // collinearity roundoff of the other curve, the pair is geometrically indistinguishable
        // from a coincident overlap in `f64` (which returns `[]` by contract).
        let min_extent = c1
            .bounding_box()
            .size()
            .length()
            .min(c2_planted.bounding_box().size().length());
        let eff_dir = |c: &TestCurve, s: f64| match c {
            TestCurve::Arc(a) if a.to_curved_double_double_arc().is_none() => a.to - a.from,
            _ => c.derivative(s),
        };
        let ad1 = eff_dir(&c1, t0);
        let ad2 = eff_dir(&c2_planted, u0);
        let sin_actual = if ad1.length() > 0.0 && ad2.length() > 0.0 {
            (ad1.cross(ad2).abs() / (ad1.length() * ad2.length())).min(1.0)
        } else {
            0.0
        };
        tc.assume(min_extent * sin_actual > 4.0 * PAIR_ROUNDOFF_EPSILON * pair_scale);

        let isects = c1.intersections(&c2_planted);
        assert_intersections_sound_and_distinct(&c1, &c2_planted, &isects, "planted/fwd");
        tc.event_value(
            "planted/total_intersections",
            f64::from(u32::try_from(isects.len()).expect("intersection count fits in u32")),
        );
        let well_conditioned = !is_curved_arc(&c1)
            && !is_curved_arc(&c2_planted)
            && crossing_angle >= 0.18
            && pair_scale <= 100.0;
        let pt_tol = if well_conditioned {
            1e-9 * pair_scale
        } else {
            1e-4
        };
        let contains_planted =
            |list: &[(f64, f64)], a: &TestCurve, b: &TestCurve, ta: f64, ub: f64| {
                list.iter().any(|&(t, u)| {
                    ((t - ta).abs() <= pt_tol && (u - ub).abs() <= pt_tol)
                        || ((a.sample(t) - crossing_pt).length() <= pt_tol
                            && (b.sample(u) - crossing_pt).length() <= pt_tol)
                })
            };
        assert!(
            contains_planted(&isects, &c1, &c2_planted, t0, u0),
            "missed planted transverse crossing ({t0}, {u0}) at {crossing_pt:?} (tol={pt_tol:e}, c1(t0)={:?}, c2(u0)={:?}, gap={planted_gap:e}) between {c1:?} and {c2_planted:?}; got {isects:?}",
            c1.sample(t0),
            c2_planted.sample(u0),
        );
        // Verify symmetry and reversal directly on planted contacts too (covering exact endpoints
        // and ultra-grazing angles that `is_transverse_interior` skips).
        let swapped = c2_planted.intersections(&c1);
        assert_intersections_sound_and_distinct(&c2_planted, &c1, &swapped, "planted/swapped");
        assert!(
            contains_planted(&swapped, &c2_planted, &c1, u0, t0),
            "planted symmetry dropped crossing ({u0}, {t0}) between {c2_planted:?} and {c1:?}; fwd={isects:?}, swapped={swapped:?}"
        );
        let c1_rev = c1.reversed();
        let rev_hits = c1_rev.intersections(&c2_planted);
        assert_intersections_sound_and_distinct(&c1_rev, &c2_planted, &rev_hits, "planted/rev");
        assert!(
            contains_planted(&rev_hits, &c1_rev, &c2_planted, 1.0 - t0, u0),
            "planted reversal dropped crossing ({}, {u0}) between {c1_rev:?} and {c2_planted:?}; fwd={isects:?}, rev={rev_hits:?}",
            1.0 - t0
        );
    }

    #[hegel::test]
    fn intersections_are_scale_invariant(tc: hegel::TestCase) {
        use hegel::generators as gs;

        use crate::geom::{primitives::Transform, test_generators::coord};

        // Mix continuous decimal scales (`10^-6..10^6`) with exact power-of-2 scales spanning
        // `2^-600..2^600` (`~2.4e-181..4.1e180`), crossing `sqrt(f64::MAX) ≈ 1.3e154` and
        // `sqrt(f64::MIN_POSITIVE) ≈ 1.5e-154` with zero mantissa rounding to expose unscaled
        // epsilons, `square_length()` underflow/overflow, and `hypot` overflow.
        let scale = match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
            0 => {
                let exp = tc.draw(coord(-6.0, 6.0));
                tc.event("scale/decimal_mid");
                10.0_f64.powf(exp)
            }
            1 => {
                tc.event("scale/pow2_extreme_small");
                let k = tc.draw(gs::integers::<i32>().min_value(-600).max_value(-30));
                2.0_f64.powi(k)
            }
            2 => {
                tc.event("scale/pow2_extreme_large");
                let k = tc.draw(gs::integers::<i32>().min_value(30).max_value(600));
                2.0_f64.powi(k)
            }
            _ => {
                tc.event("scale/pow2_mid");
                let k = tc.draw(gs::integers::<i32>().min_value(-30).max_value(30));
                2.0_f64.powi(k)
            }
        };
        let scale_tf = Transform::scale(scale, scale);

        let (c1, c2) = TestCurve::draw_multiscale_pair(&tc, BOUNDS);
        tc.event(c1.pair_label(&c2));

        let sc1 = c1.transformed(&scale_tf);
        let sc2 = c2.transformed(&scale_tf);

        let orig = c1.intersections(&c2);
        let scaled = sc1.intersections(&sc2);

        assert_intersections_sound_and_distinct(&c1, &c2, &orig, "scale/orig");
        assert_intersections_sound_and_distinct(&sc1, &sc2, &scaled, "scale/scaled");

        for &(t, u) in &orig {
            if is_transverse_interior(&c1, &c2, t, u) {
                tc.event("scale_isects/transverse_checked");
                assert!(
                    scaled
                        .iter()
                        .any(|&(st, su)| (st - t).abs() <= 1e-4 && (su - u).abs() <= 1e-4),
                    "scaling by {scale:e} dropped transverse crossing ({t}, {u}) for {c1:?} × {c2:?}: orig={orig:?}, scaled={scaled:?}"
                );
            }
        }
        for &(t, u) in &scaled {
            if is_transverse_interior(&c1, &c2, t, u) {
                assert!(
                    orig.iter()
                        .any(|&(ot, ou)| (ot - t).abs() <= 1e-4 && (ou - u).abs() <= 1e-4),
                    "scaling by {scale:e} introduced spurious transverse crossing ({t}, {u}) for {c1:?} × {c2:?}: orig={orig:?}, scaled={scaled:?}"
                );
            }
        }
    }

    /// Sub-curve restriction metamorphic invariant: for any sub-ranges `[a, b]` and `[c, d]` of
    /// `[0, 1]`, `c1.split_range(a..b) ∩ c2` and `c1.split_range(a..b) ∩ c2.split_range(c..d)`
    /// must match the correspondingly filtered & reparameterized roots of `c1 ∩ c2` in both
    /// directions (catching dropped roots, invented roots, and sub-curve conditioning regressions).
    #[hegel::test]
    fn intersections_are_consistent_under_subcurve_restriction(tc: hegel::TestCase) {
        use hegel::generators as gs;

        use crate::geom::test_generators::coord;

        let bounds = if tc.draw(gs::booleans()) {
            BOUNDS
        } else {
            crate::geom::primitives::Box2D::new(Point::new(-10.0, -10.0), Point::new(10.0, 10.0))
        };
        let c1 = TestCurve::draw(&tc, bounds);
        let c2 = TestCurve::draw(&tc, bounds);
        tc.event(c1.pair_label(&c2));

        let draw_subrange = |tc: &hegel::TestCase| -> (f64, f64) {
            let span = if tc.draw(gs::booleans()) {
                tc.draw(coord(0.15, 0.9))
            } else {
                tc.draw(coord(0.01, 0.15))
            };
            let a = match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
                0 => 0.0,
                1 => 1.0 - span,
                _ => tc.draw(coord(0.0, 1.0 - span)),
            };
            (a, (a + span).min(1.0))
        };
        let (a, b) = draw_subrange(&tc);
        let (c, d) = draw_subrange(&tc);

        let full = c1.intersections(&c2);
        assert_intersections_sound_and_distinct(&c1, &c2, &full, "subcurve/full");

        // Identical or reversed curves return `[]` by coincident-curve contract, whereas two
        // disjoint subcurves of a self-intersecting cubic legitimately intersect at its crunode.
        let same_fwd = [0.1, 0.37, 0.63, 0.9]
            .into_iter()
            .all(|t| (c1.sample(t) - c2.sample(t)).length() < 1e-9);
        let same_rev = [0.1, 0.37, 0.63, 0.9]
            .into_iter()
            .all(|t| (c1.sample(t) - c2.sample(1.0 - t)).length() < 1e-9);
        let coincident_parents = same_fwd || same_rev;

        let sub1 = c1.split_range(a..b);
        let sub2 = c2.split_range(c..d);
        let hits_sub1 = sub1.intersections(&c2);
        let hits_both = sub1.intersections(&sub2);
        assert_intersections_sound_and_distinct(&sub1, &c2, &hits_sub1, "subcurve/sub1×c2");
        assert_intersections_sound_and_distinct(&sub1, &sub2, &hits_both, "subcurve/sub1×sub2");
        if coincident_parents {
            return;
        }

        let sub_drift = |parent: &TestCurve, sub: &TestCurve, lo: f64, hi: f64| -> f64 {
            [0.0, 0.25, 0.5, 0.75, 1.0]
                .into_iter()
                .map(|s| (sub.sample(s) - parent.sample(lo + s * (hi - lo))).length())
                .fold(0.0_f64, f64::max)
        };
        let drift1 = sub_drift(&c1, &sub1, a, b);
        let drift2 = sub_drift(&c2, &sub2, c, d);
        let span1 = b - a;
        let span2 = d - c;
        let boundary_margin1 = 2e-3 * span1;
        let boundary_margin2 = 2e-3 * span2;

        // 1. Forward completeness: transverse crossings of `full` strictly inside the sub-range
        //    must appear in `sub1 × c2` (and in `sub1 × sub2` when `u ∈ (c, d)`).
        for &(t, u) in &full {
            if !is_transverse_interior(&c1, &c2, t, u) {
                continue;
            }
            if t > a + boundary_margin1 && t < b - boundary_margin1 && drift1 <= 1e-6 {
                tc.event("subcurve/forward_sub1_checked");
                let expected_t = (t - a) / span1;
                assert!(
                    hits_sub1
                        .iter()
                        .any(|&(st, su)| (st - expected_t).abs() <= 1e-3 && (su - u).abs() <= 1e-3),
                    "sub1({a}..{b}) × c2 dropped transverse crossing ({t}, {u}) -> ({expected_t}, {u}): full={full:?}, sub1={hits_sub1:?}"
                );
                if u > c + boundary_margin2 && u < d - boundary_margin2 && drift2 <= 1e-6 {
                    tc.event("subcurve/forward_both_checked");
                    let expected_u = (u - c) / span2;
                    assert!(
                        hits_both.iter().any(|&(st, su)| {
                            (st - expected_t).abs() <= 1e-3 && (su - expected_u).abs() <= 1e-3
                        }),
                        "sub1({a}..{b}) × sub2({c}..{d}) dropped transverse crossing ({t}, {u}) -> ({expected_t}, {expected_u}): full={full:?}, both={hits_both:?}"
                    );
                }
            }
        }

        // 2. Reverse soundness: interior transverse crossings of `sub1 × c2` and `sub1 × sub2`
        //    must correspond to roots in `full`.
        if drift1 <= 1e-6 {
            for &(st, u) in &hits_sub1 {
                let t = a + st * span1;
                if (2e-3..=1.0 - 2e-3).contains(&st) && is_transverse_interior(&c1, &c2, t, u) {
                    tc.event("subcurve/reverse_sub1_checked");
                    assert!(
                        full.iter()
                            .any(|&(ft, fu)| (ft - t).abs() <= 1e-3 && (fu - u).abs() <= 1e-3),
                        "sub1({a}..{b}) × c2 invented transverse crossing ({st}, {u}) -> ({t}, {u}) absent from full={full:?}"
                    );
                }
            }
        }
        if drift1 <= 1e-6 && drift2 <= 1e-6 {
            for &(st, su) in &hits_both {
                let t = a + st * span1;
                let u = c + su * span2;
                if (2e-3..=1.0 - 2e-3).contains(&st)
                    && (2e-3..=1.0 - 2e-3).contains(&su)
                    && is_transverse_interior(&c1, &c2, t, u)
                {
                    tc.event("subcurve/reverse_both_checked");
                    assert!(
                        full.iter()
                            .any(|&(ft, fu)| (ft - t).abs() <= 1e-3 && (fu - u).abs() <= 1e-3),
                        "sub1({a}..{b}) × sub2({c}..{d}) invented transverse crossing ({st}, {su}) -> ({t}, {u}) absent from full={full:?}"
                    );
                }
            }
        }
    }

    /// Independent black-box completeness oracle: densely samples both curves on a uniform
    /// parameter grid, finds every polyline segment crossing, certifies it to `< 1e-10` via an
    /// independent 2D Newton polish using only `sample`/`derivative`, and asserts that the exact
    /// algebraic solver finds every single certified transverse crossing (catching dropped roots
    /// on multi-crossing pairs).
    #[hegel::test]
    fn dense_polyline_oracle_finds_all_transverse_crossings(tc: hegel::TestCase) {
        use crate::geom::primitives::Box2D;

        const GRID: u32 = 48;

        let c1 = TestCurve::draw(&tc, BOUNDS);
        let c2 = TestCurve::draw(&tc, BOUNDS);
        tc.event(c1.pair_label(&c2));

        // Coincident curves (identical or reversed) have infinitely many intersections;
        // `Intersections` intentionally returns `[]` for them.
        let same_fwd = [0.1, 0.37, 0.63, 0.9]
            .into_iter()
            .all(|t| (c1.sample(t) - c2.sample(t)).length() < 1e-9);
        let same_rev = [0.1, 0.37, 0.63, 0.9]
            .into_iter()
            .all(|t| (c1.sample(t) - c2.sample(1.0 - t)).length() < 1e-9);
        if same_fwd || same_rev {
            return;
        }

        let actual = c1.intersections(&c2);
        assert_intersections_sound_and_distinct(&c1, &c2, &actual, "dense_oracle/actual");
        let pts1: Vec<(f64, Point)> = (0..=GRID)
            .map(|i| {
                let t = f64::from(i) / f64::from(GRID);
                (t, c1.sample(t))
            })
            .collect();
        let pts2: Vec<(f64, Point)> = (0..=GRID)
            .map(|j| {
                let u = f64::from(j) / f64::from(GRID);
                (u, c2.sample(u))
            })
            .collect();

        let mut certified_count = 0usize;
        for &[(t0, a0), (t1, a1)] in pts1.array_windows::<2>() {
            let box1 = Box2D::from_points(a0, [a1]);
            for &[(u0, b0), (u1, b1)] in pts2.array_windows::<2>() {
                let box2 = Box2D::from_points(b0, [b1]);
                if !box1.intersects(&box2) {
                    continue;
                }
                let d1 = a1 - a0;
                let d2 = b1 - b0;
                let denom = d1.cross(d2);
                if denom.abs() <= 1e-12 * d1.length() * d2.length() {
                    continue;
                }
                let diff = b0 - a0;
                let alpha = diff.cross(d2) / denom;
                let beta = diff.cross(d1) / denom;
                if !(0.0..=1.0).contains(&alpha) || !(0.0..=1.0).contains(&beta) {
                    continue;
                }

                // Independently polish (t, u) with 2D Newton using only curve sample + derivative.
                let mut t = t0 + alpha * (t1 - t0);
                let mut u = u0 + beta * (u1 - u0);
                for _ in 0..12 {
                    let f = c1.sample(t) - c2.sample(u);
                    if f.square_length() < 1e-24 {
                        break;
                    }
                    let j1 = c1.derivative(t);
                    let j2 = -c2.derivative(u);
                    let det = j1.cross(j2);
                    if det.abs() < 1e-18 {
                        break;
                    }
                    let dt = -f.cross(j2) / det;
                    let du = -j1.cross(f) / det;
                    t += dt;
                    u += du;
                    if !t.is_finite()
                        || !u.is_finite()
                        || t < -0.1
                        || t > 1.1
                        || u < -0.1
                        || u > 1.1
                    {
                        break;
                    }
                }

                if !(1e-4..=1.0 - 1e-4).contains(&t) || !(1e-4..=1.0 - 1e-4).contains(&u) {
                    continue;
                }
                let residual = (c1.sample(t) - c2.sample(u)).length();
                if residual >= 1e-10 {
                    continue;
                }
                let v1 = c1.derivative(t);
                let v2 = c2.derivative(u);
                let l1 = v1.length();
                let l2 = v2.length();
                if l1 < 1e-3 || l2 < 1e-3 || v1.cross(v2).abs() <= 1e-3 * l1 * l2 {
                    continue;
                }

                certified_count += 1;
                assert!(
                    actual
                        .iter()
                        .any(|&(at, au)| (at - t).abs() <= 1e-3 && (au - u).abs() <= 1e-3),
                    "exact solver missed certified transverse crossing ({t}, {u}) (residual={residual:e}) for {c1:?} × {c2:?}; actual={actual:?}"
                );
            }
        }
        if certified_count >= 2 {
            tc.event("oracle/multi_crossing");
        }
    }

    #[hegel::test]
    fn coincident_curved_segments_return_no_intersections(tc: hegel::TestCase) {
        use crate::geom::test_generators::{coord, cubic_bezier, quadratic_bezier, svg_arc};

        let a = tc.draw(coord(0.05, 0.45));
        let b = tc.draw(coord(0.55, 0.95));

        match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(4),
        ) {
            0 => {
                tc.event("coincident/Quad");
                let q = tc.draw(quadratic_bezier(BOUNDS));
                let self_hits = q.intersections(&q);
                assert!(
                    self_hits.is_empty(),
                    "Quad × self: {q:?}, got={self_hits:?}"
                );
                assert!(
                    q.intersections(&q.reversed()).is_empty(),
                    "Quad × reversed: {q:?}"
                );
                assert!(
                    q.intersections(&q.split_range(a..b)).is_empty(),
                    "Quad × subcurve: {q:?}"
                );
            }
            1 => {
                tc.event("coincident/Cubic");
                let c = tc.draw(cubic_bezier(BOUNDS));
                assert!(c.intersections(&c).is_empty(), "Cubic × self: {c:?}");
                assert!(
                    c.intersections(&c.reversed()).is_empty(),
                    "Cubic × reversed: {c:?}"
                );
                let sub = c.split_range(a..b);
                let sub_hits = c.intersections(&sub);
                assert!(
                    sub_hits.is_empty(),
                    "Cubic × subcurve ({a}..{b}): {c:?}, got={sub_hits:?}"
                );
            }
            2 => {
                tc.event("coincident/DegreeElevatedQuad");
                // Exercises the near-quadratic (`c3 ≈ 0`) cubic intersection branch.
                let q = tc.draw(quadratic_bezier(BOUNDS));
                let c = q.to_cubic();
                assert!(
                    c.intersections(&c).is_empty(),
                    "Quad::to_cubic × self: {c:?}"
                );
                assert!(
                    c.intersections(&c.reversed()).is_empty(),
                    "Quad::to_cubic × reversed: {c:?}"
                );
                assert!(
                    c.intersections(&c.split_range(a..b)).is_empty(),
                    "Quad::to_cubic × subcurve: {c:?}"
                );
            }
            3 => {
                tc.event("coincident/SvgArc");
                let arc = tc.draw(svg_arc(BOUNDS));
                assert!(arc.intersections(&arc).is_empty(), "SvgArc × self: {arc:?}");
                assert!(
                    arc.intersections(&arc.reversed()).is_empty(),
                    "SvgArc × reversed: {arc:?}"
                );
                let parent = arc.to_arc();
                let sub = parent.split_range(a..b).to_svg_arc();
                // Near-semicircle or skinny-ellipse `SvgArc::to_arc()` roundtrip can drift
                // in center by more than `1e-13 * min_radius`, producing a distinct ellipse
                // in canonical space; only assert coincident sub-arcs when the canonical
                // center drift is below `1e-13`.
                let min_r = parent.radii.x.abs().min(parent.radii.y.abs());
                if min_r > 0.0 && (sub.to_arc().center - parent.center).length() <= 1e-13 * min_r {
                    assert!(
                        arc.intersections(&sub).is_empty(),
                        "SvgArc × subarc: {arc:?} vs {sub:?}"
                    );
                }
            }
            _ => {
                // Short subcurve (`Δt ∈ [0.005, 0.03]`) of a gently bent parabola/cubic
                // (`h ∈ [1e-10, 1e-8]`) so the subcurve classifies as `Collinear` while the
                // parent exceeds `EPS_POW_2_3`, exercising `intersect_collinear_with_curve`'s
                // `is_coincident_overlap::<f64>`, plus collinear huge-radius zero-sagitta arcs.
                use core::f64::consts::TAU;

                use crate::geom::{
                    curves::ArcFlags,
                    primitives::{Angle, Transform, Vector},
                    test_generators::point_in,
                    traits::Transformable,
                };

                tc.event("coincident/NearCollinearHairpin");
                let w = tc.draw(coord(2.0, 20.0));
                let bend = w * 10.0_f64.powf(tc.draw(coord(-10.0, -8.3)));
                let rot = Angle::radians(tc.draw(coord(0.0, TAU)));
                let origin = tc.draw(point_in(BOUNDS));
                let tf = Transform::rotation(rot).then_translate(origin - Point::zero());
                let q = QuadraticBezierSegment {
                    from: point(-w, 0.0),
                    ctrl: point(0.0, bend),
                    to: point(w, 0.0),
                }
                .transformed(&tf);
                let sub_start = tc.draw(coord(0.1, 0.85));
                let sub_len = tc.draw(coord(0.005, 0.03));
                let sub = q.split_range(sub_start..(sub_start + sub_len));
                assert!(
                    q.intersections(&sub).is_empty() && sub.intersections(&q).is_empty(),
                    "near-collinear Quad × subcurve must return []: q={q:?}, sub={sub:?}"
                );
                let c = q.to_cubic();
                let csub = c.split_range(sub_start..(sub_start + sub_len));
                assert!(
                    c.intersections(&csub).is_empty() && csub.intersections(&c).is_empty(),
                    "near-collinear Cubic × subcurve must return []: c={c:?}, sub={csub:?}"
                );
                // Two non-explicit zero-sagitta `SvgArc`s (huge radius `1e10`, finite chord)
                // overlapping collinearly must follow the coincident-curve contract (`[]`).
                let flat_r = Vector::splat(w * 1e10);
                let a1 = SvgArc {
                    from: point(-w, 0.0),
                    to: point(w, 0.0),
                    radii: flat_r,
                    x_rotation: Angle::zero(),
                    flags: ArcFlags::default(),
                }
                .transformed(&tf);
                let a2 = SvgArc {
                    from: point(-0.5 * w, 0.0),
                    to: point(1.5 * w, 0.0),
                    radii: flat_r,
                    x_rotation: Angle::zero(),
                    flags: ArcFlags::default(),
                }
                .transformed(&tf);
                assert!(
                    a1.intersections(&a2).is_empty(),
                    "collinear zero-sagitta SvgArc × SvgArc must return []: a1={a1:?}, a2={a2:?}"
                );
            }
        }
    }

    #[hegel::test]
    fn collinear_line_and_bezier_intersections_follow_contract(tc: hegel::TestCase) {
        use core::f64::consts::TAU;

        use crate::geom::{
            primitives::vector,
            test_generators::{coord, point_in},
        };

        // Mix origin-centered and far-from-origin (`[-1e4, 1e4]`) coordinates, plus short
        // segments (`~0.05..1.0`), so `coord_scale / |v|` ratios up to `~1e5` are exercised.
        let origin = if tc.draw(hegel::generators::booleans()) {
            tc.draw(point_in(BOUNDS))
        } else {
            tc.event("collinear/far_from_origin");
            let tx = tc.draw(coord(-1e4, 1e4));
            let ty = tc.draw(coord(-1e4, 1e4));
            Point::new(tx, ty)
        };
        let angle = tc.draw(coord(0.0, TAU));
        let (sin_a, cos_a) = angle.sin_cos();
        let dir = vector(cos_a, sin_a);
        let at = |s: f64| origin + dir * s;

        match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(2),
        ) {
            0 => {
                // Overlapping collinear LineSegment × LineSegment must report both endpoints of
                // the shared interval (never a single bogus noise point from `det` roundoff).
                tc.event("collinear/Line×Line_overlap");
                let step_max = if tc.draw(hegel::generators::booleans()) {
                    10.0
                } else {
                    0.2
                };
                let a0 = tc.draw(coord(-step_max, 0.0));
                let b0 = a0 + tc.draw(coord(0.05, step_max));
                let a1 = b0 + tc.draw(coord(0.05, step_max));
                let b1 = a1 + tc.draw(coord(0.05, step_max));
                let l1 = LineSegment {
                    from: at(a0),
                    to: at(a1),
                };
                let l2 = LineSegment {
                    from: at(b0),
                    to: at(b1),
                };
                let isects = l1.intersections(&l2);
                assert_eq!(
                    isects.len(),
                    2,
                    "collinear overlapping segments must report 2 interval endpoints: l1={l1:?}, l2={l2:?}, got={isects:?}"
                );
            }
            1 => {
                // Collinear QuadraticBezierSegment lying on a LineSegment must return `[]`.
                tc.event("collinear/Quad×Line");
                let s0 = tc.draw(coord(-20.0, 20.0));
                let s1 = tc.draw(coord(-20.0, 20.0));
                let s2 = s0 + tc.draw(coord(1.0, 20.0));
                let q = QuadraticBezierSegment {
                    from: at(s0),
                    ctrl: at(s1),
                    to: at(s2),
                };
                let seg = LineSegment {
                    from: at(s0.min(s1).min(s2) - 1.0),
                    to: at(s0.max(s1).max(s2) + 1.0),
                };
                let isects = q.intersections(&seg);
                assert!(
                    isects.is_empty(),
                    "collinear Quad × Line must return []: q={q:?}, seg={seg:?}, got={isects:?}"
                );
            }
            _ => {
                // Collinear CubicBezierSegment lying on a LineSegment must return `[]`.
                tc.event("collinear/Cubic×Line");
                let s0 = tc.draw(coord(-20.0, 20.0));
                let s1 = tc.draw(coord(-20.0, 20.0));
                let s2 = tc.draw(coord(-20.0, 20.0));
                let s3 = s0 + tc.draw(coord(1.0, 20.0));
                let c = CubicBezierSegment {
                    from: at(s0),
                    ctrl1: at(s1),
                    ctrl2: at(s2),
                    to: at(s3),
                };
                let seg = LineSegment {
                    from: at(s0.min(s1).min(s2).min(s3) - 1.0),
                    to: at(s0.max(s1).max(s2).max(s3) + 1.0),
                };
                let isects = c.intersections(&seg);
                assert!(
                    isects.is_empty(),
                    "collinear Cubic × Line must return []: c={c:?}, seg={seg:?}, got={isects:?}"
                );
            }
        }
    }

    #[hegel::test]
    fn planted_tangency_is_found_for_curve_pairs(tc: hegel::TestCase) {
        use core::f64::consts::{FRAC_PI_2, PI, TAU};

        use crate::geom::{
            curves::Arc,
            primitives::{Angle, Transform, point, vector},
            test_generators::{coord, point_in},
            traits::Transformable,
        };

        // Build exact canonical tangent pairs at the origin with horizontal tangent, then apply
        // a random rigid transform (rotation + translation).
        let origin = tc.draw(point_in(BOUNDS));
        let rot = Angle::radians(tc.draw(coord(0.0, TAU)));
        let rigid = Transform::rotation(rot).then_translate(origin - Point::zero());
        let expected = rigid.transform_point(Point::zero());

        let (c1, c2, scale) = match tc.draw(
            hegel::generators::integers::<u8>()
                .min_value(0)
                .max_value(10),
        ) {
            // Line tangent to QuadraticBezier at its apex (t = 0.5)
            0 => {
                tc.event("tangency/Line×Quad");
                let w = tc.draw(coord(1.0, 15.0));
                let h = tc.draw(coord(1.0, 15.0));
                let l = LineSegment {
                    from: point(-w, 0.0),
                    to: point(w, 0.0),
                };
                // y(t) = 2h * (t - 0.5)^2 * 2 -> apex at (0, 0) when from=(-w, h), ctrl=(0, -h), to=(w, h)
                let q = QuadraticBezierSegment {
                    from: point(-w, h),
                    ctrl: point(0.0, -h),
                    to: point(w, h),
                };
                (
                    TestCurve::Line(l.transformed(&rigid)),
                    TestCurve::Quad(q.transformed(&rigid)),
                    w.max(h),
                )
            }
            // Line tangent to CubicBezier at t = 0.5
            1 => {
                tc.event("tangency/Line×Cubic");
                let w = tc.draw(coord(1.0, 15.0));
                let h = tc.draw(coord(1.0, 15.0));
                let l = LineSegment {
                    from: point(-w, 0.0),
                    to: point(w, 0.0),
                };
                // Symmetric arch with apex y(0.5) = (h - 3*(h/3))/8? Use from=(-w, h), ctrl1=(-w/3, -h/3), ctrl2=(w/3, -h/3), to=(w, h):
                // y(0.5) = (1/8)*h + (3/8)*(-h/3) + (3/8)*(-h/3) + (1/8)*h = 0, y'(0.5) = 0.
                let c = CubicBezierSegment {
                    from: point(-w, h),
                    ctrl1: point(-w / 3.0, -h / 3.0),
                    ctrl2: point(w / 3.0, -h / 3.0),
                    to: point(w, h),
                };
                (
                    TestCurve::Line(l.transformed(&rigid)),
                    TestCurve::Cubic(c.transformed(&rigid)),
                    w.max(h),
                )
            }
            // Opposite-curvature QuadraticBezier × QuadraticBezier tangent at (0, 0)
            2 => {
                tc.event("tangency/Quad×Quad");
                let w1 = tc.draw(coord(1.0, 15.0));
                let h1 = tc.draw(coord(1.0, 15.0));
                let w2 = tc.draw(coord(1.0, 15.0));
                let h2 = tc.draw(coord(1.0, 15.0));
                let q1 = QuadraticBezierSegment {
                    from: point(-w1, h1),
                    ctrl: point(0.0, -h1),
                    to: point(w1, h1),
                };
                let q2 = QuadraticBezierSegment {
                    from: point(-w2, -h2),
                    ctrl: point(0.0, h2),
                    to: point(w2, -h2),
                };
                (
                    TestCurve::Quad(q1.transformed(&rigid)),
                    TestCurve::Quad(q2.transformed(&rigid)),
                    w1.max(h1).max(w2).max(h2),
                )
            }
            // Opposite-curvature CubicBezier × CubicBezier tangent at (0, 0)
            3 => {
                tc.event("tangency/Cubic×Cubic");
                let w1 = tc.draw(coord(1.0, 15.0));
                let h1 = tc.draw(coord(1.0, 15.0));
                let w2 = tc.draw(coord(1.0, 15.0));
                let h2 = tc.draw(coord(1.0, 15.0));
                let c1 = CubicBezierSegment {
                    from: point(-w1, h1),
                    ctrl1: point(-w1 / 3.0, -h1 / 3.0),
                    ctrl2: point(w1 / 3.0, -h1 / 3.0),
                    to: point(w1, h1),
                };
                let c2 = CubicBezierSegment {
                    from: point(-w2, -h2),
                    ctrl1: point(-w2 / 3.0, h2 / 3.0),
                    ctrl2: point(w2 / 3.0, h2 / 3.0),
                    to: point(w2, -h2),
                };
                (
                    TestCurve::Cubic(c1.transformed(&rigid)),
                    TestCurve::Cubic(c2.transformed(&rigid)),
                    w1.max(h1).max(w2).max(h2),
                )
            }
            // Arc tangent to CubicBezier at (0, 0)
            4 => {
                tc.event("tangency/Arc×Cubic");
                let r = tc.draw(coord(1.0, 15.0));
                let w = tc.draw(coord(1.0, 15.0));
                let h = tc.draw(coord(1.0, 15.0));
                let arc = Arc {
                    center: point(0.0, r),
                    radii: vector(r, r),
                    start_angle: Angle::radians(-FRAC_PI_2 - 0.8),
                    sweep_angle: Angle::radians(1.6),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc();
                let c = CubicBezierSegment {
                    from: point(-w, -h),
                    ctrl1: point(-w / 3.0, h / 3.0),
                    ctrl2: point(w / 3.0, h / 3.0),
                    to: point(w, -h),
                };
                (
                    TestCurve::Arc(arc.transformed(&rigid)),
                    TestCurve::Cubic(c.transformed(&rigid)),
                    r.max(w).max(h),
                )
            }
            // Osculating (equal-curvature) Circle × Ellipse tangency at (0, 0):
            // ellipse with radii (a, b) centered at (0, b) has curvature b / a^2 at (0, 0),
            // matching a circle of radius R = a^2 / b centered at (0, R) — a 4-fold root!
            5 => {
                tc.event("tangency/Arc×Arc_osculating");
                let a = tc.draw(coord(2.0, 10.0));
                // Keep `b < a` so the ellipse and its osculating circle are distinct curves
                // (when `a == b` they are the exact same circle and intentionally return `[]`).
                let b = a * tc.draw(coord(0.3, 0.85));
                let r = (a * a) / b;
                let e = Arc {
                    center: point(0.0, b),
                    radii: vector(a, b),
                    start_angle: Angle::radians(-FRAC_PI_2 - 0.7),
                    sweep_angle: Angle::radians(1.4),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc();
                let circ = Arc {
                    center: point(0.0, r),
                    radii: vector(r, r),
                    start_angle: Angle::radians(-FRAC_PI_2 - 0.6),
                    sweep_angle: Angle::radians(1.2),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc();
                (
                    TestCurve::Arc(e.transformed(&rigid)),
                    TestCurve::Arc(circ.transformed(&rigid)),
                    a.max(b).max(r),
                )
            }
            // Line tangent to elliptical/circular Arc at (0, 0)
            6 => {
                tc.event("tangency/Line×Arc");
                let a = tc.draw(coord(1.5, 15.0));
                let b = if tc.draw(hegel::generators::booleans()) {
                    a
                } else {
                    a * tc.draw(coord(0.25, 0.9))
                };
                let w = tc.draw(coord(1.0, 15.0));
                let l = LineSegment {
                    from: point(-w, 0.0),
                    to: point(w, 0.0),
                };
                let arc = Arc {
                    center: point(0.0, b),
                    radii: vector(a, b),
                    start_angle: Angle::radians(-FRAC_PI_2 - 0.8),
                    sweep_angle: Angle::radians(1.6),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc();
                (
                    TestCurve::Line(l.transformed(&rigid)),
                    TestCurve::Arc(arc.transformed(&rigid)),
                    a.max(b).max(w),
                )
            }
            // QuadraticBezier tangent to elliptical/circular Arc at (0, 0)
            7 => {
                tc.event("tangency/Quad×Arc");
                let a = tc.draw(coord(1.5, 15.0));
                let b = if tc.draw(hegel::generators::booleans()) {
                    a
                } else {
                    a * tc.draw(coord(0.25, 0.9))
                };
                let w = tc.draw(coord(1.0, 15.0));
                let h = tc.draw(coord(1.0, 15.0));
                let q = QuadraticBezierSegment {
                    from: point(-w, -h),
                    ctrl: point(0.0, h),
                    to: point(w, -h),
                };
                let arc = Arc {
                    center: point(0.0, b),
                    radii: vector(a, b),
                    start_angle: Angle::radians(-FRAC_PI_2 - 0.8),
                    sweep_angle: Angle::radians(1.6),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc();
                (
                    TestCurve::Quad(q.transformed(&rigid)),
                    TestCurve::Arc(arc.transformed(&rigid)),
                    a.max(b).max(w).max(h),
                )
            }
            // Same-side QuadraticBezier × QuadraticBezier tangency at (0, 0) (distinct curvatures)
            8 => {
                tc.event("tangency/Quad×Quad_same_side");
                let w = tc.draw(coord(2.0, 15.0));
                let h1 = tc.draw(coord(1.0, 8.0));
                let h2 = h1 * tc.draw(coord(1.5, 3.0));
                let q1 = QuadraticBezierSegment {
                    from: point(-w, h1),
                    ctrl: point(0.0, -h1),
                    to: point(w, h1),
                };
                let q2 = QuadraticBezierSegment {
                    from: point(-w, h2),
                    ctrl: point(0.0, -h2),
                    to: point(w, h2),
                };
                (
                    TestCurve::Quad(q1.transformed(&rigid)),
                    TestCurve::Quad(q2.transformed(&rigid)),
                    w.max(h2),
                )
            }
            // Quad × Cubic tangency at (0, 0) (mixing opposite-side and same-side osculating)
            9 => {
                tc.event("tangency/Quad×Cubic");
                let w = tc.draw(coord(2.0, 15.0));
                let h1 = tc.draw(coord(1.0, 10.0));
                let q = QuadraticBezierSegment {
                    from: point(-w, h1),
                    ctrl: point(0.0, -h1),
                    to: point(w, h1),
                };
                let c = if tc.draw(hegel::generators::booleans()) {
                    let h2 = tc.draw(coord(1.0, 10.0));
                    CubicBezierSegment {
                        from: point(-w, -h2),
                        ctrl1: point(-w / 3.0, h2 / 3.0),
                        ctrl2: point(w / 3.0, h2 / 3.0),
                        to: point(w, -h2),
                    }
                } else {
                    // Same-side cubic: `y(t) = 0` at `t = 0.5`, `y'(0.5) = 0`, distinct curvature `h2 > h1`.
                    let h2 = h1 * tc.draw(coord(1.5, 3.0));
                    CubicBezierSegment {
                        from: point(-w, h2),
                        ctrl1: point(-w / 3.0, -h2 / 3.0),
                        ctrl2: point(w / 3.0, -h2 / 3.0),
                        to: point(w, h2),
                    }
                };
                (
                    TestCurve::Quad(q.transformed(&rigid)),
                    TestCurve::Cubic(c.transformed(&rigid)),
                    w.max(h1 * 3.0),
                )
            }
            // Zero-velocity cusp endpoint (`ctrl2 == to`) touching a smooth quadratic, a circular
            // arc, or a second zero-velocity cusp endpoint at `(0, 0)` (exercises singular-Jacobian
            // 1D LM, zero-derivative `verify_unit_contact`, and `d_scale == 0` breaks).
            _ => {
                let w = tc.draw(coord(2.0, 15.0));
                let h = tc.draw(coord(2.0, 12.0));
                let cusp = CubicBezierSegment {
                    from: point(-w, -h),
                    ctrl1: point(-0.3 * w, -0.2 * h),
                    ctrl2: point(0.0, 0.0),
                    to: point(0.0, 0.0),
                };
                match tc.draw(
                    hegel::generators::integers::<u8>()
                        .min_value(0)
                        .max_value(2),
                ) {
                    0 => {
                        tc.event("tangency/CuspEndpoint×Quad");
                        let q = QuadraticBezierSegment {
                            from: point(-w, h),
                            ctrl: point(0.0, -h),
                            to: point(w, h),
                        };
                        (
                            TestCurve::Quad(q.transformed(&rigid)),
                            TestCurve::Cubic(cusp.transformed(&rigid)),
                            w.max(h),
                        )
                    }
                    1 => {
                        tc.event("tangency/CuspEndpoint×Arc");
                        let r = tc.draw(coord(2.0, 15.0));
                        let arc = Arc {
                            center: point(0.0, r),
                            radii: vector(r, r),
                            start_angle: Angle::radians(-FRAC_PI_2 - 0.8),
                            sweep_angle: Angle::radians(1.6),
                            x_rotation: Angle::zero(),
                        }
                        .to_svg_arc();
                        (
                            TestCurve::Arc(arc.transformed(&rigid)),
                            TestCurve::Cubic(cusp.transformed(&rigid)),
                            r.max(w).max(h),
                        )
                    }
                    _ => {
                        tc.event("tangency/CuspEndpoint×CuspEndpoint");
                        let cusp2 = CubicBezierSegment {
                            from: point(0.0, 0.0),
                            ctrl1: point(0.0, 0.0),
                            ctrl2: point(0.3 * w, 0.2 * h),
                            to: point(w, h),
                        };
                        (
                            TestCurve::Cubic(cusp.transformed(&rigid)),
                            TestCurve::Cubic(cusp2.transformed(&rigid)),
                            w.max(h),
                        )
                    }
                }
            }
        };

        let _ = PI;
        let isects = c1.intersections(&c2);
        assert_intersections_sound_and_distinct(&c1, &c2, &isects, "planted_tangency");
        assert!(
            isects.iter().any(|&(t, u)| {
                (c1.sample(t) - expected).length() <= 1e-2 * scale
                    && (c2.sample(u) - expected).length() <= 1e-2 * scale
            }),
            "missed planted tangency at {expected:?} between {c1:?} and {c2:?}; got {isects:?}"
        );
    }

    /// Targeted near-miss false-positive & epsilon-boundary crossover oracle across all curve
    /// families:
    /// - Cases 0–5: tangent-parallel near-misses right above `EPS_POW_3_4` / `EPS_POW_2_3`
    ///   (`gap ∈ [1e-10, 1e-4] * scale`) for `Line×Quad`, `Line×Cubic`, `Quad×Quad`, `Quad×Cubic`,
    ///   `Cubic×Cubic`, and `Ellipse×Ellipse` must return `[]`.
    /// - Case 6: `Quad::to_cubic()` perturbed with `c3` sweeping continuously across
    ///   `NEAR_QUADRATIC_TOL = 18·ε` (`1e-16..1e-11`) crossed transversely by a `Cubic`.
    /// - Case 7: extreme `coord_scale / min_radius` (`1e6..1e11`) `SvgArc × Line` crossing &
    ///   near-miss exercising `MAX_ROUNDOFF_FRACTION = 1e-6`.
    #[hegel::test]
    fn near_miss_and_threshold_crossover_oracles(tc: hegel::TestCase) {
        use core::f64::consts::{FRAC_PI_2, TAU};

        use hegel::generators as gs;

        use crate::geom::{
            curves::Arc,
            primitives::{Angle, Transform, vector},
            test_generators::{coord, quadratic_bezier},
            traits::Transformable,
        };

        let rot = Angle::radians(tc.draw(coord(0.0, TAU)));
        let tx = tc.draw(coord(-500.0, 500.0));
        let ty = tc.draw(coord(-500.0, 500.0));
        let rigid = Transform::rotation(rot).then_translate(vector(tx, ty));

        match tc.draw(gs::integers::<u8>().min_value(0).max_value(9)) {
            // 0: Line × Quad tangent-parallel near-miss (`gap ∈ [1e-9, 1e-4] * scale`, above EPS_POW_2_3).
            0 => {
                tc.event("near_miss/Line×Quad");
                let w = tc.draw(coord(1.0, 20.0));
                let h = tc.draw(coord(1.0, 20.0));
                let scale = w.max(h);
                let gap = scale * 10.0_f64.powf(tc.draw(coord(-9.0, -4.0)));
                let l = LineSegment {
                    from: point(-w, -gap),
                    to: point(w, -gap),
                }
                .transformed(&rigid);
                let q = QuadraticBezierSegment {
                    from: point(-w, h),
                    ctrl: point(0.0, -h),
                    to: point(w, h),
                }
                .transformed(&rigid);
                let hits = q.intersections(&l);
                assert!(
                    hits.is_empty(),
                    "Line×Quad near-miss (gap={gap:e}, scale={scale}) gave {hits:?}"
                );
            }
            // 1: Line × Cubic tangent-parallel near-miss (`gap ∈ [1e-9, 1e-4] * scale`, above EPS_POW_2_3).
            1 => {
                tc.event("near_miss/Line×Cubic");
                let w = tc.draw(coord(1.0, 20.0));
                let h = tc.draw(coord(1.0, 20.0));
                let scale = w.max(h);
                let gap = scale * 10.0_f64.powf(tc.draw(coord(-9.0, -4.0)));
                let l = LineSegment {
                    from: point(-w, -gap),
                    to: point(w, -gap),
                }
                .transformed(&rigid);
                let c = CubicBezierSegment {
                    from: point(-w, h),
                    ctrl1: point(-w / 3.0, -h / 3.0),
                    ctrl2: point(w / 3.0, -h / 3.0),
                    to: point(w, h),
                }
                .transformed(&rigid);
                let hits = c.intersections(&l);
                assert!(
                    hits.is_empty(),
                    "Line×Cubic near-miss (gap={gap:e}, scale={scale}) gave {hits:?}"
                );
            }
            // 2: Quad × Quad opposite-curvature near-miss (`gap ∈ [1e-10, 1e-4] * scale`, above EPS_POW_3_4).
            2 => {
                tc.event("near_miss/Quad×Quad");
                let w1 = tc.draw(coord(1.0, 20.0));
                let h1 = tc.draw(coord(1.0, 20.0));
                let w2 = tc.draw(coord(1.0, 20.0));
                let h2 = tc.draw(coord(1.0, 20.0));
                let scale = w1.max(h1).max(w2).max(h2);
                let gap = scale * 10.0_f64.powf(tc.draw(coord(-10.0, -4.0)));
                let q1 = QuadraticBezierSegment {
                    from: point(-w1, h1),
                    ctrl: point(0.0, -h1),
                    to: point(w1, h1),
                }
                .transformed(&rigid);
                let q2 = QuadraticBezierSegment {
                    from: point(-w2, -h2 - gap),
                    ctrl: point(0.0, h2 - gap),
                    to: point(w2, -h2 - gap),
                }
                .transformed(&rigid);
                let hits = q1.intersections(&q2);
                assert!(
                    hits.is_empty(),
                    "Quad×Quad near-miss (gap={gap:e}, scale={scale}) gave {hits:?}"
                );
            }
            // 3: Quad × Cubic opposite-curvature near-miss (`gap ∈ [1e-10, 1e-4] * scale`).
            3 => {
                tc.event("near_miss/Quad×Cubic");
                let w1 = tc.draw(coord(1.0, 20.0));
                let h1 = tc.draw(coord(1.0, 20.0));
                let w2 = tc.draw(coord(1.0, 20.0));
                let h2 = tc.draw(coord(1.0, 20.0));
                let scale = w1.max(h1).max(w2).max(h2);
                let gap = scale * 10.0_f64.powf(tc.draw(coord(-10.0, -4.0)));
                let q = QuadraticBezierSegment {
                    from: point(-w1, h1),
                    ctrl: point(0.0, -h1),
                    to: point(w1, h1),
                }
                .transformed(&rigid);
                let c = CubicBezierSegment {
                    from: point(-w2, -h2 - gap),
                    ctrl1: point(-w2 / 3.0, h2 / 3.0 - gap),
                    ctrl2: point(w2 / 3.0, h2 / 3.0 - gap),
                    to: point(w2, -h2 - gap),
                }
                .transformed(&rigid);
                let hits = q.intersections(&c);
                assert!(
                    hits.is_empty(),
                    "Quad×Cubic near-miss (gap={gap:e}, scale={scale}) gave {hits:?}"
                );
            }
            // 4: Cubic × Cubic opposite-curvature near-miss (`gap ∈ [1e-10, 1e-4] * scale`).
            4 => {
                tc.event("near_miss/Cubic×Cubic");
                let w1 = tc.draw(coord(1.0, 20.0));
                let h1 = tc.draw(coord(1.0, 20.0));
                let w2 = tc.draw(coord(1.0, 20.0));
                let h2 = tc.draw(coord(1.0, 20.0));
                let scale = w1.max(h1).max(w2).max(h2);
                let gap = scale * 10.0_f64.powf(tc.draw(coord(-10.0, -4.0)));
                let c1 = CubicBezierSegment {
                    from: point(-w1, h1),
                    ctrl1: point(-w1 / 3.0, -h1 / 3.0),
                    ctrl2: point(w1 / 3.0, -h1 / 3.0),
                    to: point(w1, h1),
                }
                .transformed(&rigid);
                let c2 = CubicBezierSegment {
                    from: point(-w2, -h2 - gap),
                    ctrl1: point(-w2 / 3.0, h2 / 3.0 - gap),
                    ctrl2: point(w2 / 3.0, h2 / 3.0 - gap),
                    to: point(w2, -h2 - gap),
                }
                .transformed(&rigid);
                let hits = c1.intersections(&c2);
                assert!(
                    hits.is_empty(),
                    "Cubic×Cubic near-miss (gap={gap:e}, scale={scale}) gave {hits:?}"
                );
            }
            // 5: Ellipse × Ellipse opposite-curvature near-miss (`gap ∈ [1e-9, 1e-4] * max_r`,
            //    verifying `refine_arc_arc` rejects parallel misses cleanly above `EPS_POW_3_4`).
            5 => {
                tc.event("near_miss/Ellipse×Ellipse");
                let a1 = tc.draw(coord(2.0, 20.0));
                let b1 = a1 * tc.draw(coord(0.05, 0.9));
                let a2 = tc.draw(coord(2.0, 20.0));
                let b2 = a2 * tc.draw(coord(0.05, 0.9));
                let max_r = a1.max(a2);
                let gap = max_r * 10.0_f64.powf(tc.draw(coord(-9.0, -4.0)));
                let e1 = Arc {
                    center: point(0.0, b1),
                    radii: vector(a1, b1),
                    start_angle: Angle::radians(-FRAC_PI_2 - 0.7),
                    sweep_angle: Angle::radians(1.4),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc()
                .transformed(&rigid);
                let e2 = Arc {
                    center: point(0.0, -b2 - gap),
                    radii: vector(a2, b2),
                    start_angle: Angle::radians(FRAC_PI_2 - 0.7),
                    sweep_angle: Angle::radians(1.4),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc()
                .transformed(&rigid);
                let hits = e1.intersections(&e2);
                assert!(
                    hits.is_empty(),
                    "Ellipse×Ellipse near-miss (gap={gap:e}, max_r={max_r}) gave {hits:?}"
                );
            }
            // 6: `NEAR_QUADRATIC_TOL = 18·ε` crossover: `Quad::to_cubic()` with tiny cubic
            //    perturbation `10^[-16..-11] * scale` crossed transversely by a second `Cubic`.
            6 => {
                tc.event("crossover/near_quadratic_cubic");
                let q = tc.draw(quadratic_bezier(BOUNDS));
                let mut c1 = q.to_cubic();
                let scale = q.bounding_box().size().length().max(1.0);
                let eps_c3 = scale * 10.0_f64.powf(tc.draw(coord(-16.0, -11.0)));
                c1.ctrl1 = c1.ctrl1 + vector(eps_c3, -eps_c3);
                let t0 = tc.draw(coord(0.15, 0.85));
                let d1 = c1.derivative(t0);
                tc.assume(d1.length() >= 0.1 * scale);
                let crossing = c1.sample(t0);
                let normal = d1.normalize().perp();
                let span = 0.4 * scale;
                let c2 = CubicBezierSegment {
                    from: crossing - normal * span,
                    ctrl1: crossing - normal * (span / 3.0) + d1.normalize() * (0.1 * span),
                    ctrl2: crossing + normal * (span / 3.0) - d1.normalize() * (0.1 * span),
                    to: crossing + normal * span,
                };
                let hits = c1.intersections(&c2);
                assert!(
                    hits.iter().any(|&(t, u)| {
                        (t - t0).abs() <= 1e-8
                            && (u - 0.5).abs() <= 1e-8
                            && (c1.sample(t) - crossing).length() <= 1e-8 * scale
                    }),
                    "near-quadratic crossover (eps_c3={eps_c3:e}) missed ({t0}, 0.5): got {hits:?}"
                );
            }
            // 7: Extreme `coord_scale / min_radius` (`1e6..1e11`) `SvgArc × Line` exercising
            //    `MAX_ROUNDOFF_FRACTION = 1e-6` (both hit and outside near-miss).
            7 => {
                tc.event("crossover/extreme_offset_arc");
                let r = tc.draw(coord(0.5, 5.0));
                let offset = r * 10.0_f64.powf(tc.draw(coord(6.0, 11.0)));
                let shift = Transform::rotation(rot).then_translate(vector(offset, offset));
                let arc = Arc {
                    center: Point::zero(),
                    radii: vector(r, r),
                    start_angle: Angle::radians(-0.7),
                    sweep_angle: Angle::radians(1.4),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc()
                .transformed(&shift);
                let hit_line = LineSegment {
                    from: point(0.0, 0.0),
                    to: point(2.0 * r, 0.0),
                }
                .transformed(&shift);
                let hits = arc.intersections(&hit_line);
                assert_eq!(
                    hits.len(),
                    1,
                    "extreme offset arc×line crossing (offset/r={:e}) expected 1 hit, got {hits:?}",
                    offset / r
                );
                let miss_gap = r * 10.0_f64.powf(tc.draw(coord(-4.0, -2.0)));
                let miss_line = LineSegment {
                    from: point(r + miss_gap, -r),
                    to: point(r + miss_gap, r),
                }
                .transformed(&shift);
                let miss_hits = arc.intersections(&miss_line);
                assert!(
                    miss_hits.is_empty(),
                    "extreme offset arc×line miss (offset/r={:e}, gap={miss_gap:e}) gave {miss_hits:?}",
                    offset / r
                );
            }
            // 8: Circle × Circle concentric, internally disjoint, and externally disjoint
            //    near-misses whose bounding boxes overlap (exercising all `intersect_circles`
            //    rejection branches on every draw).
            8 => {
                tc.event("near_miss/Circle×Circle_disjoint");
                let r1 = tc.draw(coord(4.0, 20.0));
                let r2 = tc.draw(coord(1.0, r1 * 0.8));
                let gap = r1 * 10.0_f64.powf(tc.draw(coord(-7.0, -2.0)));
                let diag_angle = Angle::radians(core::f64::consts::FRAC_PI_4);
                let diag_rot = Transform::rotation(diag_angle).then(&rigid);
                let mk_wide_circle = |cx: f64, cy: f64, r: f64, start: f64, tf: &Transform| {
                    Arc {
                        center: point(cx, cy),
                        radii: vector(r, r),
                        start_angle: Angle::radians(start),
                        sweep_angle: Angle::radians(TAU - 0.3),
                        x_rotation: Angle::zero(),
                    }
                    .to_svg_arc()
                    .transformed(tf)
                };
                // (a) Concentric
                let c1 = mk_wide_circle(0.0, 0.0, r1, 0.2, &rigid);
                let c2_conc = mk_wide_circle(0.0, 0.0, r2, 0.5, &rigid);
                assert!(c1.intersections(&c2_conc).is_empty());
                // (b) Non-concentric internally disjoint (AABB of c2 strictly inside AABB of c1)
                let min_d = 0.05 * (r1 - r2);
                let max_d = (r1 - r2 - gap).max(min_d);
                let d_int = tc.draw(coord(min_d, max_d));
                let c2_int = mk_wide_circle(d_int, 0.0, r2, 0.3, &rigid);
                assert!(
                    c1.intersections(&c2_int).is_empty(),
                    "internal disjoint circles (r1={r1}, r2={r2}, d={d_int}) returned hit"
                );
                // (c) Externally disjoint along 45° diagonal so AABBs overlap (`(r1+r2)/√2 < r1+r2`)
                //     while Euclidean center distance `d = r1 + r2 + gap > r1 + r2`.
                let d_ext = r1 + r2 + gap;
                let c1_d = mk_wide_circle(0.0, 0.0, r1, 0.1, &diag_rot);
                let c2_ext = mk_wide_circle(d_ext, 0.0, r2, 0.1, &diag_rot);
                assert!(
                    c1_d.intersections(&c2_ext).is_empty(),
                    "external disjoint circles (r1={r1}, r2={r2}, d={d_ext}) returned hit"
                );
            }
            // 9: Near-coincident perturbed Bézier pairs, shared-endpoint narrow lens, point-
            //    degenerate Bézier, 45°-diagonal collinear disjoint lines, near-tangent Arc×Quad
            //    miss, and degree-elevated parabola cubic × subcurve.
            _ => {
                tc.event("crossover/near_coincident_bezier_and_collinear_disjoint");
                let w = tc.draw(coord(2.0, 20.0));
                let h = tc.draw(coord(1.0, 15.0));
                let eps = w * 10.0_f64.powf(tc.draw(coord(-10.0, -6.5)));
                let q1 = QuadraticBezierSegment {
                    from: point(-w, h),
                    ctrl: point(0.0, -h),
                    to: point(w, h),
                }
                .transformed(&rigid);
                let q2 = QuadraticBezierSegment {
                    from: point(-w, h + eps),
                    ctrl: point(0.0, -h - eps),
                    to: point(w, h + eps),
                }
                .transformed(&rigid);
                let qhits = q1.intersections(&q2);
                assert_intersections_sound_and_distinct(
                    &TestCurve::Quad(q1),
                    &TestCurve::Quad(q2),
                    &qhits,
                    "near_coincident/Quad×Quad",
                );
                // Narrow lens sharing BOTH endpoints `(from, to)` with tiny apex separation:
                // exercises `is_coincident_overlap` rejecting non-coincident interior samples.
                let lens_eps = w * 10.0_f64.powf(tc.draw(coord(-10.0, -8.5)));
                let lens2 = QuadraticBezierSegment {
                    from: point(-w, h),
                    ctrl: point(0.0, -h + lens_eps),
                    to: point(w, h),
                }
                .transformed(&rigid);
                let lhits = q1.intersections(&lens2);
                assert_intersections_sound_and_distinct(
                    &TestCurve::Quad(q1),
                    &TestCurve::Quad(lens2),
                    &lhits,
                    "near_coincident/QuadLens",
                );
                // Point-degenerate Bézier lying on a non-degenerate Bézier must return `[]`.
                let mid_pt = q1.sample(0.5);
                let pt_quad = QuadraticBezierSegment {
                    from: mid_pt,
                    ctrl: mid_pt,
                    to: mid_pt,
                };
                assert!(pt_quad.intersections(&q1).is_empty());
                // Degree-elevated parabola (cubic with `u_d == 0`) vs subcurve -> coincident `[]`.
                let elev = q1.to_cubic();
                let elev_sub = elev.split_range(0.1..0.4);
                let elev_other = elev.split_range(0.6..0.9);
                assert!(elev_sub.intersections(&elev_other).is_empty());
                // S-shaped cubic vs nearly-aligned chord through its endpoints.
                let c_s = CubicBezierSegment {
                    from: point(-w, 0.0),
                    ctrl1: point(-w / 3.0, eps),
                    ctrl2: point(w / 3.0, -eps),
                    to: point(w, 0.0),
                }
                .transformed(&rigid);
                let chord = LineSegment {
                    from: point(-w, 0.0),
                    to: point(w, 0.0),
                }
                .transformed(&rigid);
                let chits = c_s.intersections(&chord);
                assert_intersections_sound_and_distinct(
                    &TestCurve::Cubic(c_s),
                    &TestCurve::Line(chord),
                    &chits,
                    "near_coincident/Cubic×Line",
                );
                // Near-origin paired-root cubic (`r1, r2 ~ 2e-8..7e-8`, `r3 ∈ [0.3, 0.9]`) so
                // `|y(0)| = r1·r2·r3 <= 8ε`, yielding 3 interior roots + endpoint seed `0.0`
                // (`4 > max_roots = 3`) and exercising `filter_line_segment_roots` Bézout capping.
                let r1 = tc.draw(coord(2.0e-8, 3.5e-8));
                let r2 = tc.draw(coord(r1 + 2.0e-8, 7.0e-8));
                let r3 = tc.draw(coord(0.3, 0.9));
                let c0_y = -(r1 * r2 * r3);
                let c1_y = r1 * r2 + r2 * r3 + r3 * r1;
                let c2_y = -(r1 + r2 + r3);
                let c3_y = 1.0;
                let b0 = c0_y;
                let b1 = c0_y + c1_y / 3.0;
                let b2 = c0_y + (2.0 * c1_y + c2_y) / 3.0;
                let b3 = c0_y + c1_y + c2_y + c3_y;
                let c_bezout = CubicBezierSegment {
                    from: point(0.0, b0),
                    ctrl1: point(1.0 / 3.0, b1),
                    ctrl2: point(2.0 / 3.0, b2),
                    to: point(1.0, b3),
                };
                let x_seg = LineSegment {
                    from: point(0.0, 0.0),
                    to: point(1.0, 0.0),
                };
                let b_hits = c_bezout.intersections(&x_seg);
                assert_intersections_sound_and_distinct(
                    &TestCurve::Cubic(c_bezout),
                    &TestCurve::Line(x_seg),
                    &b_hits,
                    "near_coincident/Cubic×Line_bezout_cap",
                );
                // Radial `Arc × Line` near-miss stopping `10^[-12..-9] · r` short of the circle
                // (inside `snap_tol = √(2·radial_tol)` so `u` clamps to `1.0`, rejected by
                // `verify_unit_contact`'s tight `radial_tol`).
                let r_arc = w;
                let rad_gap = r_arc * 10.0_f64.powf(tc.draw(coord(-12.0, -9.0)));
                let arc_rad = Arc {
                    center: Point::zero(),
                    radii: vector(r_arc, r_arc),
                    start_angle: Angle::radians(-0.8),
                    sweep_angle: Angle::radians(1.6),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc()
                .transformed(&rigid);
                let ray_short = LineSegment {
                    from: point(0.0, 0.0),
                    to: point(r_arc - rad_gap, 0.0),
                }
                .transformed(&rigid);
                assert!(
                    arc_rad.intersections(&ray_short).is_empty(),
                    "radial Arc×Line near-miss (gap={rad_gap:e}, r={r_arc}) returned hit"
                );
                // Near-tangent `Arc × Quad` near-miss (`gap ~ 10^[-9..-6] * w`) exercising
                // `polish_bezier_unit_circle` stall break.
                let miss_gap = r_arc * 10.0_f64.powf(tc.draw(coord(-9.0, -6.0)));
                let arc_nm = Arc {
                    center: point(0.0, r_arc),
                    radii: vector(r_arc, r_arc),
                    start_angle: Angle::radians(-core::f64::consts::FRAC_PI_2 - 0.6),
                    sweep_angle: Angle::radians(1.2),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc()
                .transformed(&rigid);
                let q_nm = QuadraticBezierSegment {
                    from: point(-w, -w - miss_gap),
                    ctrl: point(0.0, w - miss_gap),
                    to: point(w, -w - miss_gap),
                }
                .transformed(&rigid);
                assert_intersections_sound_and_distinct(
                    &TestCurve::Arc(arc_nm),
                    &TestCurve::Quad(q_nm),
                    &arc_nm.intersections(&q_nm),
                    "near_miss/Arc×Quad_tangent",
                );
                // 45°-diagonal collinear disjoint lines with gap in `(1.05, 1.32) · dist_tol`
                // (`< √2 · dist_tol`, so AABBs overlap while `t_min > 1 + t_margin` rejects),
                // plus an L∞-passing / L2-failing parallel near-miss (`0.8·dist_tol` both axes).
                let diag = Transform::rotation(Angle::radians(core::f64::consts::FRAC_PI_4));
                let l_len = w;
                let diag_coord_scale = 2.0 * l_len * core::f64::consts::FRAC_1_SQRT_2;
                let dist_tol =
                    (CROSS_ROUNDOFF_EPSILON * l_len).max(PAIR_ROUNDOFF_EPSILON * diag_coord_scale);
                let l_gap = dist_tol * tc.draw(coord(1.15, 1.32));
                let la = LineSegment {
                    from: point(0.0, 0.0),
                    to: point(l_len, 0.0),
                }
                .transformed(&diag);
                let lb = LineSegment {
                    from: point(l_len + l_gap, 0.0),
                    to: point(2.0 * l_len + l_gap, 0.0),
                }
                .transformed(&diag);
                assert!(
                    la.intersections(&lb).is_empty(),
                    "45° collinear disjoint segments (gap={l_gap:e}) returned hit"
                );
                let par_tol =
                    (CROSS_ROUNDOFF_EPSILON * l_len).max(PAIR_ROUNDOFF_EPSILON * 2.0 * l_len);
                let l_ax = LineSegment {
                    from: point(0.0, 0.0),
                    to: point(l_len, 0.0),
                };
                let l_par = LineSegment {
                    from: point(l_len + 0.8 * par_tol, 0.8 * par_tol),
                    to: point(2.0 * l_len + 0.8 * par_tol, 0.8 * par_tol),
                };
                assert!(
                    l_ax.intersections(&l_par).is_empty(),
                    "L2-disjoint near-collinear segments returned hit"
                );
                // Collinear subnormal (`1e-161`) × huge (`1e149`) segments: canonicalizing by
                // length avoids `param_on` overflow on `l_sub × l_big` and keeps both orders
                // bit-identically symmetric.
                let l_sub = LineSegment {
                    from: point(0.0, 0.0),
                    to: point(w * 1e-161, 0.0),
                };
                let l_big = LineSegment {
                    from: point(0.0, 0.0),
                    to: point(w * 1e149, 0.0),
                };
                let big_sub_hits = l_big.intersections(&l_sub);
                let sub_big_hits = l_sub.intersections(&l_big);
                assert_eq!(big_sub_hits.len(), 2);
                assert_eq!(big_sub_hits.first(), Some(&(0.0, 0.0)));
                assert_eq!(big_sub_hits.get(1).map(|&(_, u)| u), Some(1.0));
                assert_eq!(
                    sub_big_hits.as_slice(),
                    big_sub_hits
                        .iter()
                        .map(|&(t, u)| (u, t))
                        .collect::<Vec<_>>()
                        .as_slice()
                );
                // Grazing `CuspEndpoint × Line` where the zero-velocity cusp (`ctrl2 == to`)
                // overhangs a line endpoint -> exercises `deriv_sq == 0.0` break in
                // `filter_line_segment_roots`.
                let cusp_line_angle = 10.0_f64.powf(tc.draw(coord(-7.0, -5.0)));
                let c_cusp = CubicBezierSegment {
                    from: point(-w, -w),
                    ctrl1: point(-0.3 * w, -0.2 * w),
                    ctrl2: point(0.0, 0.0),
                    to: point(0.0, 0.0),
                }
                .transformed(&Transform::translation(1e4, 0.0));
                let l_cusp = LineSegment {
                    from: point(1e4, 0.0),
                    to: point(1e4 + w * cusp_line_angle.cos(), w * cusp_line_angle.sin()),
                };
                assert_intersections_sound_and_distinct(
                    &TestCurve::Cubic(c_cusp),
                    &TestCurve::Line(l_cusp),
                    &c_cusp.intersections(&l_cusp),
                    "grazing/CuspEndpoint×Line",
                );
                // Non-overlapping `Quad` vs elevated `Quad::to_cubic()` subcurves -> vanishing
                // Bézout resultant where `ctrl1.len() == 3` exercises `cubic_crunode_params`
                // non-cubic `None` return.
                let q_sub = q1.split_range(0.0..0.3);
                let c_elev_sub = q1.to_cubic().split_range(0.6..1.0);
                assert!(q_sub.intersections(&c_elev_sub).is_empty());
                // Two `±1e308` circular `SvgArc`s whose center separation overflows `hypot`
                // (`!scale.is_finite()` in `intersect_circles`).
                let c_hi1 = Arc {
                    center: point(-1e308, 0.0),
                    radii: vector(1e307, 1e307),
                    start_angle: Angle::zero(),
                    sweep_angle: Angle::radians(1.0),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc();
                let c_hi2 = Arc {
                    center: point(1e308, 0.0),
                    radii: vector(1e307, 1e307),
                    start_angle: Angle::zero(),
                    sweep_angle: Angle::radians(1.0),
                    x_rotation: Angle::zero(),
                }
                .to_svg_arc();
                assert!(c_hi1.intersections(&c_hi2).is_empty());
            }
        }
    }

    /// Direct contract test on `clean_intersections` and `bezier::enforce_bezout_bound`:
    /// verifies NaN/Inf filtering, `[0, 1]²` clamping, `√ε` deduplication, Bézout-bound capping,
    /// and retention of the lowest-residual pair when clusters are merged.
    #[hegel::test]
    fn clean_intersections_and_bezout_bound_enforce_invariants(tc: hegel::TestCase) {
        use hegel::generators as gs;

        use crate::geom::test_generators::{coord, quadratic_bezier};

        let n = tc.draw(gs::integers::<usize>().min_value(5).max_value(10));
        let raw: Vec<(f64, f64)> = (0..n)
            .map(|_| (tc.draw(coord(-0.1, 1.1)), tc.draw(coord(-0.1, 1.1))))
            .chain([(f64::NAN, 0.5), (0.5, f64::INFINITY)])
            .collect();

        let cleaned = super::clean_intersections(raw);
        for (i, &(t, u)) in cleaned.iter().enumerate() {
            assert!(
                t.is_finite()
                    && u.is_finite()
                    && (0.0..=1.0).contains(&t)
                    && (0.0..=1.0).contains(&u),
                "clean_intersections emitted invalid ({t}, {u})"
            );
            for &(ot, ou) in cleaned.iter().skip(i + 1) {
                assert!(
                    (t - ot).abs() >= SQRT_EPSILON || (u - ou).abs() >= SQRT_EPSILON,
                    "clean_intersections failed to dedup ({t}, {u}) vs ({ot}, {ou})"
                );
            }
        }

        // Enforce Bézout bound on `Quad × Quad` (`max_roots = 4`) with >4 distinct pairs in both
        // residual orderings (`res_j < res_i` and `res_i <= res_j`).
        let q1 = tc.draw(quadratic_bezier(BOUNDS));
        let q2 = tc.draw(quadratic_bezier(BOUNDS));
        let cap = tc.draw(gs::integers::<u32>().min_value(1).max_value(4));
        let mut cands: SmallVec<[(f64, f64); 3]> = (0..(cap + 3))
            .map(|k| {
                let base = (f64::from(k) + 0.5) / f64::from(cap + 3);
                (base, tc.draw(coord(0.0, 1.0)))
            })
            .collect();
        // Reverse half the time so the tighter-residual candidate appears at index `j > i`.
        if tc.draw(gs::booleans()) {
            cands.reverse();
        }
        let cap_usize = usize::try_from(cap).expect("cap in 1..=4 fits in usize");
        let capped = super::bezier::enforce_bezout_bound(&q1, &q2, cands.clone(), cap_usize);
        assert!(capped.len() <= cap_usize, "exceeded cap {cap}: {capped:?}");
        for pair in &capped {
            assert!(
                cands.contains(pair),
                "enforce_bezout_bound invented pair {pair:?}"
            );
        }
    }
}
