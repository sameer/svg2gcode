//! Shared `hegel` generators and geometry builders for `star` property tests.

use std::f64::consts::TAU;

use hegel::{Generator as _, TestCase, generators as gs};
use lyon_geom::{
    Angle, Arc, ArcFlags, Box2D, CubicBezierSegment, LineSegment, Point, QuadraticBezierSegment,
    SvgArc, Vector, point, vector,
};

use super::{DrawCommand, FillRule, Stroke};

const MIN_LEN: f64 = 1E-2;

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
pub fn point_in(tc: &TestCase, bounds: Box2D<f64>) -> Point<f64> {
    point(
        tc.draw(coord(bounds.min.x, bounds.max.x)),
        tc.draw(coord(bounds.min.y, bounds.max.y)),
    )
}

#[hegel::composite]
pub fn line_segment(tc: &TestCase, bounds: Box2D<f64>) -> LineSegment<f64> {
    let [from, to] = tc.draw(gs::arrays(point_in(bounds)));
    let seg = LineSegment { from, to };

    tc.assume(seg.length() >= MIN_LEN);
    seg
}

#[hegel::composite]
pub fn quadratic_bezier(tc: &TestCase, bounds: Box2D<f64>) -> QuadraticBezierSegment<f64> {
    let [from, ctrl, to] = tc.draw(gs::arrays(point_in(bounds)));

    tc.assume((to - from).length() >= MIN_LEN || (ctrl - from).length() >= MIN_LEN);
    QuadraticBezierSegment { from, ctrl, to }
}

#[hegel::composite]
pub fn cubic_bezier(tc: &TestCase, bounds: Box2D<f64>) -> CubicBezierSegment<f64> {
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
pub fn svg_arc(tc: &TestCase, bounds: Box2D<f64>) -> SvgArc<f64> {
    let max_r = bounds.size().to_vector().length() * 0.5;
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

/// Arbitrary [`DrawCommand`] within `bounds`.
#[hegel::composite]
pub fn draw_command(tc: &TestCase, bounds: Box2D<f64>) -> DrawCommand {
    tc.draw(hegel::one_of!(
        line_segment(bounds).map(DrawCommand::LineTo),
        quadratic_bezier(bounds).map(DrawCommand::QuadraticBezier),
        cubic_bezier(bounds).map(DrawCommand::CubicBezier),
        svg_arc(bounds).map(DrawCommand::Arc),
    ))
}

/// Axis-aligned rectangle within `bounds` with width and height >= `min_extent`.
#[hegel::composite]
pub fn rect_in(tc: &TestCase, bounds: Box2D<f64>, min_extent: f64) -> Box2D<f64> {
    let width = tc.draw(coord(min_extent, bounds.width()));
    let height = tc.draw(coord(min_extent, bounds.height()));
    let min = tc.draw(point_in(Box2D::new(
        bounds.min,
        point(bounds.max.x - width, bounds.max.y - height),
    )));
    Box2D::new(min, min + vector(width, height))
}

#[hegel::composite]
pub fn fill_rule(tc: &TestCase) -> FillRule {
    if tc.draw(gs::booleans()) {
        FillRule::NonZero
    } else {
        FillRule::EvenOdd
    }
}

/// Closed polygonal `Stroke` connecting `pts` in order.
pub fn poly_stroke(pts: &[Point<f64>]) -> Stroke {
    Stroke::new(
        pts.first().copied().unwrap_or_default(),
        pts.iter()
            .zip(pts.iter().cycle().skip(1))
            .take(pts.len())
            .map(|(&from, &to)| DrawCommand::LineTo(LineSegment { from, to }))
            .collect(),
        None,
    )
}

/// CCW axis-aligned rectangle `Stroke`.
pub fn rect_stroke(rect: Box2D<f64>) -> Stroke {
    poly_stroke(&[
        rect.min,
        point(rect.max.x, rect.min.y),
        rect.max,
        point(rect.min.x, rect.max.y),
    ])
}

/// Simple CCW star-shaped polygon with 3 to 8 vertices in `bounds`.
#[hegel::composite]
pub fn simple_polygon_stroke(tc: &TestCase, bounds: Box2D<f64>) -> Stroke {
    let mut pts = tc.draw(gs::vecs(point_in(bounds)).min_size(3).max_size(8));
    let centroid = pts
        .iter()
        .fold(Vector::zero(), |acc, p| acc + p.to_vector())
        / pts.len() as f64;
    pts.sort_by(|a, b| {
        let ang_a = (a.to_vector() - centroid).angle_from_x_axis().radians;
        let ang_b = (b.to_vector() - centroid).angle_from_x_axis().radians;
        ang_a.total_cmp(&ang_b)
    });

    let stroke = poly_stroke(&pts);
    tc.assume(
        stroke
            .commands()
            .iter()
            .all(|c| (c.end_point() - c.start_point()).length() >= MIN_LEN)
            && stroke.bounding_box().area() >= MIN_LEN,
    );
    stroke
}

/// Closed circular `Stroke` centered at `center` with radius `r`.
pub fn circle_stroke_at(center: Point<f64>, r: f64) -> Stroke {
    let right = center + vector(r, 0.0);
    let left = center - vector(r, 0.0);
    let radii = Vector::splat(r);
    let flags = ArcFlags {
        large_arc: false,
        sweep: true,
    };
    let top_arc = SvgArc {
        from: right,
        to: left,
        radii,
        x_rotation: Angle::zero(),
        flags,
    };
    let bottom_arc = SvgArc {
        from: left,
        to: right,
        radii,
        x_rotation: Angle::zero(),
        flags,
    };
    Stroke::new(
        right,
        vec![DrawCommand::Arc(top_arc), DrawCommand::Arc(bottom_arc)],
        None,
    )
}
