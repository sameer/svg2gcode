//! Curve flattening into polylines and circular arcs.

mod arcs;

pub use self::arcs::{ArcOrLineSegment, FlattenWithArcs};
use crate::geom::{
    curves::{Arc, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc},
    primitives::Point,
    traits::ParamCurve,
};

/// Flattens a 2D curve into a polyline (excluding the start point, ending at the end point)
/// whose maximum deviation from the true curve is at most `tolerance`.
pub trait Flatten {
    #[must_use]
    fn flattened(&self, tolerance: f64) -> Vec<Point>;
}

impl Flatten for LineSegment {
    fn flattened(&self, _tolerance: f64) -> Vec<Point> {
        vec![self.to]
    }
}

/// Upper bound on uniform subdivision steps to guard against OOM on degenerate tolerances/coordinates.
const MAX_FLATTEN_STEPS: usize = 1 << 20;

fn finite_step_count(raw: f64) -> usize {
    if raw.is_finite() && raw >= 1.0 {
        (raw.ceil() as usize).min(MAX_FLATTEN_STEPS)
    } else {
        1
    }
}

impl Flatten for QuadraticBezierSegment {
    /// Uses Wang's formula for uniform `t`-stepping within `tolerance`.
    fn flattened(&self, tolerance: f64) -> Vec<Point> {
        let second_deriv = (self.from - self.ctrl) + (self.to - self.ctrl);
        let err = second_deriv.length();
        let steps = if tolerance > 0.0 && err.is_finite() {
            finite_step_count((err / (4.0 * tolerance)).sqrt())
        } else {
            1
        };

        let mut points = Vec::with_capacity(steps);
        let inv_steps = 1.0 / (steps as f64);
        for i in 1..steps {
            let t = (i as f64) * inv_steps;
            points.push(self.sample(t));
        }
        points.push(self.to);
        points
    }
}

impl Flatten for CubicBezierSegment {
    /// Uses Wang's formula for uniform `t`-stepping within `tolerance`.
    fn flattened(&self, tolerance: f64) -> Vec<Point> {
        let d1 = (self.from - self.ctrl1) + (self.ctrl2 - self.ctrl1);
        let d2 = (self.ctrl1 - self.ctrl2) + (self.to - self.ctrl2);
        let max_err = d1.length().max(d2.length());
        let steps = if tolerance > 0.0 && max_err.is_finite() {
            finite_step_count((0.75 * max_err / tolerance).sqrt())
        } else {
            1
        };

        let mut points = Vec::with_capacity(steps);
        let inv_steps = 1.0 / (steps as f64);
        for i in 1..steps {
            let t = (i as f64) * inv_steps;
            points.push(self.sample(t));
        }
        points.push(self.to);
        points
    }
}

impl Flatten for Arc {
    /// Flattens the elliptical arc into uniform angular steps within `tolerance`.
    fn flattened(&self, tolerance: f64) -> Vec<Point> {
        let sweep = self.sweep_angle.radians;
        if sweep == 0.0 || !sweep.is_finite() {
            return vec![self.to()];
        }
        let max_radius = self.radii.x.abs().max(self.radii.y.abs());
        let steps = if tolerance > 0.0 && 2.0 * max_radius > tolerance && max_radius.is_finite() {
            // Chord error of a circle of radius R with step angle dθ is
            //   R * (1 - cos(dθ/2)) = 2 * R * sin²(dθ/4) <= tolerance
            //   => dθ <= 4 * asin(sqrt(tolerance / (2 * R)))
            // Half-angle form avoids catastrophic cancellation in `1 - tol/R` as `tol/R -> 0`.
            let max_step = 4.0
                * (tolerance / (2.0 * max_radius))
                    .sqrt()
                    .clamp(0.0, 1.0)
                    .asin();
            if max_step > 0.0 {
                finite_step_count(sweep.abs() / max_step)
            } else {
                1
            }
        } else {
            1
        };

        let mut points = Vec::with_capacity(steps);
        let inv_steps = 1.0 / (steps as f64);
        for i in 1..steps {
            let t = (i as f64) * inv_steps;
            points.push(self.sample(t));
        }
        points.push(self.to());
        points
    }
}

impl Flatten for SvgArc {
    fn flattened(&self, tolerance: f64) -> Vec<Point> {
        if self.is_straight_line() {
            vec![self.to]
        } else {
            Flatten::flattened(&self.to_arc(), tolerance)
        }
    }
}

#[cfg(test)]
mod tests {
    use hegel::TestCase;

    use super::Flatten;
    use crate::geom::{
        curves::LineSegment,
        primitives::{Box2D, Point},
        test_generators::{coord, cubic_bezier, quadratic_bezier, svg_arc},
        traits::ParamCurve,
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-100.0, -100.0), Point::new(100.0, 100.0));

    fn max_polyline_deviation(curve: &impl ParamCurve, pts: &[Point]) -> f64 {
        const SAMPLES: usize = 200;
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

    #[hegel::test]
    fn flattened_curves_stay_within_tolerance(tc: TestCase) {
        let tolerance = tc.draw(coord(1e-3, 1.0));

        let qbs = tc.draw(quadratic_bezier(BOUNDS));
        let q_pts = Flatten::flattened(&qbs, tolerance);
        tc.event_value("flatten/quad_pts", q_pts.len() as f64);
        assert_eq!(q_pts.last().copied(), Some(qbs.to));
        let q_err = max_polyline_deviation(&qbs, &q_pts);
        assert!(
            q_err <= tolerance + 1e-12,
            "quadratic flattened error {q_err} > tolerance {tolerance} for {qbs:?}"
        );

        let cbs = tc.draw(cubic_bezier(BOUNDS));
        let c_pts = Flatten::flattened(&cbs, tolerance);
        tc.event_value("flatten/cubic_pts", c_pts.len() as f64);
        assert_eq!(c_pts.last().copied(), Some(cbs.to));
        let c_err = max_polyline_deviation(&cbs, &c_pts);
        assert!(
            c_err <= tolerance + 1e-12,
            "cubic flattened error {c_err} > tolerance {tolerance} for {cbs:?}"
        );

        let line = tc.draw(crate::geom::test_generators::line_segment(BOUNDS));
        assert_eq!(Flatten::flattened(&line, tolerance), vec![line.to]);

        let svg_a = tc.draw(svg_arc(BOUNDS));
        let arc = svg_a.to_arc();
        let a_pts = Flatten::flattened(&arc, tolerance);
        assert_eq!(Flatten::flattened(&svg_a, tolerance), a_pts);
        tc.event_value("flatten/arc_pts", a_pts.len() as f64);
        assert_eq!(a_pts.last().copied(), Some(arc.to()));
        let a_err = max_polyline_deviation(&arc, &a_pts);
        assert!(
            a_err <= tolerance + 1e-12,
            "arc flattened error {a_err} > tolerance {tolerance} for {arc:?}"
        );
    }

    #[test]
    fn flatten_degenerate_svg_arc_returns_endpoint() {
        let straight = super::SvgArc {
            from: Point::new(1.0, 2.0),
            to: Point::new(5.0, 6.0),
            radii: crate::geom::primitives::vector(0.0, 4.0),
            x_rotation: crate::geom::primitives::Angle::zero(),
            flags: crate::geom::curves::ArcFlags::default(),
        };
        assert_eq!(Flatten::flattened(&straight, 0.01), vec![straight.to]);
    }
}
