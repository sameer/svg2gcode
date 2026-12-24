//! Approximate Bézier curves and elliptical arcs with circular arcs and line segments.

use std::f64::consts::{PI, TAU};

use smallvec::SmallVec;

use crate::geom::{
    curves::{Arc, ArcFlags, CubicBezierSegment, Line, LineSegment, SvgArc},
    primitives::{Angle, Point, Vector},
    traits::ParamCurve,
};

pub enum ArcOrLineSegment {
    Arc(SvgArc),
    Line(LineSegment),
}

#[cfg(test)]
impl ArcOrLineSegment {
    fn from(&self) -> Point {
        match self {
            Self::Arc(svg_arc) => svg_arc.from,
            Self::Line(line_segment) => line_segment.from,
        }
    }

    fn to(&self) -> Point {
        match self {
            Self::Arc(svg_arc) => svg_arc.to,
            Self::Line(line_segment) => line_segment.to,
        }
    }
}

/// Calculates the distance from `p` to the nearest point on `arc`.
fn point_to_arc_dist(p: Point, arc: &Arc) -> f64 {
    let from_center = p - arc.center;
    let angle = from_center.y.atan2(from_center.x);
    let t_raw =
        (angle - arc.x_rotation.radians - arc.start_angle.radians) / arc.sweep_angle.radians;
    let full_rev = TAU / arc.sweep_angle.radians.abs();
    let calc_dist = |t: f64| (arc.sample(t.clamp(0.0, 1.0)) - p).length();

    calc_dist(t_raw)
        .min(calc_dist(t_raw + full_rev))
        .min(calc_dist(t_raw - full_rev))
}

fn arc_from_endpoints_and_tangents(
    from: Point,
    from_tangent: Vector,
    to: Point,
    to_tangent: Vector,
) -> Option<SvgArc> {
    // The arc center must be perpendicular to the tangent at each endpoint.
    // Intersect the two normal lines to find it.
    let center = Line {
        point: from,
        vector: from_tangent.perp(),
    }
    .intersection(&Line {
        point: to,
        vector: to_tangent.perp(),
    })?;

    let radius = (from - center).length();
    if radius < 1e-8 {
        return None;
    }

    // Use the 2D determinant + dot product to identify winding direction.
    // See https://www.w3.org/TR/SVG/paths.html#PathDataEllipticalArcCommands
    let flags = {
        let from_center = (from - center).normalize();
        let to_center = (to - center).normalize();

        let det = from_center.cross(to_center);
        let dot = from_center.dot(to_center);
        let atan2 = det.atan2(dot);
        ArcFlags {
            large_arc: atan2.abs() >= PI,
            sweep: atan2.is_sign_positive(),
        }
    };

    Some(SvgArc {
        from,
        to,
        radii: Vector::splat(radius),
        // This is a circular arc
        x_rotation: Angle::zero(),
        flags,
    })
}

pub trait FlattenWithArcs {
    fn flattened(&self, tolerance: f64) -> Vec<ArcOrLineSegment> {
        let mut acc = vec![];
        self.flatten_into(tolerance, &mut acc);
        acc
    }

    fn flatten_into(&self, tolerance: f64, acc: &mut Vec<ArcOrLineSegment>);
}

