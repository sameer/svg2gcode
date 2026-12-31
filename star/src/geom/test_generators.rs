//! Shared `hegel` generators for `geom` primitive property tests.

use std::f64::consts::{PI, TAU};

use hegel::{TestCase, generators as gs};

use super::{
    curves::{Arc, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc},
    primitives::{Angle, Box2D, Point, Transform, point, vector},
    traits::{BoundingBox, ParamCurve},
};

pub(crate) const MIN_LEN: f64 = 1E-2;

/// Finite normal float in `[min, max]`.
#[hegel::composite]
pub fn coord(tc: &TestCase, min: f64, max: f64) -> f64 {
    tc.draw(
        gs::floats::<f64>()
            .min_value(min)
            .max_value(max)
            .allow_nan(false)
            .allow_infinity(false)
            .allow_subnormal(false),
    )
}

/// Finite 2D point within `bounds`.
#[hegel::composite]
pub fn point_in(tc: &TestCase, bounds: Box2D) -> Point {
    point(
        tc.draw(coord(bounds.min.x, bounds.max.x)),
        tc.draw(coord(bounds.min.y, bounds.max.y)),
    )
}

/// Nudges `p` at least `min_dist` away from `anchor` while staying inside `bounds`.
fn ensure_apart(anchor: Point, p: Point, bounds: Box2D, min_dist: f64) -> Point {
    if (p - anchor).length() >= min_dist {
        return p;
    }
    let to_center = bounds.min.lerp(bounds.max, 0.5) - anchor;
    let dir = if to_center.length() > 1e-12 {
        to_center.normalize()
    } else {
        vector(1.0, 0.0)
    };
    let nudged = anchor + dir * min_dist;
    point(
        nudged.x.clamp(bounds.min.x, bounds.max.x),
        nudged.y.clamp(bounds.min.y, bounds.max.y),
    )
}

#[hegel::composite]
pub fn line_segment(tc: &TestCase, bounds: Box2D) -> LineSegment {
    let [from, raw_to] = tc.draw(gs::arrays(point_in(bounds)));
    let to = ensure_apart(from, raw_to, bounds, MIN_LEN);
    LineSegment { from, to }
}

/// Clamps `alpha` so `from.lerp(to, alpha)` stays inside `bounds` **without** leaving the
/// line through `from..to` (independent x/y clamping bends collinear foldbacks off the line).
fn collinear_point_in_bounds(from: Point, to: Point, bounds: Box2D, alpha: f64) -> Point {
    let d = to - from;
    let mut lo = f64::NEG_INFINITY;
    let mut hi = f64::INFINITY;
    for (p0, dp, bmin, bmax) in [
        (from.x, d.x, bounds.min.x, bounds.max.x),
        (from.y, d.y, bounds.min.y, bounds.max.y),
    ] {
        if dp > 0.0 {
            lo = lo.max((bmin - p0) / dp);
            hi = hi.min((bmax - p0) / dp);
        } else if dp < 0.0 {
            lo = lo.max((bmax - p0) / dp);
            hi = hi.min((bmin - p0) / dp);
        }
    }
    let a = if lo <= hi {
        alpha.clamp(lo, hi)
    } else {
        alpha.clamp(0.0, 1.0)
    };
    from.lerp(to, a)
}

