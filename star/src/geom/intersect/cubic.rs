use std::ops::Range;

use smallvec::{SmallVec, smallvec};

use super::{Intersections, PARAM_EPSILON, clean_intersections};
use crate::geom::{curves::CubicBezierSegment, primitives::Point, traits::ParamCurve};

/// Maximum number of intersections between two non-overlapping cubic Bézier curves
/// (Bézout's theorem: 3 × 3 = 9).
const MAX_INTERSECTIONS: usize = 9;

/// Parameter-space termination threshold for fat-line Bézier clipping.
///
/// When both curves' clipped domains are narrower than this threshold, we evaluate their
/// midpoint and polish with 2D Newton-Raphson.
const CLIP_PARAM_EPSILON: f64 = 1e-9;

/// Deduplication threshold in parameter space for distinct cubic-cubic intersections.
const DEDUP_PARAM_EPSILON: f64 = 1e-5;

/// Recursion budget for Bézier clipping (prevents runaway splitting on nearly-coincident curves).
const MAX_RECURSION_CALLS: u32 = 4096;

/// Relative residual tolerance for accepting a refined cubic-cubic intersection.
const RESIDUAL_REL_TOL: f64 = 1e-9;

impl Intersections<CubicBezierSegment> for CubicBezierSegment {
    fn intersections(&self, rhs: &CubicBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        let split_if_closed =
            |c: &CubicBezierSegment| -> SmallVec<[(CubicBezierSegment, f64, f64); 2]> {
                let eps_sq = PARAM_EPSILON * PARAM_EPSILON;
                if (c.to - c.from).square_length() <= eps_sq
                    && ((c.ctrl1 - c.from).square_length() > eps_sq
                        || (c.ctrl2 - c.from).square_length() > eps_sq)
                {
                    let (first, second) = c.split(0.5);
                    smallvec![(first, 0.0, 0.5), (second, 0.5, 0.5)]
                } else {
                    smallvec![(*c, 0.0, 1.0)]
                }
            };

        let mut results: SmallVec<[(f64, f64); 3]> = SmallVec::new();
        for (sub_l, l_start, l_scale) in split_if_closed(self) {
            for (sub_r, r_start, r_scale) in split_if_closed(rhs) {
                for (t_sub, u_sub) in cubic_bezier_intersections(&sub_l, &sub_r) {
                    let t = l_start + t_sub * l_scale;
                    let u = r_start + u_sub * r_scale;
                    if (self.sample(t) - rhs.sample(u)).square_length() <= PARAM_EPSILON.powi(2) {
                        results.push((t, u));
                    }
                }
            }
        }
        clean_intersections(results)
    }
}

/// Computes all intersection parameter pairs `(t1, t2)` in `[0, 1]²` between two cubic Bézier
/// segments using Sederberg's fat-line Bézier clipping and 2D Newton-Raphson refinement.
fn cubic_bezier_intersections(
    curve1: &CubicBezierSegment,
    curve2: &CubicBezierSegment,
) -> SmallVec<[(f64, f64); MAX_INTERSECTIONS]> {
    let mut results = SmallVec::new();

    if !curve1
        .fast_bounding_box()
        .intersects(&curve2.fast_bounding_box())
    {
        return results;
    }

    let scale = curve_scale(curve1).max(curve_scale(curve2)).max(1.0);
    let mut call_count = 0;

    clip_intersections(
        curve1,
        curve2,
        *curve1,
        *curve2,
        0.0..1.0,
        0.0..1.0,
        false,
        scale,
        &mut call_count,
        &mut results,
    );

    results
}

fn curve_scale(curve: &CubicBezierSegment) -> f64 {
    let bbox = curve.fast_bounding_box();
    let dx = bbox.max.x - bbox.min.x;
    let dy = bbox.max.y - bbox.min.y;
    dx.hypot(dy)
}

