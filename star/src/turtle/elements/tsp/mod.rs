mod crossings;
mod index;
mod local_search;
mod moves;
mod stroke_types;
mod tour;

use self::{
    index::{IndexedVec, StrokeIndex},
    stroke_types::{StrokeKNearestNeighbors, StrokePointData},
    tour::Tour,
};
use crate::{
    geom::primitives::{Point, point},
    turtle::Stroke,
};

/// Reorders strokes to minimize the travel time between them.
///
/// <https://github.com/sameer/raster2svg>
/// <https://www.mdpi.com/2076-3417/9/19/3985/pdf>
/// <https://tsp-basics.blogspot.com/2017/03/using-dont-look-bits-dlb-2-opt.html>
pub fn minimize_travel_time(strokes: Vec<Stroke>, origin: [Option<f64>; 2]) -> Vec<Stroke> {
    let [first, _second, ..] = strokes.as_slice() else {
        return strokes;
    };

    let origin = origin[0]
        .zip(origin[1])
        .map_or(first.start_point(), |(x, y)| point(x, y));

    let stroke_points: IndexedVec<StrokeIndex, (Point, Point)> = strokes
        .iter()
        .map(|s| (s.start_point(), s.end_point()))
        .collect();
    let point_tree = StrokePointData::new_tree(&stroke_points);

    let mut tour = Tour::new_greedy_nearest_neighbor(&stroke_points, &point_tree, origin);
    let candidate_neighbors =
        StrokeKNearestNeighbors::k_nearest_neighbors(&stroke_points, &point_tree);
    drop(point_tree);

    while tour.local_improvement(&candidate_neighbors, origin) | (tour.remove_crossings() != 0) {}

    tour.into_strokes(strokes)
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};

    use super::minimize_travel_time;
    use crate::{
        geom::primitives::{Box2D, Point},
        turtle::elements::{
            DrawCommand, Stroke,
            test_generators::{coord, line_segment},
        },
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-100.0, -100.0), Point::new(100.0, 100.0));

    /// Canonicalizes a stroke's unordered endpoint pair as bit patterns so reversals compare equal.
    fn canonical_endpoints(stroke: &Stroke) -> ([u64; 2], [u64; 2]) {
        let key = |p: Point| {
            let norm = |v: f64| {
                if v == 0.0 {
                    0.0_f64.to_bits()
                } else {
                    v.to_bits()
                }
            };
            [norm(p.x), norm(p.y)]
        };
        let start = key(stroke.start_point());
        let end = key(stroke.end_point());
        if start <= end {
            (start, end)
        } else {
            (end, start)
        }
    }

    #[hegel::test]
    fn minimize_travel_time_preserves_strokes_as_permutation(tc: TestCase) {
        let count = tc.draw(gs::integers::<usize>().min_value(0).max_value(16));
        let mut strokes = Vec::with_capacity(count);
        for _ in 0..count {
            let segment = tc.draw(line_segment(BOUNDS));
            strokes.push(Stroke::new(
                segment.from,
                vec![DrawCommand::LineTo(segment)],
                None,
            ));
        }

        let origin = if tc.draw(gs::booleans()) {
            [
                Some(tc.draw(coord(-100.0, 100.0))),
                Some(tc.draw(coord(-100.0, 100.0))),
            ]
        } else {
            [None, None]
        };

        let mut expected: Vec<_> = strokes.iter().map(canonical_endpoints).collect();
        expected.sort_unstable();

        let optimized = minimize_travel_time(strokes, origin);
        assert_eq!(optimized.len(), expected.len());

        let mut actual: Vec<_> = optimized.iter().map(canonical_endpoints).collect();
        actual.sort_unstable();
        assert_eq!(
            actual, expected,
            "minimize_travel_time must preserve the exact multiset of strokes (modulo reversal)"
        );
    }
}
