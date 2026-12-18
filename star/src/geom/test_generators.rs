//! Shared `hegel` generators for `geom` primitive property tests.

use std::f64::consts::TAU;

use hegel::{TestCase, generators as gs};

use super::{
    curves::{Arc, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc},
    primitives::{Angle, Box2D, Point, point, vector},
    traits::BoundingBox,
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

#[hegel::composite]
pub fn line_segment(tc: &TestCase, bounds: Box2D) -> LineSegment {
    let [from, to] = tc.draw(gs::arrays(point_in(bounds)));
    let seg = LineSegment { from, to };

    tc.assume(seg.length() >= MIN_LEN);
    seg
}

#[hegel::composite]
pub fn quadratic_bezier(tc: &TestCase, bounds: Box2D) -> QuadraticBezierSegment {
    let [from, ctrl, to] = tc.draw(gs::arrays(point_in(bounds)));

    tc.assume((to - from).length() >= MIN_LEN || (ctrl - from).length() >= MIN_LEN);
    QuadraticBezierSegment { from, ctrl, to }
}

#[hegel::composite]
pub fn cubic_bezier(tc: &TestCase, bounds: Box2D) -> CubicBezierSegment {
    let [from, ctrl1, ctrl2, to] = tc.draw(gs::arrays(point_in(bounds)));

    tc.assume(
        (to - from).length() >= MIN_LEN
            || (ctrl1 - from).length() >= MIN_LEN
            || (ctrl2 - from).length() >= MIN_LEN,
    );
    CubicBezierSegment {
        from,
        ctrl1,
        ctrl2,
        to,
    }
}

#[hegel::composite]
pub fn svg_arc(tc: &TestCase, bounds: Box2D) -> SvgArc {
    let max_r = bounds.size().length() * 0.5;
    let [rx, ry] = tc.draw(gs::arrays(coord(MIN_LEN, max_r)));
    let [start_angle, x_rotation] = tc.draw(gs::arrays(coord(0.0, TAU))).map(Angle::radians);
    let sweep_angle = Angle::radians(tc.draw(coord(-TAU, TAU)));

    let mut arc = Arc {
        center: Point::zero(),
        radii: vector(rx, ry),
        start_angle,
        sweep_angle,
        x_rotation,
    };
    let bb = arc.bounding_box();
    tc.assume(bb.width() <= bounds.width() && bb.height() <= bounds.height());

    let center_bounds = Box2D::new(
        point(bounds.min.x - bb.min.x, bounds.min.y - bb.min.y),
        point(bounds.max.x - bb.max.x, bounds.max.y - bb.max.y),
    );
    arc.center = tc.draw(point_in(center_bounds));

    let svg_arc = arc.to_svg_arc();
    tc.assume((svg_arc.to - svg_arc.from).length() >= MIN_LEN);
    svg_arc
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
