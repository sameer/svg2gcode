//! Shared `hegel` generators and geometry builders for `star` property tests.

use hegel::{Generator as _, TestCase, generators as gs};

use super::{DrawCommand, FillRule, Stroke};
pub use crate::geom::test_generators::{
    coord, cubic_bezier, line_segment, point_in, quadratic_bezier, rect_in, svg_arc,
};
use crate::geom::{
    curves::{ArcFlags, LineSegment, SvgArc},
    primitives::{Angle, Box2D, Point, Vector, point, vector},
    test_generators::MIN_LEN,
};

/// Arbitrary [`DrawCommand`] within `bounds`.
#[hegel::composite]
pub fn draw_command(tc: &TestCase, bounds: Box2D) -> DrawCommand {
    tc.draw(hegel::one_of!(
        line_segment(bounds).map(DrawCommand::LineTo),
        quadratic_bezier(bounds).map(DrawCommand::QuadraticBezier),
        cubic_bezier(bounds).map(DrawCommand::CubicBezier),
        svg_arc(bounds).map(DrawCommand::Arc),
    ))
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
pub fn poly_stroke(pts: &[Point]) -> Stroke {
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
pub fn rect_stroke(rect: Box2D) -> Stroke {
    poly_stroke(&[
        rect.min,
        point(rect.max.x, rect.min.y),
        rect.max,
        point(rect.min.x, rect.max.y),
    ])
}

/// Simple CCW star-shaped polygon with 3 to 8 vertices in `bounds`.
#[hegel::composite]
pub fn simple_polygon_stroke(tc: &TestCase, bounds: Box2D) -> Stroke {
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
pub fn circle_stroke_at(center: Point, r: f64) -> Stroke {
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
