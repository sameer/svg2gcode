use std::{f64::consts, iter, ops::AddAssign};

use rstar::{
    RTree, RTreeObject,
    primitives::{GeomWithData, ObjectRef},
};
use rustc_hash::FxHashMap;
use smallvec::{SmallVec, smallvec};

use super::intersect::PARAM_EPSILON;
use crate::{
    geom::{
        curves::{LineSegment, SignedArea},
        intersect::Intersections,
        primitives::{Point, Vector},
    },
    turtle::elements::{DrawCommand, FillRule, PointLocation, Shape, Stroke},
};

/// Minimum padding beyond bounding box `max.x` for ray casting.
const RAY_PADDING: f64 = 10.0;

/// Irrational slope factor for ray casting to avoid hitting rational vertices horizontally.
const RAY_SLOPE: f64 = consts::E * 1e-4;

/// Distance tolerance for snapping endpoints into a single topological vertex.
const VERTEX_SNAP_EPSILON: f64 = 1e-7;
const VERTEX_SNAP_EPSILON_SQ: f64 = VERTEX_SNAP_EPSILON * VERTEX_SNAP_EPSILON;

/// Minimum absolute signed area for a boundary loop to be considered non-degenerate.
const MIN_LOOP_AREA: f64 = 1e-6;

/// Returns `cmd`'s R-tree envelope inflated by [`VERTEX_SNAP_EPSILON`] so
/// axis-aligned edges differing by floating-point roundoff (e.g. 1 ULP) still overlap.
fn inflated_envelope(cmd: &DrawCommand) -> rstar::AABB<[f64; 2]> {
    let bb = cmd
        .bounding_box()
        .inflate(VERTEX_SNAP_EPSILON, VERTEX_SNAP_EPSILON);
    rstar::AABB::from_corners([bb.min.x, bb.min.y], [bb.max.x, bb.max.y])
}

/// Result of evaluating a point against one or more closed non-overlapping [`Stroke`]s.
#[derive(Default)]
struct PointRelation {
    /// Number of times a ray from the point crossed a closed stroke(s).
    crossings: usize,
    /// Signed winding number based on stroke direction relative to the ray.
    winding: i32,
    /// Whether the ray origin lies directly on a stroke boundary.
    on_boundary: bool,
}

impl AddAssign for PointRelation {
    fn add_assign(&mut self, rhs: Self) {
        self.crossings += rhs.crossings;
        self.winding += rhs.winding;
        self.on_boundary |= rhs.on_boundary;
    }
}

impl PointRelation {
    /// Classifies the point relative to the shape under the given [`FillRule`].
    const fn location(&self, rule: FillRule) -> PointLocation {
        if self.on_boundary {
            PointLocation::Boundary
        } else if self.is_filled(rule) {
            PointLocation::Interior
        } else {
            PointLocation::Exterior
        }
    }

    /// Whether the point is considered filled under the given [`FillRule`].
    const fn is_filled(&self, rule: FillRule) -> bool {
        match rule {
            FillRule::EvenOdd => !self.crossings.is_multiple_of(2),
            FillRule::NonZero => self.winding != 0,
        }
    }
}

impl Stroke {
    /// Signed area of a closed [`Stroke`] using Green's theorem.
    ///
    /// Negative = clockwise, Positive = counterclockwise.
    ///
    /// <https://en.wikipedia.org/wiki/Green%27s_theorem>
    fn signed_area(&self) -> f64 {
        let origin = self.start_point();
        self.commands()
            .iter()
            .map(|cmd| cmd.signed_area_relative_to(origin))
            .sum::<f64>()
    }

    /// Casts a ray from `point` along `ray_dir` and returns crossings/winding.
    ///
    /// The ray starts [`VERTEX_SNAP_EPSILON`] behind `point` so points lying on any command
    /// intersect strictly inside the ray.
    fn ray_relationship(&self, point: Point, ray_dir: Vector) -> PointRelation {
        let bbox = self.bounding_box();
        let max_corner_dist = [
            Point::new(bbox.min.x, bbox.min.y),
            Point::new(bbox.max.x, bbox.min.y),
            Point::new(bbox.min.x, bbox.max.y),
            Point::new(bbox.max.x, bbox.max.y),
        ]
        .map(|c| (c - point).length())
        .into_iter()
        .fold(0.0_f64, f64::max);

        let ray_len = max_corner_dist + RAY_PADDING;
        let total_len = ray_len + VERTEX_SNAP_EPSILON;
        let ray = LineSegment {
            from: point - ray_dir * VERTEX_SNAP_EPSILON,
            to: point + ray_dir * ray_len,
        };

        self.commands()
            .iter()
            .fold(PointRelation::default(), |mut acc, cmd| {
                for (t_cmd, u_ray) in cmd.intersections(&ray) {
                    if u_ray * total_len <= 2.0 * VERTEX_SNAP_EPSILON {
                        acc.on_boundary = true;
                    } else {
                        let curve_tangent = cmd.tangent(t_cmd);
                        acc.crossings += 1;
                        acc.winding += if ray_dir.cross(curve_tangent).is_sign_positive() {
                            1
                        } else {
                            -1
                        };
                    }
                }
                acc
            })
    }

    /// Calculates the relationship with `point`, i.e. if point lies within stroke.
    ///
    /// <https://en.wikipedia.org/wiki/Point_in_polygon#Ray_casting_algorithm>
    fn point_relationship(&self, point: Point) -> PointRelation {
        let bbox = self
            .bounding_box()
            .inflate(VERTEX_SNAP_EPSILON, VERTEX_SNAP_EPSILON);
        if bbox.max.x < point.x || bbox.max.y < point.y {
            return PointRelation::default();
        }
        let ray_dir = Vector::new(1.0, RAY_SLOPE).normalize();
        self.ray_relationship(point, ray_dir)
    }

    /// Checks if this stroke contains `point` under the given [`FillRule`].
    fn contains_point(&self, point: Point, rule: FillRule) -> PointLocation {
        self.point_relationship(point).location(rule)
    }
}

impl SignedArea for DrawCommand {
    /// Signed area under this command using Green's theorem relative to `origin`.
    fn signed_area_relative_to(&self, origin: Point) -> f64 {
        match self {
            DrawCommand::LineTo(line) => line.signed_area_relative_to(origin),
            DrawCommand::Arc(svg_arc) => svg_arc.signed_area_relative_to(origin),
            DrawCommand::QuadraticBezier(qbs) => qbs.signed_area_relative_to(origin),
            DrawCommand::CubicBezier(cbs) => cbs.signed_area_relative_to(origin),
        }
    }
}

