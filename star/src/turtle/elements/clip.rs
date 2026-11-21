use std::iter;

use lyon_geom::Point;
use rstar::{RTree, RTreeObject};
use smallvec::{SmallVec, smallvec};

use super::{
    FillRule,
    intersect::{Intersections, PARAM_EPSILON},
};
use crate::turtle::elements::{DrawCommand, PointLocation, Shape, Stroke};

#[derive(Debug, Clone)]
struct ActiveClip {
    shapes: Vec<Shape>,
    boundary_tree: RTree<DrawCommand>,
}

/// Stack of active shape clip boundaries.
#[derive(Debug, Clone, Default)]
pub struct ClipStack {
    stack: Vec<ActiveClip>,
}

impl ClipStack {
    pub fn push_clip(&mut self, shapes: Vec<Shape>) {
        let boundary_commands: Vec<DrawCommand> = shapes
            .iter()
            .flat_map(|shape| {
                iter::once(&shape.outer)
                    .chain(&shape.holes)
                    .flat_map(Stroke::commands)
            })
            .copied()
            .collect();
        let boundary_tree = RTree::bulk_load(boundary_commands);
        self.stack.push(ActiveClip {
            shapes,
            boundary_tree,
        });
    }

    pub fn pop_clip(&mut self) -> Option<Vec<Shape>> {
        self.stack.pop().map(|c| c.shapes)
    }

    /// Returns whether there is any clip.
    pub fn is_active(&self) -> bool {
        !self.stack.is_empty()
    }

    /// Clips the commands in `strokes` against all active clip boundaries.
    pub fn clip_strokes(
        &self,
        strokes: impl IntoIterator<Item = Stroke>,
    ) -> impl Iterator<Item = Stroke> {
        let mut current: Vec<Stroke> = strokes.into_iter().collect();
        for active in &self.stack {
            let mut next = Vec::new();
            for stroke in current {
                let mut clipped_cmds = Vec::new();
                for cmd in stroke.into_commands() {
                    Self::clip_draw_command(active, cmd, &mut clipped_cmds);
                }
                next.extend(group_commands_into_strokes(clipped_cmds));
            }
            current = next;
        }
        current.into_iter()
    }

    /// Splits `cmd` into clipped segments on the given active layer.
    fn clip_draw_command(active: &ActiveClip, cmd: DrawCommand, cmds: &mut Vec<DrawCommand>) {
        // Find all the intersections of `cmd` with the clip.
        // This creates ranges that may or may not be in a clip shape.
        let mut ts: SmallVec<[f64; 2]> = smallvec![0.0, 1.0];
        for clip_cmd in active
            .boundary_tree
            .locate_in_envelope_intersecting(cmd.envelope())
        {
            for (cmd_t, _boundary_t) in cmd.intersections(clip_cmd) {
                ts.push(cmd_t);
            }
        }
        ts.sort_by(f64::total_cmp);
        ts.dedup_by(|a, b| (*a - *b).abs() < PARAM_EPSILON);

        // Draw ranges that are active within some clipping shape.
        // If the midpoint lands within `VERTEX_SNAP_EPSILON` of a clip edge (e.g. a near-tangent
        // turnaround), fall back to quarter-points of the unsplit interval.
        let classify = |pt: Point<f64>| {
            let mut on_boundary = false;
            for shape in &active.shapes {
                match shape.contains_point(pt, FillRule::EvenOdd) {
                    PointLocation::Interior => return PointLocation::Interior,
                    PointLocation::Boundary => on_boundary = true,
                    PointLocation::Exterior => {}
                }
            }
            if on_boundary {
                PointLocation::Boundary
            } else {
                PointLocation::Exterior
            }
        };
        for (&t_a, &t_b) in ts.iter().zip(ts.iter().skip(1)) {
            let inside = [0.5, 0.25, 0.75]
                .into_iter()
                .map(|frac| classify(cmd.sample(t_a + (t_b - t_a) * frac)))
                .find(|&loc| loc != PointLocation::Boundary)
                == Some(PointLocation::Interior);
            if inside {
                cmds.push(cmd.split_range(t_a..t_b));
            }
        }
    }
}

