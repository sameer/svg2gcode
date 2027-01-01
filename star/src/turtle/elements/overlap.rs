//! Geometric duplicate removal.
//!
//! Exact-fingerprint dedupe (see [super::tsp]) only catches re-emitted
//! geometry that is byte-identical. CAD exports additionally draw the same
//! line *approximately* many times: a SOLID hatch's boundary outline sits on
//! top of the wall line it decorates, and ArchiCAD writes identical entities
//! twice with floating-point-noise coordinates. This pass removes strokes
//! whose ink already exists: a later stroke that lies on earlier, parallel
//! geometry is dropped. A stroke that only partly overlaps is kept whole —
//! cutting out just its coincident runs would split it into fragments, and
//! every fragment boundary costs a pen lift and a travel move. Deliberately
//! offset lines survive — window and furniture frames put their profile lines
//! 2–6 mm apart, and wall faces tens of millimeters apart, all beyond the
//! configured tolerance (1 mm by default).
//!
//! Coverage is direction-aware: two lines that merely cross are not
//! duplicates, so door swings, dimension ticks and furniture edges are never
//! cut at their crossings.
//!
//! The comparison is directional in *input* order, which reflects drawing
//! priority (original linework before hatch outlines, hatches before text).
//! It runs before travel-time reordering and pass repetition, so it never
//! affects the plotted pen-up/pen-down sequence of surviving strokes.

use std::collections::HashMap;

use super::{DrawCommand, Stroke};
use crate::geom::{
    curves::LineSegment,
    flatten::Flatten,
    primitives::{Box2D, Point, Vector},
};

/// Flattening deviation for curve commands when sampling a stroke.
///
/// Well below the removal tolerance, so the polyline used for the coverage
/// test follows the drawn path.
const FLATTEN_TOLERANCE: f64 = 0.1;

/// Spatial index of geometry sampled off already-kept strokes.
#[derive(Clone, Copy)]
struct IndexedPoint {
    position: Point,
    /// Unit direction of the stroke segment this sample belongs to.
    direction: Vector,
}

/// Minimum |cos| between two directions for them to count as the same ink.
///
/// 10° leaves room for floating-point noise and for the flattened segments of
/// a gently curved duplicate, while perpendicular crossings — door swings over
/// walls, dimension ticks over frames — are never mistaken for duplicates.
const PARALLEL_COS: f64 = 0.985;

struct PointIndex {
    /// Grid edge length in user units.
    cell: f64,
    /// Cell key → indices into `points`.
    cells: HashMap<(i64, i64), Vec<u32>>,
    /// Sampled points of kept geometry (user units).
    points: Vec<IndexedPoint>,
}

impl PointIndex {
    fn new(cell: f64) -> Self {
        Self {
            cell,
            cells: HashMap::new(),
            points: Vec::new(),
        }
    }

    fn key(&self, p: Point) -> (i64, i64) {
        (
            (p.x / self.cell).floor() as i64,
            (p.y / self.cell).floor() as i64,
        )
    }

    /// Inserts every point of a resampled stroke polyline, tagging each with
    /// the direction of its segment.
    fn insert_polyline(&mut self, points: &[Point]) {
        for (i, &position) in points.iter().enumerate() {
            let direction = if let Some(&next) = points.get(i + 1) {
                unit_direction(position, next)
            } else if i > 0
                && let Some(&previous) = points.get(i - 1)
            {
                unit_direction(previous, position)
            } else {
                continue;
            };
            let Some(direction) = direction else { continue };
            let index = self.points.len() as u32;
            self.cells
                .entry(self.key(position))
                .or_default()
                .push(index);
            self.points.push(IndexedPoint {
                position,
                direction,
            });
        }
    }