impl DrawCommand {
    /// Checks whether two commands are approximately equal within [`VERTEX_SNAP_EPSILON`].
    fn approx_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::LineTo(l1), Self::LineTo(l2)) => {
                (l1.from - l2.from).square_length() < VERTEX_SNAP_EPSILON_SQ
                    && (l1.to - l2.to).square_length() < VERTEX_SNAP_EPSILON_SQ
            }
            (Self::QuadraticBezier(q1), Self::QuadraticBezier(q2)) => {
                (q1.from - q2.from).square_length() < VERTEX_SNAP_EPSILON_SQ
                    && (q1.to - q2.to).square_length() < VERTEX_SNAP_EPSILON_SQ
                    && (q1.ctrl - q2.ctrl).square_length() < VERTEX_SNAP_EPSILON_SQ
            }
            (Self::CubicBezier(c1), Self::CubicBezier(c2)) => {
                (c1.from - c2.from).square_length() < VERTEX_SNAP_EPSILON_SQ
                    && (c1.to - c2.to).square_length() < VERTEX_SNAP_EPSILON_SQ
                    && (c1.ctrl1 - c2.ctrl1).square_length() < VERTEX_SNAP_EPSILON_SQ
                    && (c1.ctrl2 - c2.ctrl2).square_length() < VERTEX_SNAP_EPSILON_SQ
            }
            (Self::Arc(a1), Self::Arc(a2)) => {
                (a1.from - a2.from).square_length() < VERTEX_SNAP_EPSILON_SQ
                    && (a1.to - a2.to).square_length() < VERTEX_SNAP_EPSILON_SQ
                    && a1.flags == a2.flags
                    && (a1.radii - a2.radii).square_length() < VERTEX_SNAP_EPSILON_SQ
                    && (a1.x_rotation.radians - a2.x_rotation.radians).abs() < VERTEX_SNAP_EPSILON
            }
            _ => false,
        }
    }
}

impl Shape {
    /// Classifies `point` relative to this filled shape under the given [`FillRule`].
    pub fn contains_point(&self, point: Point, rule: FillRule) -> PointLocation {
        match self.outer.contains_point(point, rule) {
            loc @ (PointLocation::Exterior | PointLocation::Boundary) => loc,
            PointLocation::Interior => {
                for hole in &self.holes {
                    match hole.contains_point(point, rule) {
                        PointLocation::Interior => return PointLocation::Exterior,
                        PointLocation::Boundary => return PointLocation::Boundary,
                        PointLocation::Exterior => {}
                    }
                }
                PointLocation::Interior
            }
        }
    }
}

impl Stroke {
    /// Ensures this stroke has counter-clockwise or counter-clockwise winding.
    fn normalize_direction(&mut self, ccw: bool) {
        let area = self.signed_area();
        if (ccw && area.is_sign_negative()) || (!ccw && area.is_sign_positive()) {
            self.reverse();
        }
    }

    /// Given two curves that are disjoint (strictly do not cross, though they may
    /// touch at vertices), checks their bounding boxes and an interior edge midpoint.
    fn contains_disjoint(&self, rhs: &Stroke) -> bool {
        self.bounding_box().contains_box(&rhs.bounding_box()) && self.contains_non_crossing(rhs)
    }

    /// Checks if `self` encloses `rhs` given that the two curves
    /// are non-crossing (namely, their boundaries do not cross, though they may
    /// touch at vertices).
    fn contains_non_crossing(&self, rhs: &Stroke) -> bool {
        let sample_pt = rhs
            .commands()
            .first()
            .map_or_else(|| rhs.start_point(), |c| c.sample(0.5));

        self.contains_point(sample_pt, FillRule::EvenOdd) == PointLocation::Interior
    }

    /// Checks if `self` strictly contains `rhs`.
    pub fn contains(&self, rhs: &Stroke) -> bool {
        // If the two curves do not intersect, there are three possible scenarios:
        // 1. self strictly lies in rhs
        // 2. rhs strictly lies in self
        // 3. self and rhs are strictly disjoint
        //
        // For (2) to be true:
        // - self and rhs have no intersections
        // - a point in rhs lies in self

        // Fast check first
        self.contains_disjoint(rhs)
            && self
                .commands()
                .iter()
                .flat_map(|cmd_self| {
                    rhs.commands()
                        .iter()
                        .map(move |cmd_rhs| (cmd_self, cmd_rhs))
                })
                .all(|(cmd_self, cmd_rhs)| cmd_self.intersections(cmd_rhs).is_empty())
    }
}

/// A directed edge connecting two topological vertices in the planar boundary arrangement.
struct DirectedEdge {
    from: usize,
    to: usize,
    command: DrawCommand,
    tan_from: Vector,
    tan_to: Vector,
}

/// Raw input to [`strokes_to_shapes`].
struct InputStrokes<'a> {
    strokes: &'a [Stroke],
    fill_rule: FillRule,
}

impl<'a> InputStrokes<'a> {
    fn new(strokes: &'a [Stroke], fill_rule: FillRule) -> Option<Self> {
        if strokes.is_empty() {
            None
        } else {
            Some(Self { strokes, fill_rule })
        }
    }

    /// Attempts the fast path when all strokes are disjoint.
    fn try_fast_path(&self) -> Option<Vec<Shape>> {
        if self.has_intersections() {
            None
        } else {
            Some(self.to_nested_shapes())
        }
    }

    /// If there are no intersections (aside from segments touching), the fast path is valid.
    fn has_intersections(&self) -> bool {
        let commands: Vec<(&DrawCommand, usize, usize, usize)> = self
            .strokes
            .iter()
            .enumerate()
            .flat_map(|(s_idx, stroke)| {
                let s_len = stroke.commands().len();
                stroke
                    .commands()
                    .iter()
                    .enumerate()
                    .map(move |(c_idx, cmd)| (cmd, s_idx, c_idx, s_len))
            })
            .collect();

        if commands.iter().any(|&(cmd, ..)| {
            matches!(cmd, DrawCommand::CubicBezier(cbs) if cbs.self_intersection().is_some())
        }) {
            return true;
        }

        if commands.len() < 2 {
            return false;
        }

        let tree = RTree::bulk_load(
            commands
                .iter()
                .map(|&(cmd, s_idx, c_idx, s_len)| {
                    GeomWithData::new(ObjectRef::new(cmd), (s_idx, c_idx, s_len))
                })
                .collect(),
        );

        for &(cmd_i, s_i, c_i, n_i) in &commands {
            for entry in tree.locate_in_envelope_intersecting(inflated_envelope(cmd_i)) {
                let (s_j, c_j, _) = entry.data;
                if (s_j, c_j) <= (s_i, c_i) {
                    continue;
                }

                let cmd_j: &DrawCommand = entry.geom();
                if s_i == s_j {
                    let intersections = cmd_i.intersections(cmd_j);
                    if intersections.is_empty() {
                        continue;
                    }

                    let forward_adjacent = c_i + 1 == c_j;
                    let reverse_adjacent = c_i == 0 && c_j + 1 == n_i;

                    for (t, u) in intersections {
                        let at_end1_start2 = (t - 1.0).abs() <= PARAM_EPSILON && u <= PARAM_EPSILON;
                        let at_start1_end2 = t <= PARAM_EPSILON && (u - 1.0).abs() <= PARAM_EPSILON;

                        let is_valid_touch = (forward_adjacent && at_end1_start2)
                            || (reverse_adjacent && at_start1_end2);
                        if !is_valid_touch {
                            return true;
                        }
                    }
                } else {
                    let shares_endpoint =
                        [cmd_i.start_point(), cmd_i.end_point()]
                            .into_iter()
                            .any(|p| {
                                (p - cmd_j.start_point()).square_length() <= VERTEX_SNAP_EPSILON_SQ
                                    || (p - cmd_j.end_point()).square_length()
                                        <= VERTEX_SNAP_EPSILON_SQ
                            });
                    if shares_endpoint || !cmd_i.intersections(cmd_j).is_empty() {
                        return true;
                    }
                }
            }
        }

        false
    }

