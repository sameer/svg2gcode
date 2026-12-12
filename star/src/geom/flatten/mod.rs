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

impl Flatten for QuadraticBezierSegment {
    /// Uses Wang's formula for uniform `t`-stepping within `tolerance`.
    fn flattened(&self, tolerance: f64) -> Vec<Point> {
        let second_deriv = (self.from - self.ctrl) + (self.to - self.ctrl);
        let err = second_deriv.length();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let steps = if tolerance > 0.0 && err.is_finite() {
            ((err / (4.0 * tolerance)).sqrt().ceil() as usize).max(1)
        } else {
            1
        };

        let mut points = Vec::with_capacity(steps);
        #[allow(clippy::cast_precision_loss)]
        let inv_steps = 1.0 / (steps as f64);
        for i in 1..steps {
            #[allow(clippy::cast_precision_loss)]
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
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let steps = if tolerance > 0.0 && max_err.is_finite() {
            ((0.75 * max_err / tolerance).sqrt().ceil() as usize).max(1)
        } else {
            1
        };

        let mut points = Vec::with_capacity(steps);
        #[allow(clippy::cast_precision_loss)]
        let inv_steps = 1.0 / (steps as f64);
        for i in 1..steps {
            #[allow(clippy::cast_precision_loss)]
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
        if sweep == 0.0 {
            return vec![self.to()];
        }
        let max_radius = self.radii.x.abs().max(self.radii.y.abs());
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let steps = if tolerance > 0.0 && 2.0 * max_radius > tolerance && max_radius.is_finite() {
            // Chord error of a circle of radius R with step angle dθ is R * (1 - cos(dθ/2)).
            // Require R * (1 - cos(dθ/2)) <= tolerance  =>  dθ <= 2 * acos(1 - tolerance / R).
            let max_step = 2.0 * (1.0 - tolerance / max_radius).clamp(-1.0, 1.0).acos();
            if max_step > 0.0 {
                ((sweep.abs() / max_step).ceil() as usize).max(1)
            } else {
                1
            }
        } else {
            1
        };

        let mut points = Vec::with_capacity(steps);
        #[allow(clippy::cast_precision_loss)]
        let inv_steps = 1.0 / (steps as f64);
        for i in 1..steps {
            #[allow(clippy::cast_precision_loss)]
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
        assert_eq!(q_pts.last().copied(), Some(qbs.to));
        let q_err = max_polyline_deviation(&qbs, &q_pts);
        assert!(
            q_err <= tolerance + 1e-12,
            "quadratic flattened error {q_err} > tolerance {tolerance} for {qbs:?}"
        );

        let cbs = tc.draw(cubic_bezier(BOUNDS));
        let c_pts = Flatten::flattened(&cbs, tolerance);
        assert_eq!(c_pts.last().copied(), Some(cbs.to));
        let c_err = max_polyline_deviation(&cbs, &c_pts);
        assert!(
            c_err <= tolerance + 1e-12,
            "cubic flattened error {c_err} > tolerance {tolerance} for {cbs:?}"
        );

        let svg_a = tc.draw(svg_arc(BOUNDS));
        let arc = svg_a.to_arc();
        let a_pts = Flatten::flattened(&arc, tolerance);
        assert_eq!(a_pts.last().copied(), Some(arc.to()));
        let a_err = max_polyline_deviation(&arc, &a_pts);
        assert!(
            a_err <= tolerance + 1e-12,
            "arc flattened error {a_err} > tolerance {tolerance} for {arc:?}"
        );
    }
}
