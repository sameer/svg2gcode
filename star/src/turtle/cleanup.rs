use lyon_geom::{LineSegment, Point};

use super::{
    Turtle,
    elements::{DrawCommand, ExactArc, Shape, Stroke},
};

/// Wrapper turtle that cleans up strokes (in millimeters) before passing them on.
///
/// - Drops strokes smaller than [`crate::lower::ConversionConfig::min_shape_size`], e.g. dithering specks.
/// - Simplifies strokes to within [`crate::lower::ConversionConfig::simplify`], removing detail finer than the pen.
#[derive(Debug)]
pub struct CleanupTurtle<T: Turtle> {
    inner: T,
    min_shape_size: Option<f64>,
    simplify: Option<f64>,
}

impl<T: Turtle> CleanupTurtle<T> {
    pub fn new(inner: T, min_shape_size: Option<f64>, simplify: Option<f64>) -> Self {
        Self {
            inner,
            min_shape_size: min_shape_size.filter(|v| *v > 0.),
            simplify: simplify.filter(|v| *v > 0.),
        }
    }

    pub fn into_inner(self) -> T {
        self.inner
    }
}

impl<T: Turtle> Turtle for CleanupTurtle<T> {
    fn begin(&mut self) {
        self.inner.begin();
    }

    fn end(&mut self) {
        self.inner.end();
    }

    #[cfg(feature = "image")]
    fn image(&mut self, image: super::elements::RasterImage) {
        self.inner.image(image);
    }

    fn fill(&mut self, shape: Shape) {
        self.inner.fill(shape);
    }

    fn stroke(&mut self, stroke: Stroke) {
        if let Some(min_size) = self.min_shape_size {
            let bbox = stroke.bounding_box();
            if bbox.width().max(bbox.height()) < min_size {
                return;
            }
        }
        match self.simplify {
            Some(epsilon) => self.inner.stroke(simplify_stroke(&stroke, epsilon)),
            None => self.inner.stroke(stroke),
        }
    }
}

/// Flattens `stroke` into a polyline and simplifies it with the Douglas–Peucker algorithm,
/// so every original point stays within `epsilon` of the result.
pub fn simplify_stroke(stroke: &Stroke, epsilon: f64) -> Stroke {
    // Flatten finely enough that flattening error is small next to the simplification error.
    let flatten_tolerance = epsilon / 10.;
    let mut points = vec![stroke.start_point()];
    let mut push = |segment: &LineSegment<f64>| points.push(segment.to);
    for command in stroke.commands() {
        match command {
            DrawCommand::LineTo(line) => push(line),
            DrawCommand::Arc(arc) => arc
                .to_exact_arc()
                .for_each_flattened(flatten_tolerance, &mut push),
            DrawCommand::CubicBezier(cbs) => cbs.for_each_flattened(flatten_tolerance, &mut push),
            DrawCommand::QuadraticBezier(qbs) => {
                qbs.for_each_flattened(flatten_tolerance, &mut push);
            }
        }
    }

    let simplified = if stroke.is_closed() && points.len() > 3 {
        // Douglas–Peucker needs distinct endpoints, so split the loop at the point farthest from the start.
        let start = points[0];
        let farthest = (1..points.len() - 1)
            .max_by(|&a, &b| {
                (points[a] - start)
                    .square_length()
                    .total_cmp(&(points[b] - start).square_length())
            })
            .unwrap();
        let mut first = douglas_peucker(&points[..=farthest], epsilon);
        let second = douglas_peucker(&points[farthest..], epsilon);
        first.extend_from_slice(&second[1..]);
        first
    } else {
        douglas_peucker(&points, epsilon)
    };

    let commands = simplified
        .windows(2)
        .map(|pair| {
            DrawCommand::LineTo(LineSegment {
                from: pair[0],
                to: pair[1],
            })
        })
        .collect();
    Stroke::new(
        simplified[0],
        commands,
        stroke.comment().map(ToOwned::to_owned),
    )
}