    /// Assuming there are no intersections, arranges the strokes down into shapes.
    fn to_nested_shapes(&self) -> Vec<Shape> {
        if let [outer] = &self.strokes {
            let mut outer = outer.clone();
            outer.normalize_direction(true);
            return vec![Shape {
                outer,
                holes: vec![],
            }];
        }

        let stroke_areas: Vec<f64> = self.strokes.iter().map(Stroke::signed_area).collect();

        let stroke_tree = RTree::bulk_load(
            self.strokes
                .iter()
                .zip(&stroke_areas)
                .enumerate()
                .map(|(idx, (stroke, area))| {
                    GeomWithData::new(ObjectRef::new(stroke), (idx, area.abs()))
                })
                .collect(),
        );

        // Because the curves are disjoint, the parent of `i` is the container with the least area.
        let parents: Vec<Option<usize>> = self
            .strokes
            .iter()
            .zip(&stroke_areas)
            .enumerate()
            .map(|(i, (sub_i, area_i))| {
                let abs_area_i = area_i.abs();

                stroke_tree
                    .locate_in_envelope_intersecting(sub_i.envelope())
                    .filter(|entry| {
                        let (j, abs_area_j) = entry.data;
                        j != i && abs_area_j > abs_area_i && entry.geom().contains_disjoint(sub_i)
                    })
                    .min_by(|a, b| a.data.1.total_cmp(&b.data.1))
                    .map(|entry| entry.data.0)
            })
            .collect();
        drop(stroke_tree);

        #[derive(Copy, Clone, PartialEq, Eq)]
        enum Role {
            Outer,
            Hole,
            Discarded,
        }

        let roles: Vec<Role> = match self.fill_rule {
            FillRule::EvenOdd => parents
                .iter()
                .map(|&parent_i| {
                    let depth =
                        iter::successors(parent_i, |&i| parents.get(i).copied().flatten()).count();
                    if depth.is_multiple_of(2) {
                        Role::Outer
                    } else {
                        Role::Hole
                    }
                })
                .collect(),
            FillRule::NonZero => stroke_areas
                .iter()
                .zip(parents.iter())
                .map(|(&area, &p_i)| {
                    let cumulative_winding =
                        iter::successors(p_i, |&i| parents.get(i).copied().flatten())
                            .map(|i| {
                                if let Some(&area) = stroke_areas.get(i) {
                                    if area.is_sign_positive() { 1 } else { -1 }
                                } else {
                                    0
                                }
                            })
                            .sum::<isize>();
                    let winding_inside =
                        cumulative_winding + if area.is_sign_positive() { 1 } else { -1 };

                    match (cumulative_winding, winding_inside) {
                        (0, _) => Role::Outer,
                        (_, 0) => Role::Hole,
                        _ => Role::Discarded,
                    }
                })
                .collect(),
        };
        drop(stroke_areas);

        // Build the top-down tree
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); self.strokes.len()];
        for (i, p) in parents.iter().enumerate() {
            if let Some(p_idx) = *p
                && let Some(p_children) = children.get_mut(p_idx)
            {
                p_children.push(i);
            }
        }

        // Sort to output pre-order DFS.
        let mut ordered_outers = Vec::with_capacity(self.strokes.len());
        {
            let mut dfs_stack: Vec<usize> = parents
                .iter()
                .enumerate()
                .filter_map(|(i, p)| p.is_none().then_some(i))
                .collect();
            dfs_stack.reverse();

            while let Some(node) = dfs_stack.pop() {
                if roles.get(node).copied() == Some(Role::Outer) {
                    ordered_outers.push(node);
                }
                if let Some(node_children) = children.get(node) {
                    dfs_stack.extend(node_children.iter().rev().copied());
                }
            }
        }
        drop(parents);

        ordered_outers
            .into_iter()
            .filter_map(|i| self.strokes.get(i).map(|s| (i, s)))
            .map(|(i, sub_i)| {
                let mut outer = sub_i.clone();
                outer.normalize_direction(true);

                // Get the direct holes for this outer (e.g. not the hole in a nested donut).
                let mut hole_indices = Vec::new();
                {
                    let mut stack = children.get(i).cloned().unwrap_or_default();
                    while let Some(child_idx) = stack.pop() {
                        match roles.get(child_idx) {
                            Some(Role::Hole) => hole_indices.push(child_idx),
                            Some(Role::Discarded) => {
                                if let Some(grand_children) = children.get(child_idx) {
                                    stack.extend(grand_children);
                                }
                            }
                            Some(Role::Outer) | None => {}
                        }
                    }
                }
                hole_indices.sort_unstable();

                let holes = hole_indices
                    .into_iter()
                    .filter_map(|j| self.strokes.get(j))
                    .cloned()
                    .map(|mut sub_j| {
                        sub_j.normalize_direction(false);
                        sub_j
                    })
                    .collect();

                Shape { outer, holes }
            })
            .collect()
    }

    /// Subdivides all commands at non-endpoint intersections into [`SubdividedSegments::segments`].
    fn subdivide_intersections(self) -> SubdividedSegments {
        let commands: Vec<DrawCommand> = self
            .strokes
            .iter()
            .flat_map(|s| s.commands().iter().copied())
            .collect();

        let mut splits_by_t: Vec<SmallVec<[f64; 2]>> = vec![smallvec![0.0, 1.0]; commands.len()];

        let tree = RTree::bulk_load(
            commands
                .iter()
                .enumerate()
                .map(|(idx, cmd)| GeomWithData::new(ObjectRef::new(cmd), idx))
                .collect(),
        );

        // Use world-space `VERTEX_SNAP_EPSILON` (matching `build_boundary_graph`'s
        // `snap_vertex`) rather than parameter-space `PARAM_EPSILON` so splits in
        // `(VERTEX_SNAP_EPSILON, edge_len * PARAM_EPSILON)` are never dropped while
        // failing to snap to the endpoint.
        let is_interior_split = |cmd: &DrawCommand, t: f64| {
            if !(t > 0.0 && t < 1.0) {
                return false;
            }
            let pt = cmd.sample(t);
            (pt - cmd.start_point()).square_length() >= VERTEX_SNAP_EPSILON_SQ
                && (pt - cmd.end_point()).square_length() >= VERTEX_SNAP_EPSILON_SQ
        };

        for (i, cmd_i) in commands.iter().enumerate() {
            if let DrawCommand::CubicBezier(cbs) = cmd_i
                && let Some((t1, t2)) = cbs.self_intersection()
                && let Some(s) = splits_by_t.get_mut(i)
            {
                if is_interior_split(cmd_i, t1) {
                    s.push(t1);
                }
                if is_interior_split(cmd_i, t2) {
                    s.push(t2);
                }
                // Split the closed self-loop `[t1, t2]` at its midpoint into two open edges so
                // `build_boundary_graph`'s ray cast (which skips `orig_segment` itself) sees the
                // opposite side of the loop.
                let t_mid = f64::midpoint(t1, t2);
                if is_interior_split(cmd_i, t_mid) {
                    s.push(t_mid);
                }
            }
            for entry in tree.locate_in_envelope_intersecting(inflated_envelope(cmd_i)) {
                let j = entry.data;
                if j > i {
                    let cmd_j: &DrawCommand = entry.geom();
                    for (t_i, t_j) in cmd_i.intersections(cmd_j) {
                        if is_interior_split(cmd_i, t_i)
                            && let Some(s) = splits_by_t.get_mut(i)
                        {
                            s.push(t_i);
                        }
                        if is_interior_split(cmd_j, t_j)
                            && let Some(s) = splits_by_t.get_mut(j)
                        {
                            s.push(t_j);
                        }
                    }
                }
            }
        }
        drop(tree);

        let mut segments = Vec::new();
        for (cmd, mut ts) in commands.into_iter().zip(splits_by_t) {
            ts.sort_unstable_by(f64::total_cmp);
            // Collapse only genuinely zero-length spans (both endpoint distance and midpoint
            // distance below `VERTEX_SNAP_EPSILON`), so a self-intersecting cubic loop whose
            // two split parameters map to the same crossing point is never collapsed.
            ts.dedup_by(|b, a| {
                let p_a = cmd.sample(*a);
                (p_a - cmd.sample(*b)).square_length() < VERTEX_SNAP_EPSILON_SQ
                    && (p_a - cmd.sample(f64::midpoint(*a, *b))).square_length()
                        < VERTEX_SNAP_EPSILON_SQ
            });

            segments.extend(
                ts.iter()
                    .zip(ts.iter().skip(1))
                    .map(|(&t_a, &t_b)| cmd.split_range(t_a..t_b)),
            );
        }

        SubdividedSegments {
            fill_rule: self.fill_rule,
            segments,
        }
    }
}