#[hegel::composite]
pub fn quadratic_bezier(tc: &TestCase, bounds: Box2D) -> QuadraticBezierSegment {
    let mut seg = match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
        // Collinear foldback: ctrl lies strictly on the line through from..to
        2 => {
            tc.event("quad/foldback");
            let [from, raw_to] = tc.draw(gs::arrays(point_in(bounds)));
            let to = ensure_apart(from, raw_to, bounds, MIN_LEN);
            let alpha = tc.draw(coord(-1.0, 2.0));
            let ctrl = collinear_point_in_bounds(from, to, bounds, alpha);
            QuadraticBezierSegment { from, ctrl, to }
        }
        // Closed spike (from == to) or zero endpoint tangent (ctrl == from / to)
        3 => {
            tc.event("quad/spike_or_cusp");
            let [from, raw_ctrl, raw_to] = tc.draw(gs::arrays(point_in(bounds)));
            match tc.draw(gs::integers::<u8>().min_value(0).max_value(2)) {
                0 => QuadraticBezierSegment {
                    from,
                    ctrl: ensure_apart(from, raw_ctrl, bounds, MIN_LEN),
                    to: from,
                },
                1 => QuadraticBezierSegment {
                    from,
                    ctrl: from,
                    to: ensure_apart(from, raw_to, bounds, MIN_LEN),
                },
                _ => {
                    let to = ensure_apart(from, raw_to, bounds, MIN_LEN);
                    QuadraticBezierSegment { from, ctrl: to, to }
                }
            }
        }
        // General uniform quadratic
        _ => {
            tc.event("quad/general");
            let [from, ctrl, to] = tc.draw(gs::arrays(point_in(bounds)));
            QuadraticBezierSegment { from, ctrl, to }
        }
    };

    if (seg.to - seg.from).length() < MIN_LEN && (seg.ctrl - seg.from).length() < MIN_LEN {
        seg.to = ensure_apart(seg.from, seg.to, bounds, MIN_LEN);
    }
    seg
}

#[hegel::composite]
pub fn cubic_bezier(tc: &TestCase, bounds: Box2D) -> CubicBezierSegment {
    let mut seg = match tc.draw(gs::integers::<u8>().min_value(0).max_value(6)) {
        // Zero endpoint tangent (cusp) or coincident interior controls
        2 => {
            tc.event("cubic/cusp");
            let [from, ctrl1, ctrl2, to] = tc.draw(gs::arrays(point_in(bounds)));
            match tc.draw(gs::integers::<u8>().min_value(0).max_value(2)) {
                0 => CubicBezierSegment {
                    from,
                    ctrl1: from,
                    ctrl2,
                    to,
                },
                1 => CubicBezierSegment {
                    from,
                    ctrl1,
                    ctrl2: to,
                    to,
                },
                _ => CubicBezierSegment {
                    from,
                    ctrl1,
                    ctrl2: ctrl1,
                    to,
                },
            }
        }
        // Closed loop (from == to)
        3 => {
            tc.event("cubic/closed_loop");
            let [from, raw_ctrl1, ctrl2] = tc.draw(gs::arrays(point_in(bounds)));
            let ctrl1 = ensure_apart(from, raw_ctrl1, bounds, MIN_LEN);
            CubicBezierSegment {
                from,
                ctrl1,
                ctrl2,
                to: from,
            }
        }
        // Collinear foldback: all 4 points strictly on one line
        4 => {
            tc.event("cubic/foldback");
            let [from, raw_to] = tc.draw(gs::arrays(point_in(bounds)));
            let to = ensure_apart(from, raw_to, bounds, MIN_LEN);
            let [a1, a2] = tc.draw(gs::arrays(coord(-1.0, 2.0)));
            CubicBezierSegment {
                from,
                ctrl1: collinear_point_in_bounds(from, to, bounds, a1),
                ctrl2: collinear_point_in_bounds(from, to, bounds, a2),
                to,
            }
        }
        // Near-quadratic cubic: sweeps continuously across `NEAR_QUADRATIC_TOL = 18·ε`
        // (including exact degree-elevated quadratics `eps == 0`).
        5 => {
            tc.event("cubic/near_quadratic");
            let q = tc.draw(quadratic_bezier(bounds));
            let mut c = q.to_cubic();
            if tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) != 0 {
                let eps = 10.0_f64.powf(tc.draw(coord(-16.0, -5.0)));
                let sign = if tc.draw(gs::booleans()) { 1.0 } else { -1.0 };
                c.to = point(
                    (c.to.x + sign * eps).clamp(bounds.min.x, bounds.max.x),
                    (c.to.y - sign * eps).clamp(bounds.min.y, bounds.max.y),
                );
            }
            c
        }
        // Interior cusp (δ == 0) or self-intersecting loop (δ > 0) at t = 0.5
        6 => {
            let is_loop = tc.draw(gs::booleans());
            tc.event(if is_loop {
                "cubic/self_loop"
            } else {
                "cubic/interior_cusp"
            });
            let delta = if is_loop {
                tc.draw(coord(0.1, 1.5))
            } else {
                0.0
            };
            let h = tc.draw(coord(0.5, 2.0));
            let s = tc.draw(coord(0.2, bounds.size().x.min(bounds.size().y) * 0.15));
            let rot = Angle::radians(tc.draw(coord(0.0, TAU)));
            let center = tc.draw(point_in(Box2D::new(
                bounds.min.lerp(bounds.max, 0.25),
                bounds.min.lerp(bounds.max, 0.75),
            )));
            let tf = Transform::scale(s, s)
                .then_rotate(rot)
                .then_translate(center - Point::zero());
            let clamp_pt = |p: Point| {
                point(
                    p.x.clamp(bounds.min.x, bounds.max.x),
                    p.y.clamp(bounds.min.y, bounds.max.y),
                )
            };
            // Canonical symmetric cubic: derivative at t=0.5 is 3/4*(P3 - P0 + P2 - P1) = (-3/2*δ, 0).
            // δ == 0 gives an exact interior cusp; δ > 0 gives an interior self-crossing loop.
            CubicBezierSegment {
                from: clamp_pt(tf.transform_point(point(-1.0, 0.0))),
                ctrl1: clamp_pt(tf.transform_point(point(1.0 + delta, h))),
                ctrl2: clamp_pt(tf.transform_point(point(-1.0 - delta, h))),
                to: clamp_pt(tf.transform_point(point(1.0, 0.0))),
            }
        }
        // General uniform cubic
        _ => {
            tc.event("cubic/general");
            let [from, ctrl1, ctrl2, to] = tc.draw(gs::arrays(point_in(bounds)));
            CubicBezierSegment {
                from,
                ctrl1,
                ctrl2,
                to,
            }
        }
    };

    if (seg.to - seg.from).length() < MIN_LEN
        && (seg.ctrl1 - seg.from).length() < MIN_LEN
        && (seg.ctrl2 - seg.from).length() < MIN_LEN
    {
        seg.to = ensure_apart(seg.from, seg.to, bounds, MIN_LEN);
    }
    seg
}

