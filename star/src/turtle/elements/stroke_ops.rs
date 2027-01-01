//! Stroke cleanup and ordering helpers used by the lower pipeline.

use std::collections::{HashMap, VecDeque};

use super::{DrawCommand, Stroke};
use crate::geom::primitives::{Point, Vector};
use rustc_hash::FxHashSet;

/// Angular tolerance for collapsing collinear runs, as |sin(angle)|.
///
/// Deliberately independent of the drawing scale: unlike the coincidence
/// tolerance it bounds an angle, not a length, and a wide tolerance would
/// flatten visible kinks in large prints.
const COLLINEAR_EPSILON: f64 = 1e-5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PointKey(i64, i64);

/// Distance under which two endpoints count as the same point.
///
/// The tolerance is supplied by the caller in the same (scaled) units as the
/// stroke coordinates, so that "coincident" means the same thing in the
/// artwork at every plot scale.
fn point_key(point: Point, epsilon: f64) -> PointKey {
    PointKey(
        (point.x / epsilon).round() as i64,
        (point.y / epsilon).round() as i64,
    )
}

fn same_point(a: Point, b: Point, epsilon: f64) -> bool {
    (a - b).square_length() <= epsilon * epsilon
}

fn direction_at_start(stroke: &Stroke) -> Option<Vector> {
    stroke
        .commands()
        .first()
        .map(|command| command.end_point() - command.start_point())
}

fn direction_at_end(stroke: &Stroke) -> Option<Vector> {
    stroke
        .commands()
        .last()
        .map(|command| command.end_point() - command.start_point())
}

fn direction_score(incoming: Option<Vector>, outgoing: Option<Vector>) -> f64 {
    match (incoming, outgoing) {
        (Some(incoming), Some(outgoing)) => incoming.normalize().dot(outgoing.normalize()),
        _ => 0.,
    }
}

/// Removes zero-length lines and joins collinear runs inside one stroke.
/// Besides making the G-code smaller this avoids dot-like `G1` commands after
/// rounding and turns exported segment soup into real polylines.
///
/// `epsilon` is the coincidence tolerance in the stroke coordinate space;
/// segments shorter than it are treated as dots, and a joint only counts as
/// continuous when both sides clear it.
fn normalize_commands(commands: &mut Vec<DrawCommand>, epsilon: f64) {
    let mut normalized: Vec<DrawCommand> = Vec::with_capacity(commands.len());
    for command in commands.drain(..) {
        match command {
            DrawCommand::LineTo(seg) if same_point(seg.from, seg.to, epsilon) => {}
            DrawCommand::LineTo(seg) => {
                if let Some(DrawCommand::LineTo(previous)) = normalized.last_mut()
                    && same_point(previous.to, seg.from, epsilon)
                {
                    let before = previous.to - previous.from;
                    let after = seg.to - seg.from;
                    let before_len = before.length();
                    let after_len = after.length();
                    if before_len > epsilon
                        && after_len > epsilon
                        && before.dot(after) > 0.0
                        && before.cross(after).abs() <= COLLINEAR_EPSILON * before_len * after_len
                    {
                        previous.to = seg.to;
                        continue;
                    }
                }
                normalized.push(DrawCommand::LineTo(seg));
            }
            other => normalized.push(other),
        }
    }
    *commands = normalized;
}

/// Joins only strokes that are already adjacent in the final draw order.
///
/// Unlike [`stitch_strokes`] this never searches globally and therefore cannot
/// undo travel optimization. It is the last geometry pass before emission.
///
/// `epsilon` is the coincidence tolerance in stroke coordinates. Larger
/// pen-down hops are handled earlier, by
/// [`crate::turtle::elements::bridge_pen_down_gaps`], which can check that
/// they land on existing ink.
pub fn merge_connected_strokes(strokes: Vec<Stroke>, epsilon: f64) -> Vec<Stroke> {
    let mut merged: Vec<Stroke> = Vec::with_capacity(strokes.len());
    for stroke in strokes {
        if let Some(previous) = merged.last_mut()
            && same_point(previous.end_point(), stroke.start_point(), epsilon)
        {
            previous.commands.extend(stroke.into_commands());
            normalize_commands(&mut previous.commands, epsilon);
        } else {
            merged.push(stroke);
        }
    }
    merged
}

