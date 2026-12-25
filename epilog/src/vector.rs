use std::cmp::Ordering;

use svg2star::{
    geom::flatten::Flatten,
    turtle::{
        Turtle,
        elements::{DrawCommand, RasterImage, Shape, Stroke},
    },
};

use crate::{Dot, DotBox, mm_to_dots};

#[derive(Debug)]
pub enum FlattenedVectorCommand {
    MoveTo(i32, i32),
    LineTo(i32, i32),
}

/// Horizontal span inside a filled polygon in device-dot coordinates.
#[derive(Debug)]
pub struct FillSpan {
    pub y: i32,
    pub x_left: i32,
    pub x_right: i32,
}

/// An ordered list of spans to be filled with a rough bounding box.
#[derive(Debug)]
pub struct RasterFill {
    pub bbox: DotBox,
    pub spans: Vec<FillSpan>,
}

/// Collects flattened stroke commands for a vector layer.
#[derive(Debug)]
pub struct VectorSnippetTurtle {
    dpi: u32,
    tolerance: f64,
    stroke_cmds: Vec<FlattenedVectorCommand>,
    fill_polygons: Vec<RasterFill>,
}

impl VectorSnippetTurtle {
    pub fn new(dpi: u32, tolerance: f64) -> Self {
        Self {
            dpi,
            tolerance,
            stroke_cmds: Vec::new(),
            fill_polygons: Vec::new(),
        }
    }

    fn mm_to_dots(&self, mm: f64) -> f64 {
        mm_to_dots(mm, self.dpi)
    }

    pub fn into_strokes_and_fills(self) -> (Vec<FlattenedVectorCommand>, Vec<RasterFill>) {
        (self.stroke_cmds, self.fill_polygons)
    }
}

impl Turtle for VectorSnippetTurtle {
    fn begin(&mut self) {}
    fn end(&mut self) {}
    fn image(&mut self, _image: RasterImage) {}

    fn stroke(&mut self, stroke: Stroke) {
        let start = stroke.start_point();
        let x = self.mm_to_dots(start.x) as i32;
        let y = self.mm_to_dots(start.y) as i32;
        self.stroke_cmds.push(FlattenedVectorCommand::MoveTo(x, y));
        let dpi = self.dpi;

        for command in stroke.into_commands() {
            match command {
                DrawCommand::LineTo(line) => {
                    let x = self.mm_to_dots(line.to.x) as i32;
                    let y = self.mm_to_dots(line.to.y) as i32;
                    self.stroke_cmds.push(FlattenedVectorCommand::LineTo(x, y));
                }
                DrawCommand::Arc(svg_arc) => {
                    self.stroke_cmds.extend(
                        svg_arc
                            .to_arc()
                            .flattened(self.tolerance)
                            .into_iter()
                            .map(|to| {
                                let x = mm_to_dots(to.x, dpi) as i32;
                                let y = mm_to_dots(to.y, dpi) as i32;
                                FlattenedVectorCommand::LineTo(x, y)
                            }),
                    );
                }
                DrawCommand::CubicBezier(cbs) => {
                    self.stroke_cmds
                        .extend(cbs.flattened(self.tolerance).into_iter().map(|to| {
                            let x = mm_to_dots(to.x, dpi) as i32;
                            let y = mm_to_dots(to.y, dpi) as i32;
                            FlattenedVectorCommand::LineTo(x, y)
                        }));
                }
                DrawCommand::QuadraticBezier(qbs) => {
                    self.stroke_cmds
                        .extend(qbs.flattened(self.tolerance).into_iter().map(|to| {
                            let x = mm_to_dots(to.x, dpi) as i32;
                            let y = mm_to_dots(to.y, dpi) as i32;
                            FlattenedVectorCommand::LineTo(x, y)
                        }));
                }
            }
        }
    }