/// Groups a sequence of clipped drawing commands into `Stroke` objects,
/// splitting into a new `Stroke` whenever consecutive commands are not contiguous.
fn group_commands_into_strokes(cmds: Vec<DrawCommand>) -> Vec<Stroke> {
    let mut strokes = Vec::new();
    let mut current_cmds = Vec::with_capacity(cmds.len());
    let mut current_start = None;
    let mut prev_end: Option<Point<f64>> = None;

    for cmd in cmds {
        let cmd_start = cmd.start_point();
        let cmd_end = cmd.end_point();

        if let Some(prev) = prev_end {
            // Start a new stroke if there is a jump.
            if (prev - cmd_start).square_length() > f64::EPSILON
                && let Some(s) = current_start.take()
            {
                strokes.push(Stroke::new(s, std::mem::take(&mut current_cmds), None));
            }
        }

        if current_start.is_none() {
            current_start = Some(cmd_start);
        }
        prev_end = Some(cmd_end);
        current_cmds.push(cmd);
    }

    if let Some(start) = current_start {
        strokes.push(Stroke::new(start, current_cmds, None));
    }
    strokes
}

#[cfg(test)]
mod tests {
    use std::mem::discriminant;

    use hegel::TestCase;
    use lyon_geom::{Box2D, LineSegment, Point, point};

    use super::*;
    use crate::turtle::elements::test_generators::{coord, draw_command, rect_in, rect_stroke};

    fn make_rect_shape(rect: Box2D<f64>) -> Shape {
        Shape {
            outer: rect_stroke(rect),
            holes: vec![],
        }
    }

    fn min_dist_to_command(target: Point<f64>, command: &DrawCommand) -> f64 {
        const SAMPLES: usize = 512;
        let dists: [f64; SAMPLES + 1] = std::array::from_fn(|i| {
            (command.sample(i as f64 / SAMPLES as f64) - target).square_length()
        });
        let mut best_sq = f64::INFINITY;
        for (i, &dist_i) in dists.iter().enumerate() {
            let prev_ok = i == 0 || dists.get(i - 1).is_some_and(|&prev| dist_i <= prev);
            let next_ok = dists.get(i + 1).is_none_or(|&next| dist_i <= next);
            if !(prev_ok && next_ok) {
                continue;
            }
            best_sq = best_sq.min(dist_i);
            let t_i = i as f64 / SAMPLES as f64;
            for (mut lo, mut hi) in [
                (i.saturating_sub(1) as f64 / SAMPLES as f64, t_i),
                (t_i, (i + 1).min(SAMPLES) as f64 / SAMPLES as f64),
            ] {
                if lo >= hi {
                    continue;
                }
                for _ in 0..24 {
                    let m1 = lo + (hi - lo) / 3.0;
                    let m2 = hi - (hi - lo) / 3.0;
                    if (command.sample(m1) - target).square_length()
                        < (command.sample(m2) - target).square_length()
                    {
                        hi = m2;
                    } else {
                        lo = m1;
                    }
                }
                best_sq =
                    best_sq.min((command.sample(f64::midpoint(lo, hi)) - target).square_length());
            }
        }
        best_sq.sqrt()
    }

    fn min_dist_to_strokes(target: Point<f64>, strokes: &[Stroke]) -> f64 {
        strokes
            .iter()
            .flat_map(|stroke| stroke.commands().iter())
            .map(|command| min_dist_to_command(target, command))
            .fold(f64::INFINITY, f64::min)
    }

    /// Returns false for Béziers whose `t^3` coefficient is non-zero and tiny,
    /// which triggers Cardano cancellation in `lyon_geom::CubicBezierSegment::line_intersections_t`.
    fn avoids_lyon_cardano_cancellation(cmd: &DrawCommand) -> bool {
        let cubic = match *cmd {
            DrawCommand::CubicBezier(c) => c,
            DrawCommand::QuadraticBezier(q) => q.to_cubic(),
            _ => return true,
        };
        let ax = (cubic.to.x - cubic.from.x) - 3.0 * (cubic.ctrl2.x - cubic.ctrl1.x);
        let ay = (cubic.to.y - cubic.from.y) - 3.0 * (cubic.ctrl2.y - cubic.ctrl1.y);
        (ax.abs() < 1e-12 || ax.abs() > 1e-3) && (ay.abs() < 1e-12 || ay.abs() > 1e-3)
    }