/// Joins strokes whose endpoints meet, preferring the continuation with the
/// smallest change in direction. This is intended for exported line meshes,
/// where every edge is often emitted as its own SVG path.
///
/// `epsilon` is the coincidence tolerance in the same units as the stroke
/// coordinates. The caller derives it from the artwork, so that a hairline
/// export gap that is invisible on the finished plot also counts as
/// coincident — and does not force a pen lift.
pub fn stitch_strokes(strokes: Vec<Stroke>, epsilon: f64) -> Vec<Stroke> {
    if strokes.len() <= 1 {
        return strokes;
    }

    let mut endpoint_map: HashMap<PointKey, Vec<usize>> = HashMap::new();
    let mut remaining: Vec<Option<Stroke>> = strokes.into_iter().map(Some).collect();
    for (index, stroke) in remaining.iter().enumerate() {
        let stroke = stroke.as_ref().unwrap();
        endpoint_map
            .entry(point_key(stroke.start_point(), epsilon))
            .or_default()
            .push(index);
        endpoint_map
            .entry(point_key(stroke.end_point(), epsilon))
            .or_default()
            .push(index);
    }

    fn take_continuation(
        remaining: &mut [Option<Stroke>],
        endpoint_map: &HashMap<PointKey, Vec<usize>>,
        endpoint: Point,
        incoming: Option<Vector>,
        prepend: bool,
        epsilon: f64,
    ) -> Option<Stroke> {
        let key = point_key(endpoint, epsilon);
        // Quantizing independently can put two coincident points on opposite
        // sides of a cell boundary. Search the neighboring cells as well and
        // let `same_point` make the actual epsilon decision.
        let candidates = (-1..=1).flat_map(|dx| {
            (-1..=1).filter_map(move |dy| endpoint_map.get(&PointKey(key.0 + dx, key.1 + dy)))
        });
        let (index, reverse, _) = candidates
            .flatten()
            .filter_map(|&index| {
                let stroke = remaining.get(index)?.as_ref()?;
                let reverse = if prepend {
                    if same_point(stroke.end_point(), endpoint, epsilon) {
                        false
                    } else if same_point(stroke.start_point(), endpoint, epsilon) {
                        true
                    } else {
                        return None;
                    }
                } else if same_point(stroke.start_point(), endpoint, epsilon) {
                    false
                } else if same_point(stroke.end_point(), endpoint, epsilon) {
                    true
                } else {
                    return None;
                };
                let outgoing = match (prepend, reverse) {
                    (false, false) => direction_at_start(stroke),
                    (false, true) => direction_at_end(stroke).map(|direction| -direction),
                    (true, false) => direction_at_end(stroke),
                    (true, true) => direction_at_start(stroke).map(|direction| -direction),
                };
                Some((index, reverse, direction_score(incoming, outgoing)))
            })
            .max_by(|a, b| {
                a.2.partial_cmp(&b.2)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.0.cmp(&b.0))
            })?;

        let mut stroke = remaining.get_mut(index)?.take()?;
        if reverse {
            stroke.reverse();
        }
        Some(stroke)
    }

    let mut stitched = Vec::new();
    for seed_index in 0..remaining.len() {
        let Some(seed) = remaining.get_mut(seed_index).and_then(Option::take) else {
            continue;
        };
        let mut chain = VecDeque::from([seed]);

        loop {
            let mut extended = false;

            let end = chain.back().unwrap().end_point();
            let incoming = direction_at_end(chain.back().unwrap());
            if let Some(next) =
                take_continuation(&mut remaining, &endpoint_map, end, incoming, false, epsilon)
            {
                chain.push_back(next);
                extended = true;
            }

            let start = chain.front().unwrap().start_point();
            let outgoing = direction_at_start(chain.front().unwrap());
            if let Some(previous) = take_continuation(
                &mut remaining,
                &endpoint_map,
                start,
                outgoing,
                true,
                epsilon,
            ) {
                chain.push_front(previous);
                extended = true;
            }

            if !extended {
                break;
            }
        }

        let first = chain.pop_front().unwrap();
        let start_point = first.start_point();
        let comment = first.comment().map(str::to_owned);
        let mut commands: Vec<DrawCommand> = first.into_commands();
        for segment in chain {
            commands.extend(segment.into_commands());
        }
        normalize_commands(&mut commands, epsilon);
        stitched.push(Stroke::new(start_point, commands, comment));
    }

    stitched
}