/// Returns whether the cubic Bézier segment lies within `tolerance` of its baseline.
fn cbs_approx_linear(cbs: &CubicBezierSegment, tolerance: f64) -> bool {
    // Some helpful math:
    //
    // Take each point in the Bezier's equation and find the closest point to it
    // on the baseline:
    //
    // from --> from (0)
    // ctrl1 --> x (d1)
    // ctrl2 --> y (d2)
    // to --> to (0)
    //
    // Can construct a parameterized equation using these points:
    // f(t) = w1*to + w2*x + w3*y + w4*from
    // where the weights are the same as those in the Bezier sample function B(t):
    // w1 = (1-t)^3, w2 = 3(1-t)^2t, w3 = 3(1-t)t^2, w4 = t^3
    //
    // To calculate dist(B(t), baseline) we use f(t):
    // ||B(t) - f(t)|| = ||w1 (from - from) + w2(ctrl1 - x) + w3(ctrl2 - y) + w4(to - to)||
    //                 = ||w2(ctrl1 - x) + w3(ctrl2 - y)||
    //
    // Set an upper bound on the error by inequality:
    // ||w2(ctrl1 - x) + w3(ctrl2 - y)|| <= ||w2(ctrl1 - x)|| + ||w3(ctrl2 - y)||
    //                                   <= w2 ||ctrl1 - x|| + w3 ||ctrl2 - y||
    //
    // A more conservative upper bound allows us to factor:
    //                                   <= (w2 + w3) * max(||ctrl1 - x||, ||ctrl2 - y||)
    // Substituting, we get:
    // w2 + w3 = 3(1-t)^2 * t + 3(1-t)t^2 = 3t(1-t)((1 - t) + t) = 3t(1 - t)
    //
    // The maximum value of 3t(1 - t) with t in [0, 1] is 0.75 at t = 0.5.
    // So we can use this as yet another more conservative bound to arrive at:
    // dist(B(t), baseline) <= 0.75 * max(||ctrl1 - x||, ||ctrl2 - y||)
    //                      <= 0.75 * ||ctrl1 - x||
    //                  AND <= 0.75 * ||ctrl2 - y||
    let baseline = cbs.baseline();
    let limit = tolerance * (4.0 / 3.0);
    let limit_sq = limit * limit;

    let dist_sq = |p: Point| {
        if baseline.square_length() < 1e-16 {
            // Chord is actually a single point
            (p - cbs.from).square_length()
        } else {
            (baseline.closest_point(p) - p).square_length()
        }
    };

    dist_sq(cbs.ctrl1) <= limit_sq && dist_sq(cbs.ctrl2) <= limit_sq
}

/// Verifies that `cbs` lies within `tolerance` of `svg_arc`.
fn cubic_within_arc_tolerance(cbs: &CubicBezierSegment, svg_arc: &SvgArc, tolerance: f64) -> bool {
    let arc = svg_arc.to_arc();
    let sweep = arc.sweep_angle.radians;
    if !arc.center.x.is_finite() || !arc.center.y.is_finite() || sweep.abs() >= PI {
        return false;
    }

    let q0 = cbs.from - arc.center;
    let q1 = cbs.ctrl1 - arc.center;
    let q2 = cbs.ctrl2 - arc.center;
    let q3 = cbs.to - arc.center;

    let sign = if sweep >= 0.0 { 1.0 } else { -1.0 };
    let in_sector = |q: Vector| sign * q0.cross(q) >= 0.0 && sign * q.cross(q3) >= 0.0;
    if !in_sector(q1) || !in_sector(q2) {
        return false;
    }

    let r = arc.radii.x.abs();
    // Reject near-straight arcs where `f64::EPSILON * r²` approaches the `2 * r * tolerance`
    // band of `q·q` (so they are split and emitted as line segments instead).
    if r * f64::EPSILON > 1e-4 * tolerance {
        return false;
    }
    let r_min = (r - tolerance).max(0.0);
    let r_max = r + tolerance;
    let min_sq = r_min * r_min;
    let max_sq = r_max * r_max;

    let b = [
        q0.dot(q0),
        q0.dot(q1),
        (2.0 * q0.dot(q2) + 3.0 * q1.dot(q1)) / 5.0,
        (q0.dot(q3) + 9.0 * q1.dot(q2)) / 10.0,
        (2.0 * q1.dot(q3) + 3.0 * q2.dot(q2)) / 5.0,
        q2.dot(q3),
        q3.dot(q3),
    ];
    b.into_iter().all(|bk| bk >= min_sq && bk <= max_sq)
}

/// Checks if `cbs` points are all equal.
fn cbs_is_degenerate(cbs: &CubicBezierSegment) -> bool {
    cbs.to == cbs.from && cbs.ctrl1 == cbs.from && cbs.ctrl2 == cbs.from
}