/// Cubic Bézier whose endpoints are constructively separated by at least `min_chord`.
#[hegel::composite]
pub fn open_cubic_bezier(tc: &TestCase, bounds: Box2D, min_chord: f64) -> CubicBezierSegment {
    let mut seg = tc.draw(cubic_bezier(bounds));
    seg.to = ensure_apart(seg.from, seg.to, bounds, min_chord);
    seg
}

#[hegel::composite]
pub fn svg_arc(tc: &TestCase, bounds: Box2D) -> SvgArc {
    let max_r = bounds.size().length() * 0.5;
    let start_angle = Angle::radians(tc.draw(coord(0.0, TAU)));
    let x_rotation = Angle::radians(tc.draw(coord(0.0, TAU)));
    let sign = if tc.draw(gs::booleans()) { 1.0 } else { -1.0 };

    let arc_kind = tc.draw(gs::integers::<u8>().min_value(0).max_value(7));
    // Undersized radii (`λ > 1`, exercising SVG F.6.6 radius scale-up directly)
    if arc_kind == 6 {
        tc.event("arc/undersized_radii");
        let seg = tc.draw(line_segment(bounds));
        let half_chord = (seg.to - seg.from).length() * 0.5;
        let shrink = tc.draw(coord(0.05, 0.9));
        let aspect = tc.draw(coord(0.1, 1.0));
        let rx = (half_chord * shrink).max(1e-6);
        let ry = (rx * aspect).max(1e-6);
        return SvgArc {
            from: seg.from,
            to: seg.to,
            radii: vector(rx, ry),
            x_rotation: Angle::radians(tc.draw(coord(0.0, TAU))),
            flags: super::curves::ArcFlags {
                large_arc: tc.draw(gs::booleans()),
                sweep: tc.draw(gs::booleans()),
            },
        };
    }

    let (rx, ry, sweep_rad) = match arc_kind {
        // Exact circular arc (exercises Arc::is_circular() and intersect_circles)
        2 => {
            tc.event("arc/circle");
            let r = tc.draw(coord(MIN_LEN, max_r));
            let sweep = tc.draw(coord(-TAU, TAU));
            (r, r, sweep)
        }
        // Nearly semicircular (|sweep| ≈ π, where large_arc flips)
        3 => {
            tc.event("arc/semicircle");
            let [rx, ry] = tc.draw(gs::arrays(coord(MIN_LEN, max_r)));
            let delta = 10.0_f64.powf(tc.draw(coord(-6.0, -2.0)));
            let delta_sign = if tc.draw(gs::booleans()) { 1.0 } else { -1.0 };
            (rx, ry, sign * (PI + delta_sign * delta))
        }
        // Nearly full ellipse (|sweep| ≈ 2π, sweeping across `2π - √ε` into the Weierstrass pole)
        4 => {
            tc.event("arc/nearly_full");
            let [rx, ry] = tc.draw(gs::arrays(coord(1.0_f64.min(max_r), max_r)));
            let gap = 10.0_f64.powf(tc.draw(coord(-9.5, -1.0)));
            (rx, ry, sign * (TAU - gap))
        }
        // High aspect ratio ellipse (up to 1000:1) or large-radius shallow arc
        5 => {
            if tc.draw(gs::booleans()) {
                tc.event("arc/skinny_ellipse");
                let major = tc.draw(coord(1.0_f64.min(max_r), max_r));
                let ratio = 10.0_f64.powf(tc.draw(coord(-3.0, -1.5)));
                let minor = (major * ratio).max(MIN_LEN * 0.1);
                let sweep = tc.draw(coord(-TAU, TAU));
                (major, minor, sweep)
            } else {
                tc.event("arc/shallow_large_r");
                let r = tc.draw(coord(100.0, 5_000.0));
                let sweep = sign * tc.draw(coord(1e-4, 0.05));
                (r, r, sweep)
            }
        }
        // Micro-sweep arc (exercises `sweep < √ε` endpoint-snap capping)
        7 => {
            tc.event("arc/tiny_sweep");
            let [rx, ry] = tc.draw(gs::arrays(coord(1.0_f64.min(max_r), max_r)));
            let sweep = sign * 10.0_f64.powf(tc.draw(coord(-11.0, -6.0)));
            (rx, ry, sweep)
        }
        // General elliptical arc
        _ => {
            tc.event("arc/general");
            let [rx, ry] = tc.draw(gs::arrays(coord(MIN_LEN, max_r)));
            let sweep = tc.draw(coord(-TAU, TAU));
            (rx, ry, sweep)
        }
    };

    let mut arc = Arc {
        center: Point::zero(),
        radii: vector(rx, ry),
        start_angle,
        sweep_angle: Angle::radians(sweep_rad),
        x_rotation,
    };
    // Ensure endpoints are separated (avoiding degenerate zero-chord arcs while preserving
    // nearly-full `2π - δ` and micro-sweep arcs).
    if arc_kind != 4 && arc_kind != 7 {
        if (arc.end() - arc.start()).length() < MIN_LEN {
            // Choose a sweep whose chord is well-separated while keeping the arc's direction.
            let safe_sweep = PI.copysign(if sweep_rad == 0.0 { sign } else { sweep_rad });
            arc.sweep_angle = Angle::radians(safe_sweep);
            if (arc.end() - arc.start()).length() < MIN_LEN {
                // Endpoints fell on a very tiny minor axis; rotate start_angle by π/2 onto the major axis.
                arc.start_angle = Angle::radians(start_angle.radians + std::f64::consts::FRAC_PI_2);
            }
        }
    } else if arc.start() == arc.end() {
        arc.sweep_angle =
            Angle::radians(PI.copysign(if sweep_rad == 0.0 { sign } else { sweep_rad }));
    }

    // Uniformly scale radii down if the arc's bounding box exceeds `bounds`,
    // preserving aspect ratio, circularity, rotation, and sweep angle.
    let mut bb = arc.bounding_box();
    let scale_x = if bb.width() > bounds.width() {
        bounds.width() / bb.width()
    } else {
        1.0
    };
    let scale_y = if bb.height() > bounds.height() {
        bounds.height() / bb.height()
    } else {
        1.0
    };
    let fit_scale = scale_x.min(scale_y);
    if fit_scale < 1.0 {
        let s = fit_scale * (1.0 - 1e-6);
        arc.radii = vector(arc.radii.x * s, arc.radii.y * s);
        bb = arc.bounding_box();
    }

    let min_cx = bounds.min.x - bb.min.x;
    let max_cx = (bounds.max.x - bb.max.x).max(min_cx);
    let min_cy = bounds.min.y - bb.min.y;
    let max_cy = (bounds.max.y - bb.max.y).max(min_cy);
    let center_bounds = Box2D::new(point(min_cx, min_cy), point(max_cx, max_cy));
    arc.center = tc.draw(point_in(center_bounds));

    arc.to_svg_arc()
}