/// Removes strokes that duplicate an earlier stroke's geometry.
///
/// SVG generators (e.g. CAD/blender exports) frequently emit the same shape
/// many times at the exact same position. Drawing a shape more than once
/// doesn't darken a pen line, so by default only the first copy is kept.
///
/// Two strokes count as duplicates when their commands (ignoring comments)
/// match within a small epsilon, in either direction. Intentional multi-pass
/// drawing can be requested explicitly by repeating strokes upstream.
pub fn dedupe_strokes(strokes: Vec<Stroke>) -> Vec<Stroke> {
    dedupe_by_key(strokes, stroke_geometry_key)
}

fn dedupe_by_key(strokes: Vec<Stroke>, key: fn(&Stroke) -> Option<Vec<i64>>) -> Vec<Stroke> {
    let mut seen: FxHashSet<Vec<i64>> = FxHashSet::default();
    let mut result = Vec::with_capacity(strokes.len());
    for stroke in strokes {
        match key(&stroke) {
            Some(key) => {
                if seen.insert(key) {
                    result.push(stroke);
                }
            }
            None => result.push(stroke),
        }
    }
    result
}

/// Geometry quantization step for duplicate detection, in the input units.
const DEDUPE_EPSILON: f64 = 1e-3;

fn quantize(v: f64) -> i64 {
    (v / DEDUPE_EPSILON).round() as i64
}