    fn fill(&mut self, polygon: Shape) {
        let tolerance = self.tolerance;

        // Overall bounding box for this polygon
        let mut bbox = polygon.outer.bounding_box();
        for hole in &polygon.holes {
            bbox = bbox.union(&hole.bounding_box());
        }

        let bbox_in_device_dots = DotBox::new(
            Dot::new(
                self.mm_to_dots(bbox.min.x).floor() as i32,
                self.mm_to_dots(bbox.min.y).floor() as i32,
            ),
            Dot::new(
                self.mm_to_dots(bbox.max.x).ceil() as i32,
                self.mm_to_dots(bbox.max.y).ceil() as i32,
            ),
        );
        // An even-odd scanline correctly handles outer + holes when combined.
        let subpath_points: Vec<Vec<(f64, f64)>> = std::iter::once(polygon.outer)
            .chain(polygon.holes)
            .map(|subpath| {
                let start = subpath.start_point();
                let mut points = vec![(self.mm_to_dots(start.x), self.mm_to_dots(start.y))];
                for command in subpath.commands() {
                    match command {
                        DrawCommand::LineTo(line) => {
                            points.push((self.mm_to_dots(line.to.x), self.mm_to_dots(line.to.y)));
                        }
                        DrawCommand::Arc(svg_arc) => {
                            points.extend(
                                svg_arc
                                    .to_arc()
                                    .flattened(tolerance)
                                    .into_iter()
                                    .map(|pt| (self.mm_to_dots(pt.x), self.mm_to_dots(pt.y))),
                            );
                        }
                        DrawCommand::CubicBezier(cbs) => {
                            points.extend(
                                cbs.flattened(tolerance)
                                    .into_iter()
                                    .map(|pt| (self.mm_to_dots(pt.x), self.mm_to_dots(pt.y))),
                            );
                        }
                        DrawCommand::QuadraticBezier(qbs) => {
                            points.extend(
                                qbs.flattened(tolerance)
                                    .into_iter()
                                    .map(|pt| (self.mm_to_dots(pt.x), self.mm_to_dots(pt.y))),
                            );
                        }
                    }
                }
                points
            })
            .collect();

        let spans = polygon_spans(&subpath_points);
        if !spans.is_empty() {
            self.fill_polygons.push(RasterFill {
                bbox: bbox_in_device_dots,
                spans,
            });
        }
    }
}