    #[hegel::test]
    fn clip_preserves_variant_soundness_completeness_and_continuity(tc: TestCase) {
        const CLIP_BOUNDS: Box2D<f64> =
            Box2D::new(Point::new(-20.0, -20.0), Point::new(20.0, 20.0));
        const CMD_BOUNDS: Box2D<f64> = Box2D::new(Point::new(-30.0, -30.0), Point::new(30.0, 30.0));

        let clip_rect = tc.draw(rect_in(CLIP_BOUNDS, 2.0));
        let cmd = tc.draw(draw_command(CMD_BOUNDS));
        tc.assume(avoids_lyon_cardano_cancellation(&cmd));

        let mut clip_stack = ClipStack::default();
        clip_stack.push_clip(vec![make_rect_shape(clip_rect)]);

        let input_stroke = Stroke::new(cmd.start_point(), vec![cmd], None);
        let clipped: Vec<Stroke> = clip_stack.clip_strokes(vec![input_stroke]).collect();

        let padded_rect = clip_rect.inflate(1e-3, 1e-3);
        for stroke in &clipped {
            let cmds = stroke.commands();
            let first_cmd = cmds.first().expect("emitted stroke must not be empty");
            assert!(
                (stroke.start_point() - first_cmd.start_point()).length() < 1e-6,
                "stroke start_point must match first command start"
            );
            for pair in cmds.windows(2) {
                let [prev, next] = pair else { unreachable!() };
                assert!(
                    (prev.end_point() - next.start_point()).length() < 1e-5,
                    "discontinuous commands inside a single clipped stroke"
                );
            }
            for clipped_cmd in cmds {
                // Variant preservation
                assert_eq!(
                    discriminant(clipped_cmd),
                    discriminant(&cmd),
                    "clipping must preserve DrawCommand variant"
                );
                // Soundness: every emitted point lies within the clip rectangle
                for i in 1..=9 {
                    let sample_point = clipped_cmd.sample(f64::from(i) / 10.0);
                    assert!(
                        padded_rect.contains_inclusive(sample_point),
                        "clipped point {sample_point:?} outside {clip_rect:?}"
                    );
                }
            }
        }

        // Completeness: points strictly inside the clip rectangle must be retained
        let margin = 0.05;
        let inner_rect = clip_rect.inflate(-margin, -margin);
        if !inner_rect.is_empty() {
            for i in 1..20 {
                let sample_point = cmd.sample(f64::from(i) / 20.0);
                if inner_rect.contains(sample_point) {
                    let dist = min_dist_to_strokes(sample_point, &clipped);
                    assert!(
                        dist < 1e-3,
                        "interior point {sample_point:?} was dropped by clipping (nearest clipped dist={dist})"
                    );
                }
            }
        }
    }