/// Strokes subdivided into segments at any non-endpoint intersections.
struct SubdividedSegments {
    fill_rule: FillRule,
    segments: Vec<DrawCommand>,
}

impl SubdividedSegments {
    /// Builds a directed graph of boundary edges from the given subdivided segments.
    ///
    /// A segment is included in the graph if it is a boundary (namely if one side is filled, the other is not),
    /// and normalized to be CCW (facing the direction of the curve, the left side will be filled).
    ///
    /// If two segments overlap, they overlap completely by way of [InputStrokes::subdivide_intersections] and the duplicate is skipped.
    fn build_boundary_graph(self) -> BoundaryGraph {
        let mut vertex_tree: RTree<GeomWithData<[f64; 2], usize>> = RTree::new();
        let mut edges: Vec<DirectedEdge> = Vec::new();
        let mut adjacency_map: FxHashMap<usize, Vec<usize>> = FxHashMap::default();

        let Some(first_seg) = self.segments.first() else {
            return BoundaryGraph {
                edges,
                adjacency_map,
            };
        };
        let all_bbox = self
            .segments
            .iter()
            .skip(1)
            .map(DrawCommand::bounding_box)
            .fold(first_seg.bounding_box(), |acc, b| acc.union(&b));
        let ray_len = all_bbox.size().length() + RAY_PADDING;

        let mut snap_vertex = |point: Point| {
            let pt = [point.x, point.y];
            if let Some(entry) = vertex_tree
                .locate_within_distance(pt, VERTEX_SNAP_EPSILON_SQ)
                .next()
            {
                entry.data
            } else {
                let idx = vertex_tree.size();
                vertex_tree.insert(GeomWithData::new(pt, idx));
                idx
            }
        };

        for (seg_idx, &orig_segment) in self.segments.iter().enumerate() {
            let mut segment = orig_segment;
            let start = segment.start_point();
            let end = segment.end_point();
            let midpoint = segment.sample(0.5);

            // Skip segments too small to even work with.
            if (end - start).square_length() < VERTEX_SNAP_EPSILON_SQ
                && (midpoint - start).square_length() < VERTEX_SNAP_EPSILON_SQ
            {
                continue;
            }

            let mut orig_reversed = orig_segment;
            orig_reversed.reverse();

            // Cast rays from `midpoint` into the left/right half-planes against all subdivided
            // segments. For `orig_segment` itself (and any coincident duplicate), skip only the
            // trivial ray-origin hit (`u_ray ≈ 0`) rather than the entire segment, so a ray
            // entering the concave side of a curved segment still counts far-side self-crossings.
            let ray_is_filled = |ray_dir: Vector| {
                let ray = LineSegment {
                    from: midpoint,
                    to: midpoint + ray_dir * ray_len,
                };
                let relation = self.segments.iter().enumerate().fold(
                    PointRelation::default(),
                    |mut acc, (idx, other)| {
                        let is_self_or_dup = idx == seg_idx
                            || other.approx_eq(&orig_segment)
                            || other.approx_eq(&orig_reversed);
                        for (t_cmd, u_ray) in other.intersections(&ray) {
                            if is_self_or_dup && u_ray * ray_len <= VERTEX_SNAP_EPSILON {
                                continue;
                            }
                            let curve_tangent = other.tangent(t_cmd);
                            acc.crossings += 1;
                            acc.winding += if ray_dir.cross(curve_tangent).is_sign_positive() {
                                1
                            } else {
                                -1
                            };
                        }
                        acc
                    },
                );
                relation.is_filled(self.fill_rule)
            };

            let tangent = segment.tangent(0.5);
            let normal = segment.normal(0.5);
            let left_dir = (normal + tangent * RAY_SLOPE).normalize();
            let right_dir = (-normal + tangent * RAY_SLOPE).normalize();

            let left_filled = ray_is_filled(left_dir);
            let right_filled = ray_is_filled(right_dir);

            // Not a boundary, fully within or fully outside the filled region.
            if left_filled == right_filled {
                continue;
            }

            // Reversing the segment normalizes the following logic for CCW orientation.
            // After this, left will always be filled.
            if !left_filled && right_filled {
                segment.reverse();
            }
            let from = snap_vertex(segment.start_point());
            let to = snap_vertex(segment.end_point());

            // The act of snapping could create a degenerate segment.
            if from == to && (midpoint - start).square_length() <= VERTEX_SNAP_EPSILON_SQ {
                continue;
            }

            // If two strokes shared any part of an edge, it may already exist as a segment.
            let already_exists = adjacency_map
                .get(&from)
                .into_iter()
                .flatten()
                .filter_map(|&edge_idx| edges.get(edge_idx))
                .any(|e| e.from == from && e.to == to && e.command.approx_eq(&segment));

            if already_exists {
                continue;
            }

            let edge_idx = edges.len();
            edges.push(DirectedEdge {
                from,
                to,
                command: segment,
                tan_from: segment.tangent(0.0),
                tan_to: segment.tangent(1.0),
            });
            adjacency_map.entry(from).or_default().push(edge_idx);
        }

        BoundaryGraph {
            edges,
            adjacency_map,
        }
    }
}

/// Boundary segments (edges) in a directed graph.
struct BoundaryGraph {
    edges: Vec<DirectedEdge>,
    adjacency_map: FxHashMap<usize, Vec<usize>>,
}