#[allow(clippy::too_many_arguments)]
fn clip_intersections(
    orig1: &CubicBezierSegment,
    orig2: &CubicBezierSegment,
    curve1: CubicBezierSegment,
    curve2: CubicBezierSegment,
    domain1: Range<f64>,
    domain2: Range<f64>,
    flip: bool,
    scale: f64,
    call_count: &mut u32,
    results: &mut SmallVec<[(f64, f64); MAX_INTERSECTIONS]>,
) {
    if results.len() >= MAX_INTERSECTIONS || *call_count >= MAX_RECURSION_CALLS {
        return;
    }
    *call_count += 1;

    let bbox_pad = 16.0 * f64::EPSILON * scale;
    if !curve1
        .fast_bounding_box()
        .inflate(bbox_pad, bbox_pad)
        .intersects(&curve2.fast_bounding_box())
    {
        return;
    }

    let domain1_len = domain1.end - domain1.start;
    let domain2_len = domain2.end - domain2.start;
    if domain1_len < CLIP_PARAM_EPSILON && domain2_len < CLIP_PARAM_EPSILON {
        record_intersection(
            orig1,
            orig2,
            f64::midpoint(domain1.start, domain1.end),
            f64::midpoint(domain2.start, domain2.end),
            flip,
            scale,
            results,
        );
        return;
    }

    // If curve2's baseline has zero length, its fat line is undefined — bisect whichever
    // curve still has a non-tiny domain.
    if curve2.from == curve2.to {
        if domain2_len >= CLIP_PARAM_EPSILON {
            let mid2 = f64::midpoint(domain2.start, domain2.end);
            let (c2_left, c2_right) = curve2.split(0.5);
            clip_intersections(
                orig1,
                orig2,
                curve1,
                c2_left,
                domain1.clone(),
                domain2.start..mid2,
                flip,
                scale,
                call_count,
                results,
            );
            clip_intersections(
                orig1,
                orig2,
                curve1,
                c2_right,
                domain1,
                mid2..domain2.end,
                flip,
                scale,
                call_count,
                results,
            );
        } else {
            let mid1 = f64::midpoint(domain1.start, domain1.end);
            let (c1_left, c1_right) = curve1.split(0.5);
            clip_intersections(
                orig1,
                orig2,
                c1_left,
                curve2,
                domain1.start..mid1,
                domain2.clone(),
                flip,
                scale,
                call_count,
                results,
            );
            clip_intersections(
                orig1,
                orig2,
                c1_right,
                curve2,
                mid1..domain1.end,
                domain2,
                flip,
                scale,
                call_count,
                results,
            );
        }
        return;
    }

    // Clip curve1 against curve2's fat line.
    let Some((t_min, t_max)) = clip_curve_to_fat_line(&curve1, &curve2, scale) else {
        return;
    };

    let new_d1_start = domain1.start + t_min * domain1_len;
    let new_d1_end = domain1.start + t_max * domain1_len;
    let new_d1_len = new_d1_end - new_d1_start;

    if new_d1_len < CLIP_PARAM_EPSILON && domain2_len < CLIP_PARAM_EPSILON {
        record_intersection(
            orig1,
            orig2,
            f64::midpoint(new_d1_start, new_d1_end),
            f64::midpoint(domain2.start, domain2.end),
            flip,
            scale,
            results,
        );
        return;
    }

    let clipped1 = curve1.split_range(t_min..t_max);

    // If clipping shrunk curve1's domain by less than 20%, bisect the longer domain.
    if t_max - t_min > 0.8 {
        if new_d1_len >= domain2_len {
            let mid1 = f64::midpoint(new_d1_start, new_d1_end);
            let (c1_left, c1_right) = clipped1.split(0.5);
            clip_intersections(
                orig1,
                orig2,
                curve2,
                c1_left,
                domain2.clone(),
                new_d1_start..mid1,
                !flip,
                scale,
                call_count,
                results,
            );
            clip_intersections(
                orig1,
                orig2,
                curve2,
                c1_right,
                domain2,
                mid1..new_d1_end,
                !flip,
                scale,
                call_count,
                results,
            );
        } else {
            let mid2 = f64::midpoint(domain2.start, domain2.end);
            let (c2_left, c2_right) = curve2.split(0.5);
            clip_intersections(
                orig1,
                orig2,
                c2_left,
                clipped1,
                domain2.start..mid2,
                new_d1_start..new_d1_end,
                !flip,
                scale,
                call_count,
                results,
            );
            clip_intersections(
                orig1,
                orig2,
                c2_right,
                clipped1,
                mid2..domain2.end,
                new_d1_start..new_d1_end,
                !flip,
                scale,
                call_count,
                results,
            );
        }
    } else {
        // Good progress: swap roles and clip curve2 against clipped1's fat line.
        clip_intersections(
            orig1,
            orig2,
            curve2,
            clipped1,
            domain2,
            new_d1_start..new_d1_end,
            !flip,
            scale,
            call_count,
            results,
        );
    }
}

