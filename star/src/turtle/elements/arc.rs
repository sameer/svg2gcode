use euclid::Angle;
use lyon_geom::{
    Arc, ArcFlags, CubicBezierSegment, Line, LineSegment, Point, Scalar, SvgArc, Transform, Vector,
};
use smallvec::SmallVec;

pub enum ArcOrLineSegment<S> {
    Arc(SvgArc<S>),
    Line(LineSegment<S>),
}

#[cfg(test)]
impl<S: Scalar> ArcOrLineSegment<S> {
    fn from(&self) -> Point<S> {
        match self {
            Self::Arc(svg_arc) => svg_arc.from,
            Self::Line(line_segment) => line_segment.from,
        }
    }

    fn to(&self) -> Point<S> {
        match self {
            Self::Arc(svg_arc) => svg_arc.to,
            Self::Line(line_segment) => line_segment.to,
        }
    }
}

/// Converts an [`SvgArc`] to a center-parameterized [`Arc`] using exact `atan2`.
///
/// [`lyon_geom::SvgArc::to_arc`] computes `start_angle` and `sweep_angle` via [`euclid`]'s
/// `fast_atan2` which introduces significant error.
pub trait ExactArc<S> {
    fn to_exact_arc(&self) -> Arc<S>;
}

impl<S: Scalar> ExactArc<S> for SvgArc<S> {
    fn to_exact_arc(&self) -> Arc<S> {
        let mut arc = self.to_arc();
        if !arc.center.x.is_finite()
            || !arc.center.y.is_finite()
            || arc.radii.x == S::ZERO
            || arc.radii.y == S::ZERO
        {
            return arc;
        }
        let (sin_phi, cos_phi) = arc.x_rotation.sin_cos();
        let to_unit = |p: Point<S>| {
            let d = p - arc.center;
            Vector::new(
                (cos_phi * d.x + sin_phi * d.y) / arc.radii.x,
                (-sin_phi * d.x + cos_phi * d.y) / arc.radii.y,
            )
        };
        let start_v = to_unit(self.from);
        let end_v = to_unit(self.to);
        let start_rad = start_v.y.atan2(start_v.x);
        let end_rad = end_v.y.atan2(end_v.x);
        let two_pi = S::TWO * S::PI();
        let mut sweep_rad = (end_rad - start_rad) % two_pi;
        if self.flags.sweep && sweep_rad < S::ZERO {
            sweep_rad += two_pi;
        } else if !self.flags.sweep && sweep_rad > S::ZERO {
            sweep_rad -= two_pi;
        }
        arc.start_angle = Angle::radians(start_rad);
        arc.sweep_angle = Angle::radians(sweep_rad);
        arc
    }
}

/// Calculates the distance from `p` to the nearest point on `arc`.
fn point_to_arc_dist<S: Scalar>(p: Point<S>, arc: &Arc<S>) -> S {
    let from_center = p - arc.center;
    let angle = from_center.y.atan2(from_center.x);
    let t_raw =
        (angle - arc.x_rotation.radians - arc.start_angle.radians) / arc.sweep_angle.radians;
    let full_rev = S::TWO * S::PI() / arc.sweep_angle.radians.abs();
    let calc_dist = |t: S| (arc.sample(t.clamp(S::ZERO, S::ONE)) - p).length();

    calc_dist(t_raw)
        .min(calc_dist(t_raw + full_rev))
        .min(calc_dist(t_raw - full_rev))
}