/// Computes the raster fill spans for a polygon using the even-odd rule.
///
/// Returned list of [`FillSpan`]s is y-sorted.
fn polygon_spans(subpaths: &[Vec<(f64, f64)>]) -> Vec<FillSpan> {
    let mut result = Vec::new();

    let mut y_values = subpaths.iter().flat_map(|sp| sp.iter().map(|&(_, y)| y));
    let (y_min, y_max) = match y_values.next() {
        Some(first) => y_values.fold((first, first), |(min, max), y| (min.min(y), max.max(y))),
        None => return result,
    };

    // All edges including implicit closing edges.
    let edges_it = subpaths.iter().flat_map(|subpath| {
        subpath
            .iter()
            .copied()
            .zip(subpath.iter().copied().cycle().skip(1))
    });

    let y_min_int = y_min.floor() as i32;
    let y_max_int = y_max.ceil() as i32;
    let mut x_crossings = Vec::new();

    for y in y_min_int..=y_max_int {
        let y_f = f64::from(y);

        // x at which polygon edges cross a horizontal line at `y`
        // TODO: there's probably some optimal data structure for arranging the edges...like an interval tree
        x_crossings.clear();
        x_crossings.extend(edges_it.clone().filter_map(|((x1, y1), (x2, y2))| {
            let (edge_min_y, edge_max_y) = match y1.partial_cmp(&y2) {
                Some(Ordering::Less) => (y1, y2),
                Some(Ordering::Greater) => (y2, y1),
                _ => return None, // Horizontal edges
            };
            // Half-open interval [edge_min_y, edge_max_y) to avoid double-counting shared vertices (?).
            if y_f < edge_min_y || y_f >= edge_max_y {
                return None;
            }
            Some(x1 + (y_f - y1) * (x2 - x1) / (y2 - y1))
        }));
        x_crossings.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));

        for &[left, right] in x_crossings.as_chunks::<2>().0 {
            let x_l = left.round() as i32;
            let x_r = right.round() as i32;
            if x_l != x_r {
                result.push(FillSpan {
                    y,
                    x_left: x_l,
                    x_right: x_r,
                });
            }
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};

    use super::*;

    #[hegel::test]
    fn polygon_spans_rectangle_invariants(tc: TestCase) {
        let x1 = tc.draw(gs::integers::<i32>().min_value(-100).max_value(100));
        let y1 = tc.draw(gs::integers::<i32>().min_value(-100).max_value(100));
        let w = tc.draw(gs::integers::<i32>().min_value(1).max_value(80));
        let h = tc.draw(gs::integers::<i32>().min_value(1).max_value(80));
        let x2 = x1 + w;
        let y2 = y1 + h;

        let rect = vec![
            (f64::from(x1), f64::from(y1)),
            (f64::from(x2), f64::from(y1)),
            (f64::from(x2), f64::from(y2)),
            (f64::from(x1), f64::from(y2)),
        ];
        let spans = polygon_spans(&[rect]);

        // Exact half-open scanline coverage [y1, y2) with span [x1, x2].
        assert_eq!(spans.len(), h as usize);
        for (idx, span) in spans.iter().enumerate() {
            assert_eq!(span.y, y1 + idx as i32);
            assert_eq!(span.x_left, x1);
            assert_eq!(span.x_right, x2);
            assert!(span.x_left < span.x_right);
        }
    }

    fn even_odd_inside(subpaths: &[Vec<(f64, f64)>], px: f64, py: f64) -> bool {
        let mut inside = false;
        for sp in subpaths {
            let n = sp.len();
            for i in 0..n {
                let Some(&(x1, y1)) = sp.get(i) else { continue };
                let Some(&(x2, y2)) = sp.get((i + 1) % n) else {
                    continue;
                };
                if (y1 <= py && py < y2) || (y2 <= py && py < y1) {
                    let x_cross = x1 + (py - y1) * (x2 - x1) / (y2 - y1);
                    if px < x_cross {
                        inside = !inside;
                    }
                }
            }
        }
        inside
    }

    #[hegel::test]
    fn polygon_spans_general_polygon_oracle(tc: TestCase) {
        let n_verts = tc.draw(gs::integers::<usize>().min_value(3).max_value(7));
        let outer: Vec<(f64, f64)> = (0..n_verts)
            .map(|_| {
                let x = f64::from(tc.draw(gs::integers::<i32>().min_value(-40).max_value(40)));
                let y = f64::from(tc.draw(gs::integers::<i32>().min_value(-40).max_value(40)));
                (x, y)
            })
            .collect();

        let mut subpaths = vec![outer];
        if tc.draw(gs::booleans()) {
            // Optional second subpath (hole or overlapping polygon)
            let n_hole = tc.draw(gs::integers::<usize>().min_value(3).max_value(5));
            let hole: Vec<(f64, f64)> = (0..n_hole)
                .map(|_| {
                    let x = f64::from(tc.draw(gs::integers::<i32>().min_value(-20).max_value(20)));
                    let y = f64::from(tc.draw(gs::integers::<i32>().min_value(-20).max_value(20)));
                    (x, y)
                })
                .collect();
            subpaths.push(hole);
            tc.event("with_second_subpath");
        }

        let spans = polygon_spans(&subpaths);

        // 1. Structural invariants: positive width, y-sorted, same-y spans disjoint & sorted.
        for span in &spans {
            assert!(
                span.x_left < span.x_right,
                "invalid span [{}, {}] at y={}",
                span.x_left,
                span.x_right,
                span.y
            );
        }
        for pair in spans.windows(2) {
            if let [a, b] = pair {
                assert!(a.y <= b.y, "spans not y-sorted: {} > {}", a.y, b.y);
                if a.y == b.y {
                    assert!(
                        a.x_right <= b.x_left,
                        "overlapping spans on y={}: [{}, {}] and [{}, {}]",
                        a.y,
                        a.x_left,
                        a.x_right,
                        b.x_left,
                        b.x_right
                    );
                }
            }
        }

        // 2. Interior-point oracle: every point well inside a span (away from +-1 rounding margin)
        //    must be inside by independent even-odd ray-casting.
        for span in &spans {
            if span.x_right - span.x_left >= 4 {
                let mid = f64::from(span.x_left + span.x_right) * 0.5;
                assert!(
                    even_odd_inside(&subpaths, mid, f64::from(span.y)),
                    "span midpoint ({mid}, {}) not inside polygon by even-odd oracle",
                    span.y
                );
            }
        }
    }

    #[test]
    fn test_polygon_spans_distortion() {
        // Outer boundary: square from 0 to 10.
        // Hole: has a peak at y = 8, but extends to y = 9 on the left side.
        // Vertices of hole: (2,2) -> (8,2) -> (8,8) -> (5,8) -> (5,9) -> (2,9)
        let outer = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        let hole = vec![
            (2.0, 2.0),
            (8.0, 2.0),
            (8.0, 8.0),
            (5.0, 8.0),
            (5.0, 9.0),
            (2.0, 9.0),
        ];

        let spans = polygon_spans(&[outer, hole]);

        // Under standard graphics scanline half-open intervals [edge_min_y, edge_max_y):
        // At y = 7:
        // - Outer boundary is active [0, 10) -> crossings at 0, 10.
        // - Hole is active on left [2, 9) -> crossing at 2.
        // - Hole is active on right [2, 8) -> crossing at 8.
        // Crossings = [0, 2, 8, 10] -> spans = [[0, 2], [8, 10]].
        let spans_at_y7: Vec<_> = spans
            .iter()
            .filter(|s| s.y == 7)
            .map(|s| (s.x_left, s.x_right))
            .collect();
        assert_eq!(spans_at_y7, vec![(0, 2), (8, 10)]);

        // At y = 8:
        // - Outer boundary is active [0, 10) -> crossings at 0, 10.
        // - Hole left [2, 9) is active -> crossing at 2.
        // - Hole inner-right [8, 9) is active -> crossing at 5.
        // - Hole outer-right [2, 8) is inactive.
        // Crossings = [0, 2, 5, 10] -> spans = [[0, 2], [5, 10]].
        let spans_at_y8: Vec<_> = spans
            .iter()
            .filter(|s| s.y == 8)
            .map(|s| (s.x_left, s.x_right))
            .collect();
        assert_eq!(spans_at_y8, vec![(0, 2), (5, 10)]);

        // At y = 9:
        // - Outer boundary is active [0, 10) -> crossings at 0, 10.
        // - Hole left [2, 9) is inactive.
        // - Hole inner-right [8, 9) is inactive.
        // Crossings = [0, 10] -> spans = [[0, 10]].
        let spans_at_y9: Vec<_> = spans
            .iter()
            .filter(|s| s.y == 9)
            .map(|s| (s.x_left, s.x_right))
            .collect();
        assert_eq!(spans_at_y9, vec![(0, 10)]);
    }

    #[test]
    fn test_polygon_spans_edge_cases() {
        let spans = polygon_spans(&[]);
        assert!(spans.is_empty());

        let spans = polygon_spans(&[vec![]]);
        assert!(spans.is_empty());

        let spans = polygon_spans(&[vec![], vec![]]);
        assert!(spans.is_empty());

        let spans = polygon_spans(&[
            vec![],
            vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)],
        ]);
        assert!(!spans.is_empty());
    }
}