/// Straight-line `SvgArc` with at least one zero radius (`rx == 0` or `ry == 0`, per SVG F.6.2).
#[hegel::composite]
pub fn straight_line_svg_arc(tc: &TestCase, bounds: Box2D) -> SvgArc {
    let seg = tc.draw(line_segment(bounds));
    let r = tc.draw(coord(0.0, bounds.size().length() * 0.5));
    let radii = if tc.draw(gs::booleans()) {
        vector(0.0, r)
    } else {
        vector(r, 0.0)
    };
    SvgArc {
        from: seg.from,
        to: seg.to,
        radii,
        x_rotation: Angle::radians(tc.draw(coord(0.0, TAU))),
        flags: super::curves::ArcFlags {
            large_arc: tc.draw(gs::booleans()),
            sweep: tc.draw(gs::booleans()),
        },
    }
}

/// Axis-aligned rectangle within `bounds` with width and height >= `min_extent`.
#[hegel::composite]
pub fn rect_in(tc: &TestCase, bounds: Box2D, min_extent: f64) -> Box2D {
    let width = tc.draw(coord(min_extent, bounds.width()));
    let height = tc.draw(coord(min_extent, bounds.height()));
    let min = tc.draw(point_in(Box2D::new(
        bounds.min,
        point(bounds.max.x - width, bounds.max.y - height),
    )));
    Box2D::new(min, min + vector(width, height))
}