impl FlattenWithArcs for CubicBezierSegment {
    /// Flattens a cubic Bézier segment into a series of arcs and line segments.
    ///
    /// Uses the splitting algorithm from Kaewsaiha & Dejdumrong, checking Bézier flatness and
    /// Bézier-arc tolerance analytically.
    ///
    /// <https://sci-hub.st/https://doi.org/10.1109/CGIV.2012.20>
    fn flatten_into(&self, tolerance: f64, acc: &mut Vec<ArcOrLineSegment>) {
        if cbs_is_degenerate(self) {
            return;
        } else if cbs_approx_linear(self, tolerance) {
            if self.to != self.from {
                acc.push(ArcOrLineSegment::Line(self.baseline()));
            }
            return;
        }

        let mut splits: SmallVec<[f64; 4]> = SmallVec::from_slice(&[0.0]);
        splits.extend(self.inflections());
        splits.push(1.0);

        for window in splits.array_windows::<2>() {
            let inner_bezier = self.split_range(window[0]..window[1]);

            if cbs_is_degenerate(&inner_bezier) {
                continue;
            }
            if cbs_approx_linear(&inner_bezier, tolerance) {
                if inner_bezier.to != inner_bezier.from {
                    acc.push(ArcOrLineSegment::Line(inner_bezier.baseline()));
                }
                continue;
            }

            if let Some(svg_arc) = arc_from_endpoints_and_tangents(
                inner_bezier.from,
                inner_bezier.derivative(0.0),
                inner_bezier.to,
                inner_bezier.derivative(1.0),
            )
            .filter(|svg_arc| cubic_within_arc_tolerance(&inner_bezier, svg_arc, tolerance))
            {
                acc.push(ArcOrLineSegment::Arc(svg_arc));
            } else {
                let (left, right) = inner_bezier.split(0.5);
                left.flatten_into(tolerance, acc);
                right.flatten_into(tolerance, acc);
            }
        }
    }
}

impl FlattenWithArcs for SvgArc {
    fn flatten_into(&self, tolerance: f64, acc: &mut Vec<ArcOrLineSegment>) {
        if self.to == self.from {
            return;
        } else if self.is_straight_line() {
            acc.push(ArcOrLineSegment::Line(LineSegment {
                from: self.from,
                to: self.to,
            }));
            return;
        } else if (self.radii.x.abs() - self.radii.y.abs()).abs() < 1e-8 {
            acc.push(ArcOrLineSegment::Arc(*self));
            return;
        }

        self.to_arc().flatten_into(tolerance, acc);
    }
}