impl BoundaryGraph {
    /// Walks the forest of edges to build closed [`Stroke`] loops.
    ///
    /// Starting from some edge, we compare the tangent vectors at joints to find the
    /// next unvisited edge that continues the loop as sharply right as possible.
    /// Every segment is a boundary segment, so this will build a bunch of loops.
    fn extract_boundary_loops(self) -> BoundaryLoops {
        let mut visited = vec![false; self.edges.len()];
        let mut loops = Vec::new();

        for (start_edge_idx, start_edge) in self.edges.iter().enumerate() {
            if visited.get(start_edge_idx).copied() == Some(true) {
                continue;
            }

            let mut current_edge_idx = start_edge_idx;
            let mut loop_cmds: Vec<DrawCommand> = Vec::new();
            let mut loop_edges: Vec<usize> = Vec::new();
            let mut loop_vertices: Vec<usize> = vec![start_edge.from];
            let mut vertex_positions: FxHashMap<usize, usize> =
                FxHashMap::from_iter(iter::once((start_edge.from, 0)));

            loop {
                if let Some(v) = visited.get_mut(current_edge_idx) {
                    *v = true;
                }
                let Some(current_edge) = self.edges.get(current_edge_idx) else {
                    break;
                };
                loop_cmds.push(current_edge.command);
                loop_edges.push(current_edge_idx);
                let next_vertex = current_edge.to;

                // Whenever the walk revisits a vertex on the active stack, extract it.
                if let Some(&cycle_start) = vertex_positions.get(&next_vertex) {
                    let cycle_cmds: Vec<DrawCommand> = loop_cmds.drain(cycle_start..).collect();
                    loop_edges.truncate(cycle_start);
                    for v in loop_vertices.drain((cycle_start + 1)..) {
                        vertex_positions.remove(&v);
                    }
                    let start_point = cycle_cmds
                        .first()
                        .map_or(Point::zero(), DrawCommand::start_point);
                    loops.push(Stroke::new(start_point, cycle_cmds, None));
                    if cycle_start == 0 {
                        break;
                    }
                } else {
                    vertex_positions.insert(next_vertex, loop_cmds.len());
                    loop_vertices.push(next_vertex);
                }

                // Use the tangent of the edge currently entering `next_vertex` on the active stack.
                let Some(tan_to) = loop_edges
                    .last()
                    .and_then(|&idx| self.edges.get(idx))
                    .map(|e| e.tan_to)
                else {
                    break;
                };
                let outgoing_candidates = self.adjacency_map.get(&next_vertex);

                // Find the unvisited outgoing edge with the tightest rightward turn
                let best_next = outgoing_candidates
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|&next_idx| visited.get(next_idx).copied() != Some(true))
                    .filter_map(|next_idx| {
                        let tan_from = self.edges.get(next_idx)?.tan_from;
                        let angle = tan_to.cross(tan_from).atan2(tan_to.dot(tan_from));
                        Some((angle, next_idx))
                    })
                    .min_by(|(angle_a, _), (angle_b, _)| angle_a.total_cmp(angle_b))
                    .map(|(_, next_idx)| next_idx);

                match best_next {
                    Some(next_idx) => {
                        current_edge_idx = next_idx;
                    }
                    None => {
                        break;
                    }
                }
            }
        }

        BoundaryLoops::new(loops)
    }
}

/// Closed, non-crossing boundary loops partitioned into outers and holes.
struct BoundaryLoops {
    outers: Vec<(Stroke, f64)>,
    holes: Vec<(Stroke, f64)>,
}

impl BoundaryLoops {
    /// Partitions boundary loops into outers (positive area) and holes (negative area),
    /// discarding any loops smaller than [`MIN_LOOP_AREA`].
    fn new(loops: Vec<Stroke>) -> Self {
        let (outers, holes): (Vec<_>, Vec<_>) = loops
            .into_iter()
            .map(|stroke| {
                let area = stroke.signed_area();
                (stroke, area)
            })
            .filter(|(_, area)| area.abs() >= MIN_LOOP_AREA)
            .partition(|(_, area)| area.is_sign_positive());

        Self { outers, holes }
    }

    /// Classifies holes into their parent outers, then builds [`Shape`]s from them.
    fn into_shapes(self) -> Vec<Shape> {
        if self.holes.is_empty() || self.outers.is_empty() {
            return self
                .outers
                .into_iter()
                .map(|(outer, _)| Shape {
                    outer,
                    holes: Vec::new(),
                })
                .collect();
        }

        let outer_tree = RTree::bulk_load(
            self.outers
                .iter()
                .enumerate()
                .map(|(idx, (outer, area))| GeomWithData::new(ObjectRef::new(outer), (idx, *area)))
                .collect(),
        );

        let mut holes_by_outer: Vec<Vec<Stroke>> = vec![Vec::new(); self.outers.len()];

        for (hole, hole_area) in self.holes {
            let hole_area_abs = hole_area.abs();

            let containing_outer = outer_tree
                .locate_in_envelope_intersecting(hole.envelope())
                .filter(|entry| {
                    let (_, outer_area) = entry.data;
                    outer_area >= hole_area_abs && entry.geom().contains_non_crossing(&hole)
                })
                .min_by(|a, b| a.data.1.total_cmp(&b.data.1));

            if let Some(entry) = containing_outer
                && let Some(holes) = holes_by_outer.get_mut(entry.data.0)
            {
                holes.push(hole);
            }
        }
        drop(outer_tree);

        self.outers
            .into_iter()
            .zip(holes_by_outer)
            .map(|((outer, _), holes)| Shape { outer, holes })
            .collect()
    }
}