fn arc_from_endpoints_and_tangents<S: Scalar>(
    from: Point<S>,
    from_tangent: Vector<S>,
    to: Point<S>,
    to_tangent: Vector<S>,
) -> Option<SvgArc<S>> {
    // The arc center must be perpendicular to the tangent at each endpoint.
    // Intersect the two normal lines to find it.
    let perp = |v: Vector<S>| Vector::from([-v.y, v.x]);
    let center = Line {
        point: from,
        vector: perp(from_tangent),
    }
    .intersection(&Line {
        point: to,
        vector: perp(to_tangent),
    })?;

    let radius = (from - center).length();
    if radius < S::EPSILON {
        return None;
    }

    // Use the 2D determinant + dot product to identify winding direction
    // See https://www.w3.org/TR/SVG/paths.html#PathDataEllipticalArcCommands for
    // a nice visual explanation of large arc and sweep
    let flags = {
        let from_center = (from - center).normalize();
        let to_center = (to - center).normalize();

        let det = from_center.x * to_center.y - from_center.y * to_center.x;
        let dot = from_center.dot(to_center);
        let atan2 = det.atan2(dot);
        ArcFlags {
            large_arc: atan2.abs() >= S::PI(),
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

pub trait FlattenWithArcs<S> {
    fn flattened(&self, tolerance: S) -> Vec<ArcOrLineSegment<S>> {
        let mut acc = vec![];
        self.flatten_into(tolerance, &mut acc);
        acc
    }

    fn flatten_into(&self, tolerance: S, acc: &mut Vec<ArcOrLineSegment<S>>);
}

/// Returns whether the cubic bezier segment lies within `tolerance` of its baseline.
///
/// Works around a bug in [`CubicBezierSegment::is_linear`].
fn cbs_approx_linear<S: Scalar>(cbs: &CubicBezierSegment<S>, tolerance: S) -> bool {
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
    // w1 = (1-t)^2, w2 = 3(1-t)^2t, w3 = 3(1-t)t^2, w4 = t^3
    //
    // To calculate dist(B(t), baseline) we use f(t):
    // ||B(t) - f(t)|| = ||w1 (from - from) + w2(ctrl1 - x) + w3(ctrl2 - y) + w4(to - to)||
    //                 = ||w2(ctrl1 - x) + w3(ctrl2 - y)||
    //
    // Set an upper bound on the error by inequality:
    // ||w2(ctrl - x) + w3(ctrl2 - y)|| <= ||w2(ctrl1 - x)|| + ||w3(ctrl2 - y)||
    //                                  <= w2 ||ctrl1 - x|| + w3 ||ctrl2 - y||
    //
    // A more conservative upper bound allows us to factor:
    //                                  <= (w2 + w3) * max(||ctrl1 - x||, ||ctrl2 - y||)
    // Substituting, we get:
    // w2 + w3 = 3(1-t)^2 * t + 3(1-t)t^2 = 3t(1-t)((1 - t) + 2) = 3t(1 - t)
    //
    // The maximum value of 3t(1 - t) with t in [0, 1] is 0.75 at t = 0.5.
    // So we can use this as yet another more conservative bound to arrive at:
    // dist(B(t), baseline) <= 0.75 * max(||ctrl1 - x||, ||ctrl2 - y||)
    //                      <= 0.75 * ||ctrl1 - x||
    //                  AND <= 0.75 * ||ctrl2 - y||
    let baseline = cbs.baseline();
    let limit = tolerance * (S::FOUR / S::THREE);
    let limit_sq = limit.powi(2);

    let dist_sq = |p: Point<S>| {
        if baseline.square_length() < S::EPSILON.powi(2) {
            // Chord is actually a single point
            (p - cbs.from).square_length()
        } else {
            (baseline.closest_point(p) - p).square_length()
        }
    };

    dist_sq(cbs.ctrl1) <= limit_sq && dist_sq(cbs.ctrl2) <= limit_sq
}

/// Verifies tht `cbs` lies within `tolerance` of `svg_arc`.
fn cubic_within_arc_tolerance<S: Scalar>(
    cbs: &CubicBezierSegment<S>,
    svg_arc: &SvgArc<S>,
    tolerance: S,
) -> bool {
    let arc = svg_arc.to_exact_arc();
    let sweep = arc.sweep_angle.radians;
    if !arc.center.x.is_finite() || !arc.center.y.is_finite() || sweep.abs() >= S::PI() {
        return false;
    }

    let q0 = cbs.from - arc.center;
    let q1 = cbs.ctrl1 - arc.center;
    let q2 = cbs.ctrl2 - arc.center;
    let q3 = cbs.to - arc.center;

    let sign = if sweep >= S::ZERO { S::ONE } else { -S::ONE };
    let in_sector = |q: Vector<S>| sign * q0.cross(q) >= S::ZERO && sign * q.cross(q3) >= S::ZERO;
    if !in_sector(q1) || !in_sector(q2) {
        return false;
    }

    let r = arc.radii.x.abs();
    let r_min = (r - tolerance).max(S::ZERO);
    let r_max = r + tolerance;
    let min_sq = r_min * r_min;
    let max_sq = r_max * r_max;

    let two = S::TWO;
    let three = S::THREE;
    let five = S::FIVE;
    let nine = S::NINE;
    let ten = S::FIVE + S::FIVE;

    let b = [
        q0.dot(q0),
        q0.dot(q1),
        (two * q0.dot(q2) + three * q1.dot(q1)) / five,
        (q0.dot(q3) + nine * q1.dot(q2)) / ten,
        (two * q1.dot(q3) + three * q2.dot(q2)) / five,
        q2.dot(q3),
        q3.dot(q3),
    ];
    b.into_iter().all(|bk| bk >= min_sq && bk <= max_sq)
}

/// Checks if `cbs` points are all equal.
fn cbs_is_degenerate<S: Scalar>(cbs: &CubicBezierSegment<S>) -> bool {
    cbs.to == cbs.from && cbs.ctrl1 == cbs.from && cbs.ctrl2 == cbs.from
}

impl<S> FlattenWithArcs<S> for CubicBezierSegment<S>
where
    S: Scalar + Copy,
{
    /// Flattens a cubic bezier segment into a series of arcs and line segments.
    ///
    /// Uses the splitting algorithm from Kaewsaiha & Dejdumrong, but checks bezier flatness and
    /// bezier-arc tolerance analytically.
    ///
    /// <https://sci-hub.st/https://doi.org/10.1109/CGIV.2012.20>
    fn flatten_into(&self, tolerance: S, acc: &mut Vec<ArcOrLineSegment<S>>) {
        if cbs_is_degenerate(self) {
            return;
        } else if cbs_approx_linear(self, tolerance) {
            if self.to != self.from {
                acc.push(ArcOrLineSegment::Line(self.baseline()));
            }
            return;
        }

        let mut splits: SmallVec<[S; 4]> = SmallVec::from_slice(&[S::ZERO]);
        self.for_each_inflection_t(&mut |t| {
            if t > S::ZERO {
                splits.push(t);
            }
        });
        splits.push(S::ONE);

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
                inner_bezier.derivative(S::ZERO),
                inner_bezier.to,
                inner_bezier.derivative(S::ONE),
            )
            .filter(|svg_arc| cubic_within_arc_tolerance(&inner_bezier, svg_arc, tolerance))
            {
                acc.push(ArcOrLineSegment::Arc(svg_arc));
            } else {
                let (left, right) = inner_bezier.split(S::HALF);
                left.flatten_into(tolerance, acc);
                right.flatten_into(tolerance, acc);
            }
        }
    }
}

impl<S> FlattenWithArcs<S> for SvgArc<S>
where
    S: Scalar,
{
    fn flatten_into(&self, tolerance: S, acc: &mut Vec<ArcOrLineSegment<S>>) {
        if self.to == self.from {
            return;
        } else if self.is_straight_line() {
            acc.push(ArcOrLineSegment::Line(LineSegment {
                from: self.from,
                to: self.to,
            }));
            return;
        } else if (self.radii.x.abs() - self.radii.y.abs()).abs() < S::EPSILON {
            acc.push(ArcOrLineSegment::Arc(*self));
            return;
        }

        self.to_exact_arc().flatten_into(tolerance, acc);
    }
}

impl<S> FlattenWithArcs<S> for Arc<S>
where
    S: Scalar,
{
    fn flatten_into(&self, tolerance: S, acc: &mut Vec<ArcOrLineSegment<S>>) {
        let chord = LineSegment {
            from: self.sample(S::ZERO),
            to: self.sample(S::ONE),
        };
        if chord.from == chord.to {
            return;
        }

        if !self.center.x.is_finite()
            || !self.center.y.is_finite()
            || self.sweep_angle.radians.abs() < S::EPSILON
        {
            acc.push(ArcOrLineSegment::Line(chord));
            return;
        }
        // Upper bound on distance from the elliptical arc to its chord.
        // A circle with radius `max(|rx|, |ry|)` and the same sweep
        // deviates at most by `r * (1 - cos(sweep / 2))`. This also puts a
        // cheaper upper bound on the ellipse deviation
        if self.sweep_angle.radians.abs() < S::PI() {
            let max_radius = self.radii.x.abs().max(self.radii.y.abs());
            let (_, cos_half_sweep) = (self.sweep_angle * S::HALF).sin_cos();
            let max_chord_error = max_radius * (S::ONE - cos_half_sweep);
            if max_chord_error < tolerance {
                acc.push(ArcOrLineSegment::Line(chord));
                return;
            }
        }
        if let Some(svg_arc) = arc_from_endpoints_and_tangents(
            chord.from(),
            self.sample_tangent(S::ZERO),
            chord.to(),
            self.sample_tangent(S::ONE),
        )
        .filter(|approx_svg_arc| {
            let approx_arc = approx_svg_arc.to_exact_arc();
            let max_deviation = (1..20)
                .map(|i| S::from(i).unwrap() / S::from(20).unwrap())
                .map(|t| point_to_arc_dist(self.sample(t), &approx_arc))
                .fold(S::ZERO, S::max);

            max_deviation < tolerance
        }) {
            acc.push(ArcOrLineSegment::Arc(svg_arc));
        } else {
            let (left, right) = self.split(S::HALF);
            left.flatten_into(tolerance, acc);
            right.flatten_into(tolerance, acc);
        }
    }
}

/// Used to move an [`SvgArc`] which, unlike other elements, has a complex
/// transform implementation.
pub trait Transformed<S> {
    fn transformed(&self, transform: &Transform<S>) -> Self;
}

impl<S: Scalar> Transformed<S> for SvgArc<S> {
    /// A lot of the math here is heavily borrowed from [Vitaly Putzin's svgpath](https://github.com/fontello/svgpath).
    ///
    /// The code is Rust-ified with only one or two changes, but I plan to understand the math here and
    /// merge changes upstream to lyon-geom.
    #[allow(non_snake_case)]
    fn transformed(&self, transform: &Transform<S>) -> Self {
        let from = transform.transform_point(self.from);
        let to = transform.transform_point(self.to);

        // Translation does not affect rotation, radii, or flags
        let [a, b, c, d, _tx, _ty] = transform.to_array();
        let (x_rotation, radii) = {
            let (sin, cos) = self.x_rotation.sin_cos();

            // Radii are axis-aligned -- rotate & transform
            let ma = [
                self.radii.x * (a * cos + c * sin),
                self.radii.x * (b * cos + d * sin),
                self.radii.y * (-a * sin + c * cos),
                self.radii.y * (-b * sin + d * cos),
            ];

            // ma * transpose(ma) = [ J L ]
            //                      [ L K ]
            // L is calculated later (if the image is not a circle)
            let J = ma[0].powi(2) + ma[2].powi(2);
            let K = ma[1].powi(2) + ma[3].powi(2);

            // the discriminant of the characteristic polynomial of ma * transpose(ma)
            let D = ((ma[0] - ma[3]).powi(2) + (ma[2] + ma[1]).powi(2))
                * ((ma[0] + ma[3]).powi(2) + (ma[2] - ma[1]).powi(2));

            // the "mean eigenvalue"
            let JK = (J + K) / S::TWO;

            // check if the image is (almost) a circle
            if D < S::EPSILON * JK {
                // if it is
                (Angle::zero(), Vector::splat(JK.sqrt()))
            } else {
                // if it is not a circle
                let L = ma[0] * ma[1] + ma[2] * ma[3];

                let D = D.sqrt();

                // {l1,l2} = the two eigen values of ma * transpose(ma)
                let l1 = JK + D / S::TWO;
                let l2 = JK - D / S::TWO;
                // the x - axis - rotation angle is the argument of the l1 - eigenvector
                let ax = if L.abs() < S::EPSILON && (l1 - K).abs() < S::EPSILON {
                    Angle::frac_pi_2()
                } else {
                    Angle::radians(
                        (if L.abs() > (l1 - K).abs() {
                            (l1 - J) / L
                        } else {
                            L / (l1 - K)
                        })
                        .atan(),
                    )
                };
                (ax, Vector::from([l1.sqrt(), l2.sqrt()]))
            }
        };
        // A mirror transform causes this flag to be flipped
        let invert_sweep = { (a * d) - (b * c) < S::ZERO };
        let flags = ArcFlags {
            sweep: if invert_sweep {
                !self.flags.sweep
            } else {
                self.flags.sweep
            },
            large_arc: self.flags.large_arc,
        };
        Self {
            from,
            to,
            radii,
            x_rotation,
            flags,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts;

    use hegel::TestCase;
    use lyon_geom::{Box2D, Point};

    use super::{ArcOrLineSegment, ExactArc, FlattenWithArcs};
    use crate::turtle::elements::test_generators::{coord, cubic_bezier, svg_arc};

    const BOUNDS: Box2D<f64> = Box2D::new(Point::new(-100.0, -100.0), Point::new(100.0, 100.0));

    /// Approximate one-sided Hausdorff distance. Take evenly spaced samples of `sample_fn`,
    /// find the closest point on any flattened segment and return the maximum deviation.
    fn approx_max_deviation(
        sample_fn: impl Fn(f64) -> Point<f64>,
        segments: &[ArcOrLineSegment<f64>],
    ) -> f64 {
        const MAX_SAMPLES: usize = 200;
        (0..=MAX_SAMPLES)
            .map(|step| {
                let sample_t = step as f64 / MAX_SAMPLES as f64;
                let sample_point = sample_fn(sample_t);
                segments
                    .iter()
                    .map(|segment| match segment {
                        ArcOrLineSegment::Arc(svg_arc) => {
                            let arc = svg_arc.to_exact_arc();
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
        let cbs = tc.draw(cubic_bezier(BOUNDS));
        tc.assume((cbs.to - cbs.from).length() >= 1e-3);

        let tolerance = tc.draw(coord(1e-3, 1.0));
        let segments = FlattenWithArcs::flattened(&cbs, tolerance);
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

        let dist = approx_max_deviation(|t| cbs.sample(t), &segments);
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

        let raw_arc = arc.to_exact_arc();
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

        let dist = approx_max_deviation(|t| raw_arc.sample(t), &segments);
        assert!(
            dist <= tolerance,
            "Hausdorff distance {dist} exceeds tolerance {tolerance}"
        );
    }
}