/// A geometry-only fingerprint of a stroke, normalized so that a stroke and its
/// reversal produce the same key. Comments are ignored so that repeated
/// elements (with different generated comments) still dedupe.
fn stroke_geometry_key(stroke: &Stroke) -> Option<Vec<i64>> {
    if stroke.commands().is_empty() {
        // No drawable geometry: never deduplicate.
        return None;
    }
    let mut key = Vec::new();
    let first = stroke.start_point();
    let mut first_from = Some((quantize(first.x), quantize(first.y)));
    let mut last_to = first_from;
    for command in stroke.commands() {
        let (from, to) = (command.start_point(), command.end_point());
        let discriminant = match command {
            DrawCommand::LineTo(_) => 0,
            DrawCommand::Arc(_) => 1,
            DrawCommand::CubicBezier(_) => 2,
            DrawCommand::QuadraticBezier(_) => 3,
        };
        key.push(discriminant);
        if first_from.is_none() {
            first_from = Some((quantize(from.x), quantize(from.y)));
        }
        key.extend([quantize(from.x), quantize(from.y)]);
        key.extend([quantize(to.x), quantize(to.y)]);
        last_to = Some((quantize(to.x), quantize(to.y)));
        match command {
            DrawCommand::Arc(svg_arc) => {
                key.extend([
                    quantize(svg_arc.radii.x),
                    quantize(svg_arc.radii.y),
                    quantize(svg_arc.x_rotation.to_degrees()),
                    i64::from(svg_arc.flags.large_arc),
                    i64::from(svg_arc.flags.sweep),
                ]);
            }
            DrawCommand::CubicBezier(cbs) => {
                key.extend([
                    quantize(cbs.ctrl1.x),
                    quantize(cbs.ctrl1.y),
                    quantize(cbs.ctrl2.x),
                    quantize(cbs.ctrl2.y),
                ]);
            }
            DrawCommand::QuadraticBezier(qbs) => {
                key.extend([quantize(qbs.ctrl.x), quantize(qbs.ctrl.y)]);
            }
            DrawCommand::LineTo(_) => {}
        }
    }
    let (Some(start), Some(end)) = (first_from, last_to) else {
        return None;
    };
    if end < start {
        // Normalize direction: reverse the key so A→B and B→A collide.
        key.reverse();
    }
    Some(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{curves::LineSegment, primitives::point};

    /// Test geometry uses whole-number coordinates, so a tight tolerance
    /// keeps exact arithmetic exact.
    const EPSILON: f64 = 1e-6;

    fn line(from: (f64, f64), to: (f64, f64)) -> Stroke {
        Stroke::new(
            point(from.0, from.1),
            vec![DrawCommand::LineTo(LineSegment {
                from: point(from.0, from.1),
                to: point(to.0, to.1),
            })],
            None,
        )
    }

    #[test]
    fn stitch_extends_chains_in_both_directions() {
        let stitched = stitch_strokes(
            vec![
                line((10., 0.), (20., 0.)),
                line((0., 0.), (10., 0.)),
                line((20., 0.), (30., 0.)),
            ],
            EPSILON,
        );

        assert_eq!(stitched.len(), 1);
        assert_eq!(stitched.first().unwrap().start_point(), point(0., 0.));
        assert_eq!(stitched.first().unwrap().end_point(), point(30., 0.));
    }

    #[test]
    fn stitch_tolerance_decides_whether_endpoints_meet() {
        let gapped = vec![line((0., 0.), (10., 0.)), line((10.0002, 0.), (20., 0.))];

        let stitched = stitch_strokes(gapped.clone(), 1e-3);
        assert_eq!(stitched.len(), 1);

        let unstitched = stitch_strokes(gapped, 1e-5);
        assert_eq!(unstitched.len(), 2);
    }

    #[test]
    fn stitch_prefers_the_smoothest_continuation() {
        let stitched = stitch_strokes(
            vec![
                line((0., 0.), (10., 0.)),
                line((10., 0.), (10., 10.)),
                line((10., 0.), (20., 0.)),
            ],
            EPSILON,
        );

        assert_eq!(stitched.len(), 2);
        assert!(
            stitched
                .iter()
                .any(|stroke| stroke.start_point() == point(0., 0.)
                    && stroke.end_point() == point(20., 0.))
        );
    }

    #[test]
    fn stitch_collapses_collinear_commands() {
        let stitched = stitch_strokes(
            vec![line((0., 0.), (10., 0.)), line((10., 0.), (20., 0.))],
            EPSILON,
        );
        assert_eq!(stitched.len(), 1);
        assert_eq!(stitched.first().unwrap().commands().len(), 1);
        assert_eq!(stitched.first().unwrap().start_point(), point(0., 0.));
        assert_eq!(stitched.first().unwrap().end_point(), point(20., 0.));
    }

    #[test]
    fn final_merge_only_joins_adjacent_strokes() {
        let merged = merge_connected_strokes(
            vec![
                line((0., 0.), (10., 0.)),
                line((10., 0.), (20., 0.)),
                line((30., 0.), (40., 0.)),
            ],
            EPSILON,
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(merged.first().unwrap().commands().len(), 1);
        assert_eq!(merged.first().unwrap().end_point(), point(20., 0.));
    }

    #[test]
    fn dedupe_removes_exact_duplicates() {
        let deduped = dedupe_strokes(vec![
            line((0., 0.), (10., 0.)),
            line((0., 0.), (10., 0.)),
            line((5., 5.), (6., 6.)),
        ]);
        assert_eq!(deduped.len(), 2);
    }

    #[test]
    fn dedupe_removes_reversed_duplicates() {
        let deduped = dedupe_strokes(vec![line((0., 0.), (10., 0.)), line((10., 0.), (0., 0.))]);
        assert_eq!(deduped.len(), 1);
    }

    #[test]
    fn dedupe_ignores_comments_but_keeps_comment_only_strokes() {
        let commented = Stroke::new(
            point(0., 0.),
            vec![DrawCommand::LineTo(LineSegment {
                from: point(0., 0.),
                to: point(10., 0.),
            })],
            Some("first".into()),
        );
        let duplicate_comment = Stroke::new(
            point(0., 0.),
            vec![DrawCommand::LineTo(LineSegment {
                from: point(0., 0.),
                to: point(10., 0.),
            })],
            Some("second".into()),
        );
        let deduped = dedupe_strokes(vec![commented, duplicate_comment]);
        assert_eq!(deduped.len(), 1);

        let comment_only = Stroke::new(point(0., 0.), vec![], Some("only".into()));
        let deduped = dedupe_strokes(vec![comment_only.clone(), comment_only]);
        assert_eq!(deduped.len(), 2);
    }
}