/// Well-conditioned invertible 2D affine transform (including shears, reflections, non-uniform scales).
#[hegel::composite]
pub fn affine_transform(tc: &TestCase, linear_bound: f64, translate_bound: f64) -> Transform {
    let sx_mag = tc.draw(coord(0.25, linear_bound.max(0.5)));
    let sy_mag = tc.draw(coord(0.25, linear_bound.max(0.5)));
    let sx = if tc.draw(gs::booleans()) {
        sx_mag
    } else {
        -sx_mag
    };
    let sy = if tc.draw(gs::booleans()) {
        sy_mag
    } else {
        -sy_mag
    };
    let shear = tc.draw(coord(-1.5, 1.5));
    let angle = Angle::radians(tc.draw(coord(-TAU, TAU)));
    let [tx, ty] = tc.draw(gs::arrays(coord(-translate_bound, translate_bound)));
    let xform = Transform::new(sx, 0.0, shear, sy, 0.0, 0.0)
        .then_rotate(angle)
        .then_translate(vector(tx, ty));
    if xform.determinant() < 0.0 {
        tc.event("xform/reflection");
    } else {
        tc.event("xform/orientation_preserving");
    }
    xform
}

/// Similarity transform: uniform positive scale, rotation, and translation.
#[hegel::composite]
pub fn similarity_transform(tc: &TestCase, translate_bound: f64) -> Transform {
    let scale = tc.draw(coord(0.25, 4.0));
    let angle = Angle::radians(tc.draw(coord(-TAU, TAU)));
    let [tx, ty] = tc.draw(gs::arrays(coord(-translate_bound, translate_bound)));
    Transform::scale(scale, scale)
        .then_rotate(angle)
        .then_translate(vector(tx, ty))
}