impl FlattenWithArcs for Arc {
    fn flatten_into(&self, tolerance: f64, acc: &mut Vec<ArcOrLineSegment>) {
        let chord = LineSegment {
            from: self.sample(0.0),
            to: self.sample(1.0),
        };
        if chord.from == chord.to {
            return;
        }

        if !self.center.x.is_finite()
            || !self.center.y.is_finite()
            || self.sweep_angle.radians.abs() < 1e-8
        {
            acc.push(ArcOrLineSegment::Line(chord));
            return;
        }
        // Upper bound on distance from the elliptical arc to its chord.
        // A circle with radius `max(|rx|, |ry|)` and the same sweep
        // deviates at most by `r * (1 - cos(sweep / 2))`.
        if self.sweep_angle.radians.abs() < PI {
            let max_radius = self.radii.x.abs().max(self.radii.y.abs());
            let (_, cos_half_sweep) = (self.sweep_angle * 0.5).sin_cos();
            let max_chord_error = max_radius * (1.0 - cos_half_sweep);
            if max_chord_error < tolerance {
                acc.push(ArcOrLineSegment::Line(chord));
                return;
            }
        }
        if let Some(svg_arc) = arc_from_endpoints_and_tangents(
            chord.from,
            self.sample_tangent(0.0),
            chord.to,
            self.sample_tangent(1.0),
        )
        .filter(|approx_svg_arc| {
            let approx_arc = approx_svg_arc.to_arc();
            let max_deviation = (1..20)
                .map(|i| f64::from(i) / 20.0)
                .map(|t| point_to_arc_dist(self.sample(t), &approx_arc))
                .fold(0.0_f64, f64::max);

            max_deviation < tolerance
        }) {
            acc.push(ArcOrLineSegment::Arc(svg_arc));
        } else {
            let (left, right) = self.split(0.5);
            left.flatten_into(tolerance, acc);
            right.flatten_into(tolerance, acc);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts;

    use hegel::TestCase;

    use super::{ArcOrLineSegment, FlattenWithArcs};
    use crate::geom::{
        primitives::{Box2D, Point},
        test_generators::{coord, open_cubic_bezier, svg_arc},
        traits::ParamCurve,
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-100.0, -100.0), Point::new(100.0, 100.0));

    /// Approximate one-sided Hausdorff distance. Take evenly spaced samples of `curve`,
    /// find the closest point on any flattened segment and return the maximum deviation.
    fn approx_max_deviation(curve: &impl ParamCurve, segments: &[ArcOrLineSegment]) -> f64 {
        const MAX_SAMPLES: usize = 200;
        (0..=MAX_SAMPLES)
            .map(|step| {
                let sample_t = step as f64 / MAX_SAMPLES as f64;
                let sample_point = curve.sample(sample_t);
                segments
                    .iter()
                    .map(|segment| match segment {
                        ArcOrLineSegment::Arc(svg_arc) => {
                            let arc = svg_arc.to_arc();
                            let from_center = sample_point - arc.center;
                            let sweep_radians = arc.sweep_angle.radians;
                            let angle_from_start = (from_center.y.atan2(from_center.x)
                                - arc.x_rotation.radians
                                - arc.start_angle.radians)
                                .rem_euclid(consts::TAU);
                            let projected_t = if sweep_radians >= 0.0 {
                                angle_from_start / sweep_radians
                            } else {
                                (angle_from_start - consts::TAU) / sweep_radians
                            };
                            [0.0, 1.0, projected_t.clamp(0.0, 1.0)]
                                .map(|arc_t| (sample_point - arc.sample(arc_t)).length())
                                .into_iter()
                                .fold(f64::INFINITY, f64::min)
                        }
                        ArcOrLineSegment::Line(line) => {
                            (line.closest_point(sample_point) - sample_point).length()
                        }
                    })
                    .fold(f64::INFINITY, f64::min)
            })
            .fold(0.0_f64, f64::max)
    }

    #[hegel::test]
    fn flattened_arcs_within_tolerance_and_continuous(tc: TestCase) {
        let cbs = tc.draw(open_cubic_bezier(BOUNDS, 1e-3));

        let tolerance = tc.draw(coord(1e-3, 1.0));
        let segments = FlattenWithArcs::flattened(&cbs, tolerance);
        tc.event_value("flatten_arcs/segment_count", segments.len() as f64);
        if segments
            .iter()
            .any(|s| matches!(s, ArcOrLineSegment::Arc(_)))
        {
            tc.event("flatten_arcs/emitted_arc");
        }
        if segments
            .iter()
            .any(|s| matches!(s, ArcOrLineSegment::Line(_)))
        {
            tc.event("flatten_arcs/emitted_line");
        }
        let [first, ..] = segments.as_slice() else {
            panic!("flattening emits at least one segment");
        };

        let first_start = first.from();
        let last_end = segments.last().unwrap().to();
        assert_eq!(first_start, cbs.from);
        assert_eq!(last_end, cbs.to);

        for [a, b] in segments.array_windows::<2>() {
            let prev_end = a.to();
            let next_start = b.from();
            assert_eq!(prev_end, next_start);
        }

        let dist = approx_max_deviation(&cbs, &segments);
        assert!(
            dist <= tolerance,
            "Hausdorff distance {dist} exceeds tolerance {tolerance}"
        );
    }

    #[ignore = "arc-arc flattening currently can't guarantee tolerance due to discrete point sampling"]
    #[hegel::test]
    fn flattened_svg_arc_preserves_endpoints_and_continuity(tc: TestCase) {
        let arc = tc.draw(svg_arc(BOUNDS));
        let tolerance = tc.draw(coord(1e-3, 1.0));

        let segments = FlattenWithArcs::flattened(&arc, tolerance);
        let [first, ..] = segments.as_slice() else {
            panic!("arc flattening must emit at least one segment");
        };

        let raw_arc = arc.to_arc();
        let first_start = first.from();
        let last_end = segments.last().unwrap().to();
        assert!(
            (first_start - arc.from).length() < 1e-8,
            "start mismatch: got {first_start:?}, expected {:?}",
            arc.from
        );
        assert!(
            (last_end - arc.to).length() < 1e-8,
            "end mismatch: got {last_end:?}, expected {:?}",
            arc.to
        );

        for [a, b] in segments.array_windows::<2>() {
            let prev_end = a.to();
            let next_start = b.from();
            assert!(
                (prev_end - next_start).length() < 1e-12,
                "discontinuity {prev_end:?} -> {next_start:?}"
            );
        }

        let dist = approx_max_deviation(&raw_arc, &segments);
        assert!(
            dist <= tolerance,
            "Hausdorff distance {dist} exceeds tolerance {tolerance}"
        );
    }
}