    /// Whether earlier ink runs parallel to `direction` within `radius` of
    /// `p`.
    fn has_parallel_point_within(&self, p: Point, direction: Vector, radius: f64) -> bool {
        let (cx, cy) = self.key(p);
        for dx in -1..=1i64 {
            for dy in -1..=1i64 {
                if let Some(list) = self.cells.get(&(cx + dx, cy + dy)) {
                    for &i in list {
                        let Some(sample) = self.points.get(i as usize).copied() else {
                            continue;
                        };
                        if sample.direction.dot(direction).abs() < PARALLEL_COS {
                            continue;
                        }
                        if (sample.position - p).square_length() <= radius * radius {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }
}

/// Unit vector from `a` to `b`, or `None` for a degenerate segment.
fn unit_direction(a: Point, b: Point) -> Option<Vector> {
    let v = b - a;
    let len = v.length();
    (len > f64::EPSILON).then(|| v / len)
}

/// Flattens a stroke into a closed polyline without resampling.
fn flatten(stroke: &Stroke) -> Vec<Point> {
    let mut points: Vec<Point> = Vec::new();
    let mut push = |p: Point| {
        if points.last().is_none_or(|&last| last != p) {
            points.push(p);
        }
    };
    push(stroke.start_point());
    for cmd in stroke.commands() {
        match cmd {
            DrawCommand::LineTo(seg) => push(seg.to),
            DrawCommand::Arc(arc) => {
                for to in Flatten::flattened(arc, FLATTEN_TOLERANCE) {
                    push(to);
                }
            }
            DrawCommand::CubicBezier(cbs) => {
                for to in cbs.flattened(FLATTEN_TOLERANCE) {
                    push(to);
                }
            }
            DrawCommand::QuadraticBezier(qbs) => {
                for to in qbs.flattened(FLATTEN_TOLERANCE) {
                    push(to);
                }
            }
        }
    }
    points
}

/// Resamples a polyline at roughly uniform arc-length intervals of `step`.
///
/// Endpoints are kept exact. Returns the input unchanged for degenerate
/// polylines (fewer than two distinct points) or a non-positive step.
fn resample(polyline: &[Point], step: f64) -> Vec<Point> {
    let n = polyline.len();
    if n < 2 || !step.is_finite() || step <= 0.0 {
        return polyline.to_vec();
    }

    // Cumulative arc length along the polyline.
    let mut cum = Vec::with_capacity(n);
    cum.push(0.0f64);
    for [a, b] in polyline.array_windows::<2>() {
        cum.push(cum.last().copied().unwrap_or(0.0) + (*b - *a).length());
    }
    let total = cum.last().copied().unwrap_or(0.0);
    if total <= step {
        return polyline.to_vec();
    }

    let Some(&first) = polyline.first() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity((total / step) as usize + 2);
    out.push(first);
    let mut target = step;
    let mut i = 1usize;
    while target < total - 1e-9 {
        while cum.get(i).copied().unwrap_or(total) < target && i + 1 < n {
            i += 1;
        }
        let Some((Some(&seg_start), Some(&seg_end))) = i
            .checked_sub(1)
            .map(|prev| (polyline.get(prev), polyline.get(i)))
        else {
            break;
        };
        let cum_prev = cum.get(i.wrapping_sub(1)).copied().unwrap_or(0.0);
        let cum_i = cum.get(i).copied().unwrap_or(total);
        let seg_len = cum_i - cum_prev;
        let t = if seg_len > f64::EPSILON {
            (target - cum_prev) / seg_len
        } else {
            0.0
        };
        out.push(seg_start + (seg_end - seg_start) * t);
        target += step;
    }

    // Keep the true endpoint exact (the last resampled point is short of it).
    let last = out.last().copied().unwrap_or(first);
    if let Some(&last_input) = polyline.last()
        && (last_input - last).length() > f64::EPSILON
    {
        out.push(last_input);
    }
    out
}

/// Removes strokes that duplicate geometry drawn earlier in the list.
///
/// `tolerance` is a distance in user units (see [crate::lower::mm_to_user_units]
/// for converting from millimeters). A sample segment of a candidate counts as
/// duplicated when earlier ink runs **parallel** to it within `tolerance`;
/// perpendicular crossings are never duplicates. Then:
///
/// * A stroke whose entire path is duplicated is dropped.
/// * A stroke with unique parts is kept **whole**, duplicated runs included.
///   Removing just those runs would break one continuous stroke into
///   fragments and every fragment boundary is a pen lift, so the extra
///   (coincident, under-pen-width) ink is the cheaper error.
/// * A stroke shorter than `tolerance` is a dot or an export artifact; it is
///   kept even when it sits on top of other ink.
///
/// Only ink that truly coincides is removed: at the configured 1 mm a line
/// even 2 mm away — the narrowest frame profile in a plan — always survives.
/// CAD duplicates are re-draws of the same line, offset by floating-point
/// noise (far under 0.1 mm), so they are comfortably inside.
///
/// Callers should scale the tolerance with the drawing (see
/// [`crate::lower::collect_strokes`]): a fixed 1 mm is negligible on a 17 m
/// floor plan but would mark every stroke of a 1 cm figure as a duplicate.
pub fn drop_overlapping_strokes(strokes: Vec<Stroke>, tolerance: f64) -> Vec<Stroke> {
    if !tolerance.is_finite() || tolerance <= 0.0 {
        return strokes;
    }

    // Samples of kept strokes sit `tolerance / 2` apart, so a point of a
    // coincident line is at most ~1.03 × tolerance from a stored point (its
    // perpendicular distance plus half the sample spacing). Using exactly
    // `tolerance` as the radius means only ink that truly coincides is
    // treated as duplicated; the few border cases at the limit are kept,
    // which is the safe direction — no deliberate double line can fall inside.
    let stored_step = tolerance / 2.0;
    let radius = tolerance;
    // Candidate sampling is finer than the decision radius so a partly
    // covered stroke is still detected as covered.
    let sample_step = (tolerance / 4.0).max(f64::EPSILON);

    let mut index = PointIndex::new(radius.max(1.0));
    let mut kept: Vec<Stroke> = Vec::with_capacity(strokes.len());
    let mut dropped = 0usize;

    for stroke in strokes {
        let samples = resample(&flatten(&stroke), sample_step);
        if samples.len() < 2 || index.points.is_empty() {
            index.insert_polyline(&resample(&samples, stored_step));
            kept.push(stroke);
            continue;
        }

        let total: f64 = samples
            .array_windows::<2>()
            .map(|[a, b]| (*b - *a).length())
            .sum();

        // A stroke shorter than the tolerance is a dot or an export artifact,
        // not geometry: keep it even when it sits on top of other ink.
        if total < tolerance {
            index.insert_polyline(&resample(&samples, stored_step));
            kept.push(stroke);
            continue;
        }

        // Classify each small sample segment independently, then measure how
        // much of the stroke already has ink under it.
        let mut covered = vec![false; samples.len() - 1];
        for (i, [a, b]) in samples.array_windows::<2>().enumerate() {
            let seg = *b - *a;
            let len = seg.length();
            if len <= f64::EPSILON {
                continue;
            }
            let direction = seg / len;
            let mid = *a + seg * 0.5;
            if let Some(entry) = covered.get_mut(i) {
                *entry = index.has_parallel_point_within(mid, direction, radius);
            }
        }
        let covered_len: f64 = samples
            .array_windows::<2>()
            .zip(&covered)
            .filter(|(_, duplicated)| **duplicated)
            .map(|([a, b], _)| (*b - *a).length())
            .sum();
        let uncovered_len = total - covered_len;

        // Fully duplicated (allowing a sub-tolerance overhang from sampling):
        // drop the stroke.
        if uncovered_len <= tolerance {
            dropped += 1;
            let xs: Vec<f64> = samples.iter().map(|p| p.x).collect();
            let ys: Vec<f64> = samples.iter().map(|p| p.y).collect();
            log::trace!(
                "overlap dedupe: dropped stroke bbox ({:.0},{:.0})-({:.0},{:.0}) len {:.1}",
                xs.iter().copied().fold(f64::INFINITY, f64::min),
                ys.iter().copied().fold(f64::INFINITY, f64::min),
                xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                ys.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                total,
            );
            continue;
        }

        // A stroke with any unique ink is kept whole. Trimming just the
        // coincident runs would split it into fragments, and each fragment
        // boundary costs a pen lift plus a travel move — the very overhead
        // this pipeline exists to remove. The redrawn runs lie within
        // `tolerance` of earlier ink (under the pen width by design), so the
        // second pass is invisible on paper.
        index.insert_polyline(&resample(&samples, stored_step));
        kept.push(stroke);
    }

    if dropped > 0 {
        log::debug!(
            "overlap dedupe: dropped {dropped} of {} strokes",
            kept.len() + dropped
        );
    }
    kept
}

/// Where a stroke should start to continue `previous` without backtracking.
///
/// Dimension chains are rendered as segments that overshoot the station they
/// stop at, so the next piece starts *behind* the previous end. Stitching
/// only matches shared endpoints and would leave those pieces separate (one
/// lift each), and simply joining the endpoints would draw backwards over
/// ink that is already there. Returns the join point and the direction when
/// the stroke lies on the previous stroke's last straight run and continues
/// past its end.
fn overlap_join_point(
    previous: &Stroke,
    stroke: &Stroke,
    tolerance: f64,
) -> Option<(Point, Vector)> {
    let (from, to) = last_line(previous)?;
    join_on_segment(from, to, stroke, tolerance)
}

/// First straight command of a stroke, skipping provenance comments.
fn first_line(stroke: &Stroke) -> Option<(Point, Point)> {
    stroke.commands().iter().find_map(|command| match command {
        DrawCommand::LineTo(seg) => Some((seg.from, seg.to)),
        _ => None,
    })
}

/// Last straight command of a stroke.
fn last_line(stroke: &Stroke) -> Option<(Point, Point)> {
    stroke
        .commands()
        .iter()
        .rev()
        .find_map(|command| match command {
            DrawCommand::LineTo(seg) => Some((seg.from, seg.to)),
            _ => None,
        })
}

/// [`overlap_join_point`] against one bare segment.
fn join_on_segment(
    from: Point,
    to: Point,
    stroke: &Stroke,
    tolerance: f64,
) -> Option<(Point, Vector)> {
    let run = to - from;
    let length = run.length();
    if length <= f64::EPSILON {
        return None;
    }
    let direction = run / length;
    let start = stroke.start_point();
    let relative = start - from;
    let along = relative.dot(direction);
    if along < 0.0 || along > length {
        return None;
    }
    if (relative - direction * along).length() > tolerance {
        return None;
    }
    let (first_from, first_to) = first_line(stroke)?;
    let outgoing = first_to - first_from;
    let outgoing_length = outgoing.length();
    if outgoing_length <= f64::EPSILON {
        return None;
    }
    // Must continue the same line, and reach past the point we join at.
    if outgoing.dot(direction) / outgoing_length < 0.999 {
        return None;
    }
    if (first_to - to).dot(direction) <= 0.0 {
        return None;
    }
    Some((to, direction))
}

/// Rebuilds `stroke` starting at `start`.
fn trim_start(stroke: Stroke, start: Point, direction: Vector) -> Stroke {
    let comment = stroke.comment().map(str::to_owned);
    let mut commands: Vec<DrawCommand> = stroke.into_commands().into_iter().collect();
    if let Some(DrawCommand::LineTo(seg)) = commands
        .iter_mut()
        .find(|command| matches!(command, DrawCommand::LineTo(_)))
    {
        seg.from = start;
    }
    // Drop the (now) zero-length head if the first command pointed at ink
    // that is already behind the join.
    if commands.first().is_some_and(
        |c| matches!(c, DrawCommand::LineTo(seg) if (seg.to - seg.from).dot(direction) <= 0.0),
    ) {
        commands.remove(0);
    }
    Stroke::new(start, commands, comment)
}

/// Joins strokes that start inside the previous stroke's last straight run.
///
/// This is the pre-ordering counterpart of the overlap handling in
/// [`bridge_pen_down_gaps`]: dimension chains are rendered as segments that
/// overshoot their station, so the next piece begins slightly *behind* the
/// previous end. Endpoint stitching cannot join those, and after travel
/// optimisation the pieces are no longer adjacent, so they are merged here in
/// document order where each chain is still drawn consecutively.
pub fn join_collinear_overlaps(strokes: Vec<Stroke>, epsilon: f64) -> Vec<Stroke> {
    // One sweep can strand a piece whose neighbour was merged only later in
    // the same sweep (the pieces arrive in no particular order), so sweep
    // until nothing more joins.
    let mut strokes = strokes;
    for _ in 0..4 {
        let (joined, count) = join_collinear_overlaps_once(strokes, epsilon);
        strokes = joined;
        if count == 0 {
            break;
        }
    }
    strokes
}

/// One sweep of [`join_collinear_overlaps`]; returns the strokes and how many
/// joins it made.
fn join_collinear_overlaps_once(strokes: Vec<Stroke>, epsilon: f64) -> (Vec<Stroke>, usize) {
    // The pieces of one dimension chain are not adjacent in document order —
    // the CAD writes every segment of one station before the next — and they
    // may arrive in either direction along the line. So the join searches
    // both ends with a grid over the first and last segment of every stroke.
    let cell = strokes
        .iter()
        .map(Stroke::bounding_box)
        .fold(None::<Box2D>, |acc, bb| {
            Some(match acc {
                Some(acc) => Box2D::from_points(acc.min, [acc.max, bb.min, bb.max]),
                None => bb,
            })
        })
        .map_or(1.0, |bb| {
            ((bb.max - bb.min).length() / 256.0).max(epsilon * 8.0)
        });

    let mut joins = 0usize;
    let mut out: Vec<Option<Stroke>> = Vec::with_capacity(strokes.len());
    let mut starts: Vec<Point> = Vec::new();
    let mut ends: Vec<Point> = Vec::new();
    let mut first_cells: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    let mut last_cells: HashMap<(i64, i64), Vec<usize>> = HashMap::new();

    fn key(p: Point, cell: f64) -> (i64, i64) {
        ((p.x / cell).floor() as i64, (p.y / cell).floor() as i64)
    }

    fn index_segment(
        cells: &mut HashMap<(i64, i64), Vec<usize>>,
        index: usize,
        from: Point,
        to: Point,
        cell: f64,
    ) {
        let (x0, y0) = key(Point::new(from.x.min(to.x), from.y.min(to.y)), cell);
        let (x1, y1) = key(Point::new(from.x.max(to.x), from.y.max(to.y)), cell);
        for x in x0..=x1 {
            for y in y0..=y1 {
                cells.entry((x, y)).or_default().push(index);
            }
        }
    }

    fn lookup(cells: &HashMap<(i64, i64), Vec<usize>>, p: Point, cell: f64) -> Vec<usize> {
        let (cx, cy) = key(p, cell);
        let mut found = Vec::new();
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(entries) = cells.get(&(cx + dx, cy + dy)) {
                    found.extend_from_slice(entries);
                }
            }
        }
        found
    }

    // Endpoint of `stroke` and direction it runs in.
    fn end_of(stroke: &Stroke) -> Option<(Point, Vector)> {
        let (from, to) = last_line(stroke)?;
        let run = to - from;
        (run.length() > f64::EPSILON).then(|| (to, run.normalize()))
    }

    fn start_of(stroke: &Stroke) -> Option<(Point, Vector)> {
        let (from, to) = first_line(stroke)?;
        let run = to - from;
        (run.length() > f64::EPSILON).then(|| (from, run.normalize()))
    }

    /// Whether `point` lies on `from`..`to` (within `tolerance`) and runs
    /// along `direction`, i.e. the segment can be trimmed to begin there.
    fn trimmable(from: Point, to: Point, point: Point, direction: Vector, tolerance: f64) -> bool {
        let segment = to - from;
        let length = segment.length();
        if length <= f64::EPSILON {
            return false;
        }
        let unit = segment / length;
        if direction.dot(unit) < 0.999 {
            return false;
        }
        let relative = point - from;
        let along = relative.dot(unit);
        (0.0..length).contains(&along) && (relative - unit * along).length() <= tolerance
    }

    for stroke in strokes {
        let mut join: Option<(usize, Point, Vector, bool)> = None;

        // (a) This stroke starts on the *end* of an earlier stroke: append.
        if let Some((start, direction)) = start_of(&stroke) {
            'last: for index in lookup(&last_cells, start, cell) {
                let Some(existing) = out.get(index).and_then(Option::as_ref) else {
                    continue;
                };
                let Some((_, run)) = end_of(existing) else {
                    continue;
                };
                if run.dot(direction) < 0.999 {
                    continue;
                }
                let Some((from, to)) = last_line(existing) else {
                    continue;
                };
                if trimmable(from, to, start, direction, epsilon) {
                    join = Some((index, to, run, false));
                    break 'last;
                }
            }
        }

        // (b) This stroke ends on the *start* of an earlier stroke: prepend.
        if join.is_none()
            && let Some((end, direction)) = end_of(&stroke)
        {
            'first: for index in lookup(&first_cells, end, cell) {
                let Some(existing) = out.get(index).and_then(Option::as_ref) else {
                    continue;
                };
                let Some((_, run)) = start_of(existing) else {
                    continue;
                };
                if run.dot(direction) < 0.999 {
                    continue;
                }
                let Some((from, to)) = first_line(existing) else {
                    continue;
                };
                if trimmable(from, to, end, direction, epsilon) {
                    join = Some((index, end, run, true));
                    break 'first;
                }
            }
        }

        match join {
            // Continue the earlier stroke: trim this one to its end.
            Some((index, point, direction, false)) => {
                joins += 1;
                let Some(existing) = out.get_mut(index).and_then(Option::take) else {
                    continue;
                };
                let trimmed = trim_start(stroke, point, direction);
                let mut merged = existing;
                merged.commands.extend(trimmed.into_commands());
                let (first, last) = (start_of(&merged), end_of(&merged));
                if let Some(slot) = out.get_mut(index) {
                    *slot = Some(merged);
                }
                if let (Some((start, _)), Some((end, _))) = (first, last) {
                    if let Some(slot) = starts.get_mut(index) {
                        *slot = start;
                    }
                    if let Some(slot) = ends.get_mut(index) {
                        *slot = end;
                    }
                    index_segment(&mut last_cells, index, start.min(end), start.max(end), cell);
                }
            }
            // Continue into the earlier stroke: trim it to this stroke's end.
            Some((index, point, direction, true)) => {
                joins += 1;
                let Some(existing) = out.get_mut(index).and_then(Option::take) else {
                    continue;
                };
                let trimmed = trim_start(existing, point, direction);
                let mut merged = stroke;
                merged.commands.extend(trimmed.into_commands());
                let (first, last) = (start_of(&merged), end_of(&merged));
                if let Some(slot) = out.get_mut(index) {
                    *slot = Some(merged);
                }
                if let (Some((start, _)), Some((end, _))) = (first, last) {
                    if let Some(slot) = starts.get_mut(index) {
                        *slot = start;
                    }
                    if let Some(slot) = ends.get_mut(index) {
                        *slot = end;
                    }
                    index_segment(
                        &mut first_cells,
                        index,
                        start.min(end),
                        start.max(end),
                        cell,
                    );
                    index_segment(&mut last_cells, index, start.min(end), start.max(end), cell);
                }
            }
            None => {
                let index = out.len();
                let first = start_of(&stroke);
                let last = end_of(&stroke);
                starts.push(first.map_or(stroke.start_point(), |(p, _)| p));
                ends.push(last.map_or(stroke.start_point(), |(p, _)| p));
                if let Some((_, _)) = first {
                    let (start, _) = first.unwrap();
                    let (end, _) = last.unwrap_or(first.unwrap());
                    index_segment(
                        &mut first_cells,
                        index,
                        start.min(end),
                        start.max(end),
                        cell,
                    );
                    index_segment(&mut last_cells, index, start.min(end), start.max(end), cell);
                }
                out.push(Some(stroke));
            }
        }
    }
    (out.into_iter().flatten().collect(), joins)
}

/// Draws pen-down connectors across small gaps instead of lifting.
///
/// A connector is only drawn when it lands on ink that is already in the
/// drawing (`ink_radius`), so it cannot add visible geometry. Gaps up to
/// `invisible_gap` are always bridged — such a connector is narrower than the
/// pen — and nothing longer than `max_gap` is bridged at all: a lift is
/// cheaper than a detour. The strokes must arrive in final draw order, so a
/// bridge never reorders anything to justify itself.
///
/// `epsilon` is the coincidence tolerance: anything closer is left to
/// [super::tsp::merge_connected_strokes], which joins it properly.
pub fn bridge_pen_down_gaps(
    strokes: Vec<Stroke>,
    epsilon: f64,
    max_gap: f64,
    invisible_gap: f64,
    ink_radius: f64,
) -> Vec<Stroke> {
    if strokes.len() < 2 || !max_gap.is_finite() || max_gap <= 0.0 {
        return strokes;
    }
    let ink_radius = ink_radius.max(f64::EPSILON);
    let stored_step = (ink_radius / 2.0).max(f64::EPSILON);
    let sample_step = (ink_radius / 4.0).max(f64::EPSILON);

    // Everything that will be on the paper counts as existing ink, including
    // strokes drawn later: the connector is judged against the finished
    // drawing, not against the pen's history.
    let mut index = PointIndex::new(ink_radius.max(1.0));
    for stroke in &strokes {
        let samples = resample(&flatten(stroke), sample_step);
        if samples.len() >= 2 {
            index.insert_polyline(&resample(&samples, stored_step));
        }
    }

    let mut out: Vec<Stroke> = Vec::with_capacity(strokes.len());
    let mut bridged = 0usize;
    for stroke in strokes {
        // Overlapping collinear continuation (dimension chains): trim the
        // overlap away and keep drawing, instead of lifting and drawing the
        // same line twice.
        let join = out
            .last()
            .and_then(|previous| overlap_join_point(previous, &stroke, epsilon));
        if let Some((start, direction)) = join {
            let trimmed = trim_start(stroke, start, direction);
            let previous = out.last_mut().expect("checked above");
            previous.commands.extend(trimmed.into_commands());
            bridged += 1;
            continue;
        }

        let connector = out.last().and_then(|previous| {
            let from = previous.end_point();
            let to = stroke.start_point();
            let gap = (to - from).length();
            let on_ink = connector_follows_ink(&index, from, to, ink_radius, sample_step);
            let justified = gap <= invisible_gap || on_ink;
            (gap > epsilon && gap <= max_gap && justified).then_some((from, to))
        });

        match connector {
            Some((from, to)) => {
                let previous = out.last_mut().expect("checked above");
                previous
                    .commands
                    .push(DrawCommand::LineTo(LineSegment { from, to }));
                previous.commands.extend(stroke.into_commands());
                bridged += 1;
            }
            None => out.push(stroke),
        }
    }
    if bridged > 0 {
        log::debug!("pen-down bridge: joined {bridged} gap(s) instead of lifting");
    }
    out
}

/// Whether a connector from `from` to `to` runs along existing ink.
///
/// The ink has to be **parallel** to the connector, not merely nearby: at a
/// wall corner the corner point itself is ink, and a diagonal connector
/// between the two walls would otherwise look covered while visibly cutting
/// the corner. Ink running along the connector is what makes it invisible.
fn connector_follows_ink(
    index: &PointIndex,
    from: Point,
    to: Point,
    ink_radius: f64,
    sample_step: f64,
) -> bool {
    let run = to - from;
    let length = run.length();
    if length <= f64::EPSILON {
        return true;
    }
    let direction = run / length;
    let steps = (length / sample_step).ceil() as usize;
    let steps = steps.max(2);
    for i in 1..steps {
        let t = i as f64 / steps as f64;
        let p = from + run * t;
        if !index.has_parallel_point_within(p, direction, ink_radius) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::primitives::point;

    fn line(from: [f64; 2], to: [f64; 2]) -> Stroke {
        Stroke::new(
            point(from[0], from[1]),
            vec![DrawCommand::LineTo(LineSegment {
                from: point(from[0], from[1]),
                to: point(to[0], to[1]),
            })],
            None,
        )
    }

    /// A bridge that would cut a corner is refused: the corner point is ink,
    /// but it does not run along the diagonal connector.
    #[test]
    fn bridge_refuses_to_cut_a_corner() {
        let out = bridge_pen_down_gaps(
            vec![
                line([0., 0.], [100., 0.]),
                line([100.4, 0.4], [100.4, 100.]),
            ],
            1e-6,
            10.,
            0.05,
            0.3,
        );
        assert_eq!(out.len(), 2, "corner must be drawn as two strokes");
    }

    /// Chain pieces are not in document order (the CAD writes all segments
    /// of one station before the next) and may arrive from either end, so the
    /// join has to search and to work in both directions.
    #[test]
    fn dimension_chain_pieces_join_across_document_order() {
        let a = line([0., 0.], [875., 0.]);
        let b = line([822., 0.], [1598., 0.]);
        let c = line([1596., 0.], [2357., 0.]);
        // Descending order along the chain, as the SVG lists them.
        let out = join_collinear_overlaps(vec![c, a, b], 0.05);
        assert_eq!(out.len(), 1, "one continuous chain line");
        assert_eq!(out.first().unwrap().start_point(), point(0., 0.));
        assert_eq!(out.first().unwrap().end_point(), point(2357., 0.));
    }

    /// Parallel dimension lines stay separate: only collinear ink is joined.
    #[test]
    fn parallel_dimension_lines_are_not_joined() {
        let a = line([0., 0.], [875., 0.]);
        let b = line([822., 0.25], [1598., 0.25]);
        let out = join_collinear_overlaps(vec![a, b], 0.05);
        assert_eq!(out.len(), 2);
    }

    /// Dimension chains are drawn as overlapping segments: the later piece
    /// starts behind the earlier end. It must be trimmed and joined, not
    /// drawn twice or lifted.
    #[test]
    fn overlapping_collinear_piece_is_trimmed_and_joined() {
        let out = bridge_pen_down_gaps(
            vec![line([0., 0.], [100., 0.]), line([95., 0.], [200., 0.])],
            0.05,
            10.,
            0.2,
            1.,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out.first().unwrap().start_point(), point(0., 0.));
        assert_eq!(out.first().unwrap().end_point(), point(200., 0.));
    }

    /// A stroke that merely starts on the line but leaves it at an angle is
    /// different ink and keeps its own pen-down.
    #[test]
    fn perpendicular_branch_is_not_trimmed_into_the_line() {
        let out = bridge_pen_down_gaps(
            vec![line([0., 0.], [100., 0.]), line([50., 0.], [50., 50.])],
            0.05,
            10.,
            0.2,
            1.,
        );
        assert_eq!(out.len(), 2);
    }

    /// A gap that runs along ink already in the drawing is bridged: the
    /// connector is invisible, and the lift it replaces is not.
    #[test]
    fn bridge_follows_existing_ink() {
        let out = bridge_pen_down_gaps(
            vec![
                line([0., 0.], [40., 0.]),
                line([60., 0.], [100., 0.]),
                line([0., 0.], [100., 0.]),
            ],
            1e-6,
            30.,
            0.1,
            1.,
        );
        assert_eq!(out.len(), 2, "the two parts plus the ink line");
        assert_eq!(out.first().unwrap().start_point(), point(0., 0.));
        assert_eq!(out.first().unwrap().end_point(), point(100., 0.));
    }

    /// The same gap with no ink under it stays a lift: the connector would
    /// draw a line in empty space.
    #[test]
    fn bridge_refuses_empty_space() {
        let out = bridge_pen_down_gaps(
            vec![
                line([0., 0.], [40., 0.]),
                line([60., 0.], [100., 0.]),
                line([0., 50.], [100., 50.]),
            ],
            1e-6,
            30.,
            0.1,
            1.,
        );
        assert_eq!(out.len(), 3);
    }

    /// A gap narrower than the pen is bridged without any ink check: it
    /// cannot show on paper either way.
    #[test]
    fn bridge_covers_sub_pen_gaps_unconditionally() {
        let out = bridge_pen_down_gaps(
            vec![line([0., 0.], [40., 0.]), line([40.1, 0.], [80., 0.])],
            1e-6,
            30.,
            0.2,
            1.,
        );
        assert_eq!(out.len(), 1);
    }

    /// Nothing longer than the configured maximum is bridged, ink or not.
    #[test]
    fn bridge_respects_the_maximum() {
        let out = bridge_pen_down_gaps(
            vec![
                line([0., 0.], [40., 0.]),
                line([60., 0.], [100., 0.]),
                line([0., 0.], [100., 0.]),
            ],
            1e-6,
            5.,
            0.1,
            1.,
        );
        assert_eq!(out.len(), 3);
    }

    /// A stroke re-drawn 0.5 mm off the original is a duplicate: the offset
    /// is below the pen width, so the ink lands on top of itself.
    #[test]
    fn near_duplicate_is_dropped() {
        let strokes = vec![line([0., 0.], [100., 0.]), line([0., 0.5], [100., 0.5])];
        assert_eq!(drop_overlapping_strokes(strokes, 1.).len(), 1);
    }

    /// A stroke exactly on top of an earlier one is dropped.
    #[test]
    fn exact_duplicate_is_dropped() {
        let strokes = vec![line([0., 0.], [100., 0.]), line([0., 0.], [100., 0.])];
        assert_eq!(drop_overlapping_strokes(strokes, 1.).len(), 1);
    }

    /// A short segment contained in an earlier stroke is dropped.
    #[test]
    fn contained_segment_is_dropped() {
        let strokes = vec![line([0., 0.], [100., 0.]), line([20., 0.], [30., 0.])];
        assert_eq!(drop_overlapping_strokes(strokes, 1.).len(), 1);
    }

    /// The two faces of a wall: parallel offset lines beyond the tolerance
    /// both survive.
    #[test]
    fn parallel_offset_lines_survive() {
        let strokes = vec![line([0., 0.], [100., 0.]), line([0., 20.], [100., 20.])];
        assert_eq!(drop_overlapping_strokes(strokes, 1.).len(), 2);
    }

    /// The boundary of the policy: just under 1 mm still counts as
    /// duplicated ink, just over 1 mm is distinct.
    #[test]
    fn one_millimeter_is_the_duplicate_boundary() {
        let under = vec![line([0., 0.], [100., 0.]), line([0., 0.9], [100., 0.9])];
        assert_eq!(drop_overlapping_strokes(under, 1.).len(), 1);
        let over = vec![line([0., 0.], [100., 0.]), line([0., 1.1], [100., 1.1])];
        assert_eq!(drop_overlapping_strokes(over, 1.).len(), 2);
    }

    /// Window and furniture frames draw their profile lines 2–6 mm apart.
    /// They are distinct ink — more than a ballpoint pen is wide — so every
    /// line must survive the configured ≤1 mm duplicate check.
    #[test]
    fn frame_profiles_two_to_six_millimeters_apart_survive() {
        for gap in [2.0, 3.0, 5.0, 6.0] {
            let strokes = vec![line([0., 0.], [100., 0.]), line([0., gap], [100., gap])];
            assert_eq!(
                drop_overlapping_strokes(strokes, 1.).len(),
                2,
                "a {gap} mm frame line is distinct ink"
            );
        }
    }

    /// A short stroke that only crosses the earlier one perpendicularly keeps
    /// its full path: crossing ink is not duplicated ink.
    #[test]
    fn perpendicular_crosser_survives() {
        let strokes = vec![line([0., 0.], [100., 0.]), line([50., -15.], [50., 15.])];
        assert_eq!(drop_overlapping_strokes(strokes, 1.).len(), 2);
    }

    /// A stroke that is only partly on top of earlier ink keeps its full path:
    /// shortening it would leave two pen-down strokes where one would do.
    #[test]
    fn partially_covered_stroke_is_kept_whole() {
        let out = drop_overlapping_strokes(
            vec![line([0., 0.], [100., 0.]), line([0., 0.], [150., 0.])],
            1.,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out.get(1).unwrap().start_point(), point(0., 0.));
        assert_eq!(out.get(1).unwrap().end_point(), point(150., 0.));
    }

    /// A stroke whose middle overlaps earlier ink is not split: one
    /// continuous stroke beats three fragments with two extra lifts.
    #[test]
    fn middle_overlap_is_not_split() {
        let out = drop_overlapping_strokes(
            vec![line([0., 0.], [100., 0.]), line([-50., 0.], [150., 0.])],
            1.,
        );
        assert_eq!(out.len(), 2, "base + the whole crossing stroke");
        assert_eq!(out.get(1).unwrap().start_point(), point(-50., 0.));
        assert_eq!(out.get(1).unwrap().end_point(), point(150., 0.));
    }

    /// Input order decides: the first stroke of a coincident pair is kept.
    #[test]
    fn earlier_stroke_wins() {
        let strokes = vec![line([0., 0.], [100., 0.]), line([1., 0.3], [99., 0.3])];
        let out = drop_overlapping_strokes(strokes, 1.);
        assert_eq!(out.len(), 1);
        assert_eq!(out.first().unwrap().start_point(), point(0., 0.));
    }

    /// A degenerate (zero-length) stroke is kept verbatim — it draws nothing.
    #[test]
    fn degenerate_stroke_is_untouched() {
        let strokes = vec![line([0., 0.], [100., 0.]), line([50., 0.], [50., 0.])];
        assert_eq!(drop_overlapping_strokes(strokes, 1.).len(), 2);
    }

    /// Non-positive or non-finite tolerances disable the pass entirely.
    #[test]
    fn bad_tolerance_disables_pass() {
        let strokes = vec![line([0., 0.], [100., 0.]), line([0., 0.], [100., 0.])];
        assert_eq!(drop_overlapping_strokes(strokes.clone(), 0.).len(), 2);
        assert_eq!(drop_overlapping_strokes(strokes, f64::NAN).len(), 2);
    }

    /// A curved stroke following an earlier line within tolerance is dropped.
    #[test]
    fn curved_duplicate_is_dropped() {
        let base = line([0., 0.], [100., 0.]);
        let curve = Stroke::new(
            point(0., 0.3),
            vec![DrawCommand::CubicBezier(
                crate::geom::curves::CubicBezierSegment {
                    from: point(0., 0.3),
                    ctrl1: point(33., -0.2),
                    ctrl2: point(66., 0.4),
                    to: point(100., 0.3),
                },
            )],
            None,
        );
        assert_eq!(drop_overlapping_strokes(vec![base, curve], 1.).len(), 1);
    }
}