/// Keeps the endpoints and recursively keeps the point farthest from the chord while it is over `epsilon` away.
fn douglas_peucker(points: &[Point<f64>], epsilon: f64) -> Vec<Point<f64>> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    let mut ranges = vec![(0, points.len() - 1)];
    while let Some((first, last)) = ranges.pop() {
        let chord = LineSegment {
            from: points[first],
            to: points[last],
        };
        let (index, distance) = (first + 1..last)
            .map(|i| (i, chord.distance_to_point(points[i])))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap_or((first, 0.));
        if distance > epsilon {
            keep[index] = true;
            ranges.push((first, index));
            ranges.push((index, last));
        }
    }
    points
        .iter()
        .zip(keep)
        .filter_map(|(point, keep)| keep.then_some(*point))
        .collect()
}

#[cfg(test)]
mod tests {
    use lyon_geom::{CubicBezierSegment, point};

    use super::*;

    fn polyline(points: &[(f64, f64)]) -> Stroke {
        let points: Vec<_> = points.iter().map(|&(x, y)| point(x, y)).collect();
        Stroke::new(
            points[0],
            points
                .windows(2)
                .map(|p| {
                    DrawCommand::LineTo(LineSegment {
                        from: p[0],
                        to: p[1],
                    })
                })
                .collect(),
            None,
        )
    }

    fn vertices(stroke: &Stroke) -> Vec<(f64, f64)> {
        std::iter::once(stroke.start_point())
            .chain(stroke.commands().iter().map(DrawCommand::end_point))
            .map(|p| (p.x, p.y))
            .collect()
    }

    #[test]
    fn wobble_below_epsilon_is_removed_and_corners_kept() {
        // A wobbly line along the bottom, then a sharp corner up.
        let stroke = polyline(&[
            (0., 0.),
            (1., 0.05),
            (2., -0.05),
            (3., 0.05),
            (4., 0.),
            (4., 4.),
        ]);
        assert_eq!(
            vertices(&simplify_stroke(&stroke, 0.1)),
            vec![(0., 0.), (4., 0.), (4., 4.)]
        );
        // Small epsilon keeps the wobble.
        assert_eq!(vertices(&simplify_stroke(&stroke, 0.01)).len(), 6);
    }

    #[test]
    fn closed_square_stays_closed() {
        let stroke = polyline(&[
            (0., 0.),
            (5., 0.02),
            (10., 0.),
            (10., 10.),
            (0., 10.),
            (0., 0.),
        ]);
        let simplified = simplify_stroke(&stroke, 0.1);
        assert!(simplified.is_closed());
        assert_eq!(
            vertices(&simplified),
            vec![(0., 0.), (10., 0.), (10., 10.), (0., 10.), (0., 0.)]
        );
    }

    #[test]
    fn curves_stay_within_epsilon() {
        let curve = CubicBezierSegment {
            from: point(0., 0.),
            ctrl1: point(0., 10.),
            ctrl2: point(10., 10.),
            to: point(10., 0.),
        };
        let stroke = Stroke::new(curve.from, vec![DrawCommand::CubicBezier(curve)], None);
        let epsilon = 0.2;
        let simplified = simplify_stroke(&stroke, epsilon);
        assert!(simplified.commands().len() > 2);
        for i in 0..=100 {
            let p = curve.sample(f64::from(i) / 100.);
            let distance = simplified
                .commands()
                .iter()
                .map(|c| match c {
                    DrawCommand::LineTo(line) => line.distance_to_point(p),
                    _ => unreachable!(),
                })
                .fold(f64::INFINITY, f64::min);
            assert!(distance <= epsilon * 1.1 + 1e-9, "{p:?} is {distance} away");
        }
    }

    #[derive(Debug, Default)]
    struct Collect(Vec<Stroke>);
    impl Turtle for Collect {
        fn begin(&mut self) {}
        fn end(&mut self) {}
        fn fill(&mut self, _shape: Shape) {}
        fn stroke(&mut self, stroke: Stroke) {
            self.0.push(stroke);
        }
        #[cfg(feature = "image")]
        fn image(&mut self, _image: crate::turtle::elements::RasterImage) {}
    }

    #[test]
    fn small_strokes_are_dropped_by_width_or_height() {
        let mut turtle = CleanupTurtle::new(Collect::default(), Some(2.), None);
        turtle.stroke(polyline(&[(0., 0.), (1., 1.)])); // 1 x 1: dropped
        turtle.stroke(polyline(&[(0., 0.), (3., 0.5)])); // 3 wide: kept
        turtle.stroke(polyline(&[(0., 0.), (0.1, 2.5)])); // 2.5 tall: kept
        assert_eq!(turtle.into_inner().0.len(), 2);
    }
}