/// Computes the parameter interval `[t_min, t_max]` in `[0, 1]` where `curve1` can lie within
/// `curve2`'s fat line (bounded by the signed distance of `curve2`'s control points from its
/// baseline). Returns `None` if `curve1`'s convex hull in `(t, distance)` space does not
/// intersect the fat-line strip.
fn clip_curve_to_fat_line(
    curve1: &CubicBezierSegment,
    curve2: &CubicBezierSegment,
    scale: f64,
) -> Option<(f64, f64)> {
    // Unit normal to curve2's baseline (from -> to).
    let baseline = curve2.to - curve2.from;
    let baseline_len = baseline.length();
    if baseline_len == 0.0 {
        return Some((0.0, 1.0));
    }
    let normal = baseline.perp() / baseline_len;

    // Signed distances of curve2's interior control points from its baseline.
    let d1 = (curve2.ctrl1 - curve2.from).dot(normal);
    let d2 = (curve2.ctrl2 - curve2.from).dot(normal);

    // Sederberg's tight cubic fat-line bounds, padded by roundoff so exact axis-aligned
    // intersections are never dropped by 1-ULP drift.
    let pad = 16.0 * f64::EPSILON * scale;
    let factor = if d1 * d2 > 0.0 { 0.75 } else { 4.0 / 9.0 };
    let d_min = factor * d1.min(d2).min(0.0) - pad;
    let d_max = factor * d1.max(d2).max(0.0) + pad;

    // Distance polynomial of curve1 relative to curve2's baseline, represented as 2D points
    // (i/3, dist_i) for i = 0, 1, 2, 3.
    let pts = [
        (0.0, (curve1.from - curve2.from).dot(normal)),
        (1.0 / 3.0, (curve1.ctrl1 - curve2.from).dot(normal)),
        (2.0 / 3.0, (curve1.ctrl2 - curve2.from).dot(normal)),
        (1.0, (curve1.to - curve2.from).dot(normal)),
    ];

    // Quick reject if all control distances lie strictly outside [d_min, d_max].
    let all_below = pts.iter().all(|&(_, y)| y < d_min);
    let all_above = pts.iter().all(|&(_, y)| y > d_max);
    if all_below || all_above {
        return None;
    }

    // Intersect every pair of vertices (i, j) of the convex hull of `pts` with the horizontal
    // strip y ∈ [d_min, d_max] and take the min/max t across all points and edge crossings
    // inside the strip. Because the 4 points are ordered in t, every hull edge is a pair (i, j)
    // with i < j, and any interior segment only tightens or stays within the hull's t-range.
    let mut t_min = f64::INFINITY;
    let mut t_max = f64::NEG_INFINITY;

    for &(t, y) in &pts {
        if y >= d_min && y <= d_max {
            t_min = t_min.min(t);
            t_max = t_max.max(t);
        }
    }

    for (i, &(ti, yi)) in pts.iter().enumerate() {
        for &(tj, yj) in pts.iter().skip(i + 1) {
            let dy = yj - yi;
            if dy == 0.0 {
                continue;
            }
            for bound in [d_min, d_max] {
                if (yi < bound && yj > bound) || (yi > bound && yj < bound) {
                    let t = ti + (bound - yi) / dy * (tj - ti);
                    t_min = t_min.min(t);
                    t_max = t_max.max(t);
                }
            }
        }
    }

    if !t_min.is_finite() || !t_max.is_finite() {
        return None;
    }

    let t_min = t_min.clamp(0.0, 1.0);
    let t_max = t_max.clamp(0.0, 1.0);
    if t_min > t_max {
        None
    } else {
        Some((t_min, t_max))
    }
}

/// Canonicalizes `(t1, t2)` against `(orig1, orig2)`, refines with 2D Newton-Raphson,
/// verifies the residual, and deduplicates into `results`.
fn record_intersection(
    orig1: &CubicBezierSegment,
    orig2: &CubicBezierSegment,
    t1_raw: f64,
    t2_raw: f64,
    flip: bool,
    scale: f64,
    results: &mut SmallVec<[(f64, f64); MAX_INTERSECTIONS]>,
) {
    let (t1, t2) = if flip {
        (t2_raw, t1_raw)
    } else {
        (t1_raw, t2_raw)
    };

    let (t1, t2) = refine_cubic_cubic(orig1, orig2, t1, t2);
    let p1 = orig1.sample(t1);
    let p2 = orig2.sample(t2);
    let residual = (p1 - p2).length();
    if residual > RESIDUAL_REL_TOL * scale {
        return;
    }

    for &(existing_t1, existing_t2) in results.iter() {
        if (existing_t1 - t1).abs() < DEDUP_PARAM_EPSILON
            && (existing_t2 - t2).abs() < DEDUP_PARAM_EPSILON
        {
            return;
        }
    }

    if results.len() < MAX_INTERSECTIONS {
        results.push((t1, t2));
    }
}

/// Refines a candidate intersection `(t1, t2)` on `c1` and `c2` using damped 2D Newton-Raphson
/// on `F(t1, t2) = c1(t1) - c2(t2) = 0`.
fn refine_cubic_cubic(
    c1: &CubicBezierSegment,
    c2: &CubicBezierSegment,
    mut t1: f64,
    mut t2: f64,
) -> (f64, f64) {
    let eval_err_sq = |u: f64, v: f64| -> f64 {
        let p1: Point = c1.sample(u);
        let p2: Point = c2.sample(v);
        (p1 - p2).square_length()
    };

    let mut best_t1 = t1.clamp(0.0, 1.0);
    let mut best_t2 = t2.clamp(0.0, 1.0);
    let mut best_err_sq = eval_err_sq(best_t1, best_t2);

    t1 = best_t1;
    t2 = best_t2;

    for _ in 0..8 {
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
        if det.abs() <= 1e-24 {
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

        if dt1.abs() <= 1e-15 && dt2.abs() <= 1e-15 {
            break;
        }
    }

    (best_t1, best_t2)
}