    #[hegel::test]
    fn clip_outside_is_empty_and_disjoint_regions_split(tc: TestCase) {
        const CLIP_BOUNDS: Box2D<f64> =
            Box2D::new(Point::new(-10.0, -10.0), Point::new(10.0, 10.0));
        const OUTSIDE_BOUNDS: Box2D<f64> =
            Box2D::new(Point::new(15.0, 15.0), Point::new(30.0, 30.0));

        let clip_rect = tc.draw(rect_in(CLIP_BOUNDS, 2.0));
        let outside_cmd = tc.draw(draw_command(OUTSIDE_BOUNDS));
        let outside_bbox = outside_cmd.bounding_box();
        tc.assume(
            outside_bbox.min.x > clip_rect.max.x + 0.5
                || outside_bbox.min.y > clip_rect.max.y + 0.5,
        );

        let mut clip_stack = ClipStack::default();
        clip_stack.push_clip(vec![make_rect_shape(clip_rect)]);
        let stroke = Stroke::new(outside_cmd.start_point(), vec![outside_cmd], None);
        assert!(
            clip_stack.clip_strokes(vec![stroke]).next().is_none(),
            "stroke outside clip region must be clipped out"
        );

        // Disjoint regions split a crossing stroke into 2 strokes
        let x0 = tc.draw(coord(-20.0, -5.0));
        let first_width = tc.draw(coord(1.0, 4.0));
        let gap = tc.draw(coord(1.0, 5.0));
        let second_width = tc.draw(coord(1.0, 4.0));
        let x1 = x0 + first_width;
        let x2 = x1 + gap;
        let x3 = x2 + second_width;
        let y_min = tc.draw(coord(-10.0, 0.0));
        let y_max = tc.draw(coord(y_min + 2.0, 10.0));
        let y = tc.draw(coord(y_min + 0.2, y_max - 0.2));

        let mut disjoint_clip = ClipStack::default();
        disjoint_clip.push_clip(vec![
            make_rect_shape(Box2D::new(point(x0, y_min), point(x1, y_max))),
            make_rect_shape(Box2D::new(point(x2, y_min), point(x3, y_max))),
        ]);
        let crossing = Stroke::new(
            point(x0 - 2.0, y),
            vec![DrawCommand::LineTo(LineSegment {
                from: point(x0 - 2.0, y),
                to: point(x3 + 2.0, y),
            })],
            None,
        );
        let parts: Vec<Stroke> = disjoint_clip.clip_strokes(vec![crossing]).collect();
        let [first_part, second_part] = parts.as_slice() else {
            panic!("expected 2 clipped parts, got {}", parts.len());
        };
        assert!((first_part.start_point().x - x0).abs() < 1e-4);
        assert!((first_part.end_point().x - x1).abs() < 1e-4);
        assert!((second_part.start_point().x - x2).abs() < 1e-4);
        assert!((second_part.end_point().x - x3).abs() < 1e-4);
    }

    #[hegel::test]
    fn clip_stack_nested_intersection_and_pop(tc: TestCase) {
        const CLIP_BOUNDS: Box2D<f64> =
            Box2D::new(Point::new(-20.0, -20.0), Point::new(20.0, 20.0));
        const CMD_BOUNDS: Box2D<f64> = Box2D::new(Point::new(-25.0, -25.0), Point::new(25.0, 25.0));

        let first_rect = tc.draw(rect_in(CLIP_BOUNDS, 2.0));
        let second_rect = tc.draw(rect_in(CLIP_BOUNDS, 2.0));
        let cmd = tc.draw(draw_command(CMD_BOUNDS));
        tc.assume(avoids_lyon_cardano_cancellation(&cmd));
        let stroke = Stroke::new(cmd.start_point(), vec![cmd], None);

        let mut clip_stack = ClipStack::default();
        assert!(!clip_stack.is_active());

        clip_stack.push_clip(vec![make_rect_shape(first_rect)]);
        assert!(clip_stack.is_active());
        let clipped_first: Vec<Stroke> = clip_stack.clip_strokes(vec![stroke.clone()]).collect();

        clip_stack.push_clip(vec![make_rect_shape(second_rect)]);
        let clipped_both: Vec<Stroke> = clip_stack.clip_strokes(vec![stroke.clone()]).collect();

        let padded_first = first_rect.inflate(5e-3, 5e-3);
        let padded_second = second_rect.inflate(5e-3, 5e-3);
        for clipped_stroke in &clipped_both {
            for clipped_cmd in clipped_stroke.commands() {
                let midpoint = clipped_cmd.sample(0.5);
                for (padded, rect) in [(padded_first, first_rect), (padded_second, second_rect)] {
                    assert!(
                        padded.contains_inclusive(midpoint),
                        "nested clip point {midpoint:?} outside {rect:?}"
                    );
                }
            }
        }

        assert!(clip_stack.pop_clip().is_some());
        let clipped_after_pop: Vec<Stroke> = clip_stack.clip_strokes(vec![stroke]).collect();
        assert_eq!(clipped_after_pop.len(), clipped_first.len());
        for (after_pop, before_push) in clipped_after_pop.iter().zip(&clipped_first) {
            assert!((after_pop.start_point() - before_push.start_point()).length() < 1e-6);
            assert!((after_pop.end_point() - before_push.end_point()).length() < 1e-6);
        }

        assert!(clip_stack.pop_clip().is_some());
        assert!(!clip_stack.is_active());
    }
}