/// Simplifies closed paths into [`Shape`]s.
pub fn strokes_to_shapes(closed_paths: &[Stroke], fill_rule: FillRule) -> Vec<Shape> {
    let Some(input) = InputStrokes::new(closed_paths, fill_rule) else {
        return vec![];
    };

    if let Some(shapes) = input.try_fast_path() {
        return shapes;
    }

    // Staged native curve planar arrangement pipeline for intersecting geometry.
    input
        .subdivide_intersections()
        .build_boundary_graph()
        .extract_boundary_loops()
        .into_shapes()
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};

    use super::*;
    use crate::{
        geom::primitives::{Box2D, Point, Transform, point, vector},
        turtle::elements::{
            FillRule, Stroke,
            test_generators::{
                circle_stroke_at, coord, fill_rule, point_in, poly_stroke, rect_in, rect_stroke,
                simple_polygon_stroke,
            },
        },
    };

    const POLY_BOUNDS: Box2D = Box2D::new(Point::new(-20.0, -20.0), Point::new(20.0, 20.0));

    /// Reference point-in-fill membership evaluated directly from raw input strokes.
    /// Returns `None` if `probe` lies on the boundary of any stroke.
    fn raw_strokes_filled(strokes: &[Stroke], probe: Point, rule: FillRule) -> Option<bool> {
        let mut winding = 0_i32;
        let mut crossings = 0_usize;
        for stroke in strokes {
            let relationship = stroke.point_relationship(probe);
            if relationship.on_boundary {
                return None;
            }
            winding += relationship.winding;
            crossings += relationship.crossings;
        }
        Some(match rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => crossings % 2 == 1,
        })
    }

    /// Point-in-shapes membership for simplified `Shape`s.
    /// Returns `None` if `probe` lies on any outer or hole boundary.
    fn shapes_filled(shapes: &[Shape], probe: Point) -> Option<bool> {
        let mut inside = false;
        for shape in shapes {
            match shape.contains_point(probe, FillRule::EvenOdd) {
                PointLocation::Boundary => return None,
                PointLocation::Interior => inside = true,
                PointLocation::Exterior => {}
            }
        }
        Some(inside)
    }

    fn total_filled_area(shapes: &[Shape]) -> f64 {
        shapes
            .iter()
            .map(|shape| {
                shape.outer.signed_area() + shape.holes.iter().map(Stroke::signed_area).sum::<f64>()
            })
            .sum()
    }

    fn near_any_boundary(strokes: &[Stroke], probe: Point, margin: f64) -> bool {
        strokes.iter().any(|stroke| {
            stroke.commands().iter().any(|cmd| match cmd {
                DrawCommand::LineTo(line) => (line.closest_point(probe) - probe).length() < margin,
                _ => (0..=16).any(|i| (cmd.sample(f64::from(i) / 16.0) - probe).length() < margin),
            })
        })
    }

    #[hegel::test]
    fn stroke_contains_point_geometric_invariants(tc: TestCase) {
        const PROBE_BOUNDS: Box2D = Box2D::new(Point::new(-25.0, -25.0), Point::new(25.0, 25.0));

        let stroke = tc.draw(simple_polygon_stroke(POLY_BOUNDS));
        let rule = tc.draw(fill_rule());
        let bbox = stroke.bounding_box();

        // Points strictly outside the bounding box are always Exterior.
        assert_eq!(
            stroke.contains_point(bbox.max + vector(1.0, 1.0), rule),
            PointLocation::Exterior
        );
        assert_eq!(
            stroke.contains_point(bbox.min - vector(1.0, 1.0), rule),
            PointLocation::Exterior
        );

        // Midpoints of line commands lie on the Boundary.
        for cmd in stroke.commands() {
            assert_eq!(
                stroke.contains_point(cmd.sample(0.5), rule),
                PointLocation::Boundary
            );
        }

        // Reversal, translation, and uniform scaling preserve Interior/Exterior classification.
        let probe = tc.draw(point_in(PROBE_BOUNDS));
        tc.assume(!near_any_boundary(
            std::slice::from_ref(&stroke),
            probe,
            0.05,
        ));
        let base_location = stroke.contains_point(probe, rule);
        assert_ne!(base_location, PointLocation::Boundary);

        let mut reversed = stroke.clone();
        reversed.reverse();
        assert_eq!(reversed.contains_point(probe, rule), base_location);

        let dx = tc.draw(coord(-50.0, 50.0));
        let dy = tc.draw(coord(-50.0, 50.0));
        let scale = tc.draw(coord(0.25, 4.0));
        let transform = Transform::scale(scale, scale).then_translate(vector(dx, dy));
        let mut transformed = stroke.clone();
        transformed.transform(&transform);
        let transformed_probe = transform.transform_point(probe);
        assert_eq!(
            transformed.contains_point(transformed_probe, rule),
            base_location
        );
    }

    #[hegel::test]
    fn strokes_to_shapes_preserves_membership_and_winding(tc: TestCase) {
        const PROBE_BOUNDS: Box2D = Box2D::new(Point::new(-22.0, -22.0), Point::new(22.0, 22.0));

        let count = tc.draw(gs::integers::<usize>().min_value(1).max_value(3));
        let mut strokes = Vec::with_capacity(count);
        for _ in 0..count {
            let mut stroke = if tc.draw(gs::booleans()) {
                // Quantize to 0.1 grid so distinct edges stay well above VERTEX_SNAP_EPSILON (1e-7)
                // while still exercising collinear overlaps, T-junctions, and thin strips.
                let x0 =
                    f64::from(tc.draw(gs::integers::<i32>().min_value(-200).max_value(180))) * 0.1;
                let y0 =
                    f64::from(tc.draw(gs::integers::<i32>().min_value(-200).max_value(180))) * 0.1;
                let width =
                    f64::from(tc.draw(gs::integers::<i32>().min_value(5).max_value(100))) * 0.1;
                let height =
                    f64::from(tc.draw(gs::integers::<i32>().min_value(5).max_value(100))) * 0.1;
                rect_stroke(Box2D::new(point(x0, y0), point(x0 + width, y0 + height)))
            } else {
                // Quantize polygon vertices to the same 0.1 grid as rectangles to avoid
                // sub-VERTEX_SNAP_EPSILON collinear near-duplicates.
                let stroke = tc.draw(simple_polygon_stroke(POLY_BOUNDS));
                let pts: Vec<Point> = stroke
                    .commands()
                    .iter()
                    .map(|c| {
                        let p = c.start_point();
                        point((p.x * 10.0).round() * 0.1, (p.y * 10.0).round() * 0.1)
                    })
                    .collect();
                let quantized = poly_stroke(&pts);
                tc.assume(
                    quantized
                        .commands()
                        .iter()
                        .all(|c| (c.end_point() - c.start_point()).length() >= 0.1)
                        && quantized.signed_area().abs() >= 0.05,
                );
                quantized
            };
            if tc.draw(gs::booleans()) {
                stroke.reverse();
            }
            strokes.push(stroke);
        }
        let rule = tc.draw(fill_rule());

        let shapes = strokes_to_shapes(&strokes, rule);

        // Winding orientation invariants: outers CCW (> 0), holes CW (< 0).
        for shape in &shapes {
            assert!(
                shape.outer.signed_area() > 0.0,
                "outer contour must be CCW (positive area), got {}",
                shape.outer.signed_area()
            );
            for hole in &shape.holes {
                assert!(
                    hole.signed_area() < 0.0,
                    "hole contour must be CW (negative area), got {}",
                    hole.signed_area()
                );
            }
        }

        // Point-membership equivalence against raw input strokes.
        for _ in 0..16 {
            let probe = tc.draw(point_in(PROBE_BOUNDS));
            if near_any_boundary(&strokes, probe, 0.05) {
                continue;
            }
            if let (Some(expected), Some(actual)) = (
                raw_strokes_filled(&strokes, probe, rule),
                shapes_filled(&shapes, probe),
            ) {
                assert_eq!(
                    actual, expected,
                    "fill mismatch at {probe:?} under {rule:?}: expected {expected}, got {actual}"
                );
            }
        }
    }

    #[hegel::test]
    fn fast_path_matches_general_planarization(tc: TestCase) {
        // Generate nested or disjoint axis-aligned rectangles so the non-crossing fast path triggers.
        let mut strokes = Vec::new();
        let outer_rect = tc.draw(rect_in(POLY_BOUNDS, 6.0));
        let mut outer = rect_stroke(outer_rect);
        if tc.draw(gs::booleans()) {
            outer.reverse();
        }
        strokes.push(outer);

        if tc.draw(gs::booleans()) {
            let mut inner = rect_stroke(outer_rect.inflate(-1.0, -1.0));
            if tc.draw(gs::booleans()) {
                inner.reverse();
            }
            strokes.push(inner);

            if tc.draw(gs::booleans()) {
                let mut island = rect_stroke(outer_rect.inflate(-2.0, -2.0));
                if tc.draw(gs::booleans()) {
                    island.reverse();
                }
                strokes.push(island);
            }
        }

        if tc.draw(gs::booleans()) {
            let sibling_rect = Box2D::new(
                point(outer_rect.max.x + 2.0, outer_rect.min.y),
                point(outer_rect.max.x + 6.0, outer_rect.min.y + 4.0),
            );
            let mut sibling = rect_stroke(sibling_rect);
            if tc.draw(gs::booleans()) {
                sibling.reverse();
            }
            strokes.push(sibling);
        }

        let rule = tc.draw(fill_rule());
        let fast_shapes = InputStrokes::new(&strokes, rule)
            .unwrap()
            .try_fast_path()
            .expect("non-crossing rectangles should take fast path");

        let slow_shapes = InputStrokes::new(&strokes, rule)
            .unwrap()
            .subdivide_intersections()
            .build_boundary_graph()
            .extract_boundary_loops()
            .into_shapes();

        assert!(
            (total_filled_area(&fast_shapes) - total_filled_area(&slow_shapes)).abs() < 1e-4,
            "fast path area {} != general path area {}",
            total_filled_area(&fast_shapes),
            total_filled_area(&slow_shapes)
        );

        let probe_bounds = Box2D::new(
            point(outer_rect.min.x - 2.0, outer_rect.min.y - 2.0),
            point(outer_rect.max.x + 8.0, outer_rect.max.y + 2.0),
        );
        for _ in 0..12 {
            let probe = tc.draw(point_in(probe_bounds));
            if let (Some(fast_inside), Some(slow_inside)) = (
                shapes_filled(&fast_shapes, probe),
                shapes_filled(&slow_shapes, probe),
            ) {
                assert_eq!(
                    fast_inside, slow_inside,
                    "fast vs general mismatch at {probe:?} under {rule:?}"
                );
            }
        }
    }

    /// Measure-zero regression seed: horizontal ray along `y == r` touching a circle's top apex
    /// tangentially must not count as a crossing.
    #[test]
    fn contains_point_circle_apex_tangency() {
        let circle = circle_stroke_at(Point::zero(), 5.0);
        assert_eq!(
            circle.contains_point(point(-8.0, 5.0), FillRule::EvenOdd),
            PointLocation::Exterior
        );
        assert_eq!(
            circle.contains_point(point(-8.0, 5.0), FillRule::NonZero),
            PointLocation::Exterior
        );
    }

    #[test]
    fn near_coincident_collinear_vertices_preserve_fill() {
        // Two triangles sharing x = 0 whose bottom vertices are ~9.6e-7 apart —
        // larger than VERTEX_SNAP_EPSILON (1e-7) but smaller than edge_len * PARAM_EPSILON (3e-6).
        let small = poly_stroke(&[
            point(0.0, -1.999_999_038_028_298_4),
            point(1.0, 0.0),
            point(0.0, 0.0),
        ]);
        let large = poly_stroke(&[point(0.0, -2.0), point(3.0, 0.0), point(0.0, 1.0)]);

        for rule in [FillRule::EvenOdd, FillRule::NonZero] {
            let shapes = strokes_to_shapes(&[small.clone(), large.clone()], rule);
            assert!(
                shapes.iter().any(
                    |s| s.contains_point(Point::new(2.0, 0.0), FillRule::EvenOdd)
                        == PointLocation::Interior
                ),
                "probe (2.0, 0.0) should be filled under {rule:?}; shapes={shapes:?}"
            );
        }
    }

    #[test]
    fn thin_wedge_side_ray_preserves_boundary_edge() {
        // Two triangles meeting at (0, 0) whose edges pass ~9.6e-8 apart at y = 0.5
        // (closer than VERTEX_SNAP_EPSILON = 1e-7).
        let right_tri = poly_stroke(&[
            point(0.0, 0.0),
            point(1.0, 0.0),
            point(3.852_765_075_862_408e-6, 20.0),
        ]);
        let left_tri = poly_stroke(&[point(0.0, -1.0), point(0.0, 1.0), point(-2.0, 0.0)]);

        for rule in [FillRule::EvenOdd, FillRule::NonZero] {
            let shapes = strokes_to_shapes(&[right_tri.clone(), left_tri.clone()], rule);
            assert!(
                shapes.iter().any(
                    |s| s.contains_point(Point::new(-1.0, 0.0), FillRule::EvenOdd)
                        == PointLocation::Interior
                ),
                "probe (-1.0, 0.0) should be filled under {rule:?}; shapes={shapes:?}"
            );
        }
    }

    #[test]
    fn tall_axis_aligned_rect_planarizes_full_area() {
        // Every edge has zero width or height (`Box2D::is_empty()`), so using `Box2D::union`
        // dropped the vertical edges and produced a ray too short to reach y = 16.
        let rect = rect_stroke(Box2D::new(point(0.0, 0.0), point(6.0, 16.0)));
        let shapes = InputStrokes::new(&[rect], FillRule::EvenOdd)
            .unwrap()
            .subdivide_intersections()
            .build_boundary_graph()
            .extract_boundary_loops()
            .into_shapes();
        let area: f64 = shapes.iter().map(|s| s.outer.signed_area()).sum();
        assert!((area - 96.0).abs() < 1e-6, "expected area 96, got {area}");
    }

    #[test]
    fn hole_touching_outer_at_single_vertex_is_preserved() {
        // Inner triangle touches outer triangle at their shared start vertex (0, 0).
        let outer = poly_stroke(&[
            point(-2.0, 0.0),
            point(0.0, 0.0),
            point(2.0, 0.0),
            point(0.0, 5.0),
        ]);
        let hole = poly_stroke(&[point(0.0, 0.0), point(1.0, 1.0), point(-1.0, 2.0)]);

        let shapes = strokes_to_shapes(&[outer, hole], FillRule::EvenOdd);
        let [shape] = shapes.as_slice() else {
            panic!("expected 1 shape, got {}", shapes.len());
        };
        assert_eq!(shape.holes.len(), 1);
        assert_eq!(
            shape.contains_point(Point::new(0.0, 1.0), FillRule::EvenOdd),
            PointLocation::Exterior
        );
    }

    #[test]
    fn overlapping_diamonds_sharing_only_vertices_cut_evenodd_hole() {
        // Two diamonds overlapping in the middle while touching only at (-9.375, 0) and (1, 0).
        // `has_intersections` must detect shared endpoints so `try_fast_path` doesn't skip planarization.
        let d1 = poly_stroke(&[
            point(0.0, -2.0),
            point(1.0, 0.0),
            point(0.0, 1.0),
            point(-9.375, 0.0),
        ]);
        let d2 = poly_stroke(&[
            point(-9.375, 0.0),
            point(0.0, -1.0),
            point(1.0, 0.0),
            point(0.0, 2.0),
        ]);

        let shapes = strokes_to_shapes(&[d1, d2], FillRule::EvenOdd);
        assert!(
            shapes.iter().all(
                |s| s.contains_point(Point::new(0.0, 0.0), FillRule::EvenOdd)
                    == PointLocation::Exterior
            ),
            "overlap at (0, 0) should be unfilled under EvenOdd; shapes={shapes:?}"
        );
    }

    #[test]
    fn collinear_rect_edges_one_ulp_apart_are_subdivided() {
        // Two 0.1-grid rectangles whose right edges are -9.4 + 2.7 = -6.7 and
        // -12.5 + 5.8 = -6.699999999999999 (1 ULP apart).
        let rect = |x0: f64, y0: f64, x1: f64, y1: f64| {
            let start = Point::new(x0, y0);
            let pts = [
                start,
                Point::new(x1, y0),
                Point::new(x1, y1),
                Point::new(x0, y1),
            ];
            let cmds = pts
                .iter()
                .zip(pts.iter().cycle().skip(1))
                .take(pts.len())
                .map(|(&from, &to)| DrawCommand::LineTo(LineSegment { from, to }))
                .collect();
            Stroke::new(start, cmds, None)
        };
        let r1 = rect(-9.4, 0.1, -9.4 + 2.7, 0.1 + 0.5);
        let r2 = rect(-12.5, -0.1, -12.5 + 5.8, -0.1 + 0.5);

        let shapes = strokes_to_shapes(&[r1, r2], FillRule::EvenOdd);
        assert!(
            shapes.iter().any(
                |s| s.contains_point(Point::new(-7.0, 0.0), FillRule::EvenOdd)
                    == PointLocation::Interior
            ),
            "probe (-7.0, 0.0) should be filled under EvenOdd; shapes={shapes:?}"
        );
    }

    #[hegel::test]
    fn self_intersecting_cubic_strokes_preserve_membership_and_winding(tc: TestCase) {
        use core::f64::consts::TAU;

        use crate::geom::{
            curves::CubicBezierSegment,
            primitives::Angle,
            traits::{ParamCurve, Transformable},
        };

        // Construct a general-position self-intersecting cubic loop by planting `(t1, t2)` via
        // linear solve for `ctrl2` (or `ctrl1`) so `B(t1) == B(t2)`, then closing `to -> from`.
        let t1 = tc.draw(coord(0.12, 0.42));
        let t2 = tc.draw(coord(t1 + 0.18, 0.88));
        let half_base = tc.draw(coord(0.8, 6.0));
        let peak_x = tc.draw(coord(-4.0, 4.0));
        let peak_y = tc.draw(coord(1.5, 8.0));
        let from = point(-half_base, 0.0);
        let to = point(half_base, 0.0);
        let other = point(peak_x, peak_y);

        let w0 = |t: f64| (1.0 - t).powi(3);
        let w1 = |t: f64| 3.0 * (1.0 - t).powi(2) * t;
        let w2 = |t: f64| 3.0 * (1.0 - t) * t.powi(2);
        let w3 = |t: f64| t.powi(3);
        let dw1 = w1(t2) - w1(t1);
        let dw2 = w2(t2) - w2(t1);
        let base_cbs = if dw2.abs() >= dw1.abs() {
            let rhs = (from - Point::zero()) * (w0(t1) - w0(t2))
                + (other - Point::zero()) * (w1(t1) - w1(t2))
                + (to - Point::zero()) * (w3(t1) - w3(t2));
            CubicBezierSegment {
                from,
                ctrl1: other,
                ctrl2: Point::zero() + rhs / dw2,
                to,
            }
        } else {
            let rhs = (from - Point::zero()) * (w0(t1) - w0(t2))
                + (other - Point::zero()) * (w2(t1) - w2(t2))
                + (to - Point::zero()) * (w3(t1) - w3(t2));
            CubicBezierSegment {
                from,
                ctrl1: Point::zero() + rhs / dw1,
                ctrl2: other,
                to,
            }
        };

        // Apply arbitrary rotation, scale, and translation so axes and coordinates aren't aligned.
        let rot = Angle::radians(tc.draw(coord(0.0, TAU)));
        let sx = tc.draw(coord(0.5, 2.5));
        let sy = tc.draw(coord(0.5, 2.5));
        let tx = tc.draw(coord(-15.0, 15.0));
        let ty = tc.draw(coord(-15.0, 15.0));
        let xform = Transform::scale(sx, sy)
            .then_rotate(rot)
            .then_translate(vector(tx, ty));
        let loop_cbs = base_cbs.transformed(&xform);

        let Some((st1, st2)) = loop_cbs.self_intersection() else {
            return;
        };
        let crossing = loop_cbs.sample(st1);
        let loop_mid = loop_cbs.sample(f64::midpoint(st1, st2));
        // Keep the crossing and loop well-separated from endpoints and above `VERTEX_SNAP_EPSILON`.
        let chord = LineSegment {
            from: loop_cbs.to,
            to: loop_cbs.from,
        };
        tc.assume(
            (loop_mid - crossing).length() >= 0.25
                && (crossing - loop_cbs.from).length() >= 0.25
                && (crossing - loop_cbs.to).length() >= 0.25
                && (chord.closest_point(crossing) - crossing).length() >= 0.15
                && loop_cbs.intersections(&chord).len() <= 2,
        );

        let mut stroke = Stroke::new(
            loop_cbs.from,
            vec![
                DrawCommand::CubicBezier(loop_cbs),
                DrawCommand::LineTo(chord),
            ],
            None,
        );
        if tc.draw(gs::booleans()) {
            stroke.reverse();
        }
        let strokes = vec![stroke];
        let rule = tc.draw(fill_rule());

        let shapes = strokes_to_shapes(&strokes, rule);
        assert!(
            !shapes.is_empty(),
            "self-intersecting cubic must produce planarized shapes under {rule:?}"
        );

        for shape in &shapes {
            assert!(
                shape.outer.signed_area() > 0.0,
                "outer contour must be CCW, got {}",
                shape.outer.signed_area()
            );
            for hole in &shape.holes {
                assert!(
                    hole.signed_area() < 0.0,
                    "hole contour must be CW, got {}",
                    hole.signed_area()
                );
            }
        }

        // Targeted probes inside the self-loop, inside the chord pocket, and random bbox probes.
        let bbox = strokes
            .first()
            .expect("non-empty strokes")
            .bounding_box()
            .inflate(1.0, 1.0);
        let mut probes = vec![
            crossing.lerp(loop_mid, 0.5),
            crossing.lerp(chord.sample(0.5), 0.5),
        ];
        for _ in 0..12 {
            probes.push(tc.draw(point_in(bbox)));
        }

        for probe in probes {
            if near_any_boundary(&strokes, probe, 0.05) {
                continue;
            }
            if let (Some(expected), Some(actual)) = (
                raw_strokes_filled(&strokes, probe, rule),
                shapes_filled(&shapes, probe),
            ) {
                assert_eq!(
                    actual, expected,
                    "self-intersecting cubic fill mismatch at {probe:?} under {rule:?}: expected {expected}, got {actual}, cbs={loop_cbs:?}"
                );
            }
        }
    }
}
