use std::fmt::Write;

use lyon_geom::{Box2D, LineSegment, Point};

use super::{
    Turtle,
    elements::{DrawCommand, Stroke},
};

/// Builds an SVG preview of the toolpath:
/// - Red solid: tool-on moves (line_to, arc, cubic_bezier, quadratic_bezier)
/// - Green dashed: rapid/tool-off moves (move_to, when position changes)
///
/// Coordinates arrive in GCode space (Y-flipped, mm). The viewBox is derived
/// from the accumulated bounding box, so the image is self-consistent.
#[derive(Debug, Default)]
pub struct SvgPreviewTurtle {
    tool_on_paths: String,
    rapid_paths: String,
    bounding_box: Option<Box2D<f64>>,
    current_pos: Point<f64>,
}

impl SvgPreviewTurtle {
    fn add_box(&mut self, bb: Box2D<f64>) {
        self.bounding_box = Some(
            self.bounding_box
                // Box2D::union discards empty boxes
                .map_or(bb, |existing| {
                    Box2D::from_points([existing.min, existing.max, bb.min, bb.max])
                }),
        );
    }

    fn add_point(&mut self, p: Point<f64>) {
        self.add_box(Box2D { min: p, max: p });
    }

    pub fn into_preview(self) -> String {
        const PADDING: f64 = 2.0;
        match self.bounding_box {
            None => {
                "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1 1\"></svg>\n".to_string()
            }
            Some(bb) => {
                let vb_x = bb.min.x - PADDING;
                let vb_y = bb.min.y - PADDING;
                let vb_w = (bb.max.x - bb.min.x + 2.0 * PADDING).max(1.0);
                let vb_h = (bb.max.y - bb.min.y + 2.0 * PADDING).max(1.0);
                let flip_ty = -(bb.min.y + bb.max.y);
                format!(
                    "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{vb_x} {vb_y} {vb_w} {vb_h}\">\n<g transform=\"scale(1,-1) translate(0,{flip_ty})\">\n{}{}</g>\n</svg>\n",
                    self.rapid_paths, self.tool_on_paths,
                )
            }
        }
    }
}

impl Turtle for SvgPreviewTurtle {
    fn begin(&mut self) {}

    fn end(&mut self) {}

    #[cfg(feature = "image")]
    fn image(&mut self, _image: super::elements::RasterImage) {
        // TODO
    }

    fn fill(&mut self, _shape: super::elements::Shape) {
        // TODO
    }

    fn stroke(&mut self, stroke: Stroke) {
        let start = stroke.start_point();
        if start != self.current_pos {
            writeln!(
                self.rapid_paths,
                "<path d=\"M {},{} L {},{}\" stroke=\"green\" fill=\"none\" stroke-width=\"1\" stroke-dasharray=\"4 3\" vector-effect=\"non-scaling-stroke\"/>",
                self.current_pos.x, self.current_pos.y, start.x, start.y,
            )
            .unwrap();
            self.add_point(self.current_pos);
        }
        self.add_point(start);
        self.current_pos = start;

        write!(self.tool_on_paths, "<path d=\"M {},{} ", start.x, start.y).unwrap();
        for command in stroke.into_commands() {
            match command {
                DrawCommand::LineTo(LineSegment { from: _, to }) => {
                    write!(self.tool_on_paths, "L {},{} ", to.x, to.y).unwrap();
                    self.add_point(to);
                    self.current_pos = to;
                }
                DrawCommand::Arc(svg_arc) => {
                    write!(
                        self.tool_on_paths,
                        "A {},{} {} {} {} {},{} ",
                        svg_arc.radii.x,
                        svg_arc.radii.y,
                        svg_arc.x_rotation.to_degrees(),
                        i32::from(svg_arc.flags.large_arc),
                        i32::from(svg_arc.flags.sweep),
                        svg_arc.to.x,
                        svg_arc.to.y,
                    )
                    .unwrap();
                    self.add_box(DrawCommand::Arc(svg_arc).bounding_box());
                    self.current_pos = svg_arc.to;
                }
                DrawCommand::CubicBezier(cbs) => {
                    write!(
                        self.tool_on_paths,
                        "C {},{} {},{} {},{} ",
                        cbs.ctrl1.x, cbs.ctrl1.y, cbs.ctrl2.x, cbs.ctrl2.y, cbs.to.x, cbs.to.y,
                    )
                    .unwrap();
                    self.add_box(DrawCommand::CubicBezier(cbs).bounding_box());
                    self.current_pos = cbs.to;
                }
                DrawCommand::QuadraticBezier(qbs) => {
                    write!(
                        self.tool_on_paths,
                        "Q {},{} {},{} ",
                        qbs.ctrl.x, qbs.ctrl.y, qbs.to.x, qbs.to.y,
                    )
                    .unwrap();
                    self.add_box(qbs.bounding_box());
                    self.current_pos = qbs.to;
                }
            }
        }
        writeln!(
            self.tool_on_paths,
            "\" stroke=\"red\" fill=\"none\" stroke-width=\"1\" vector-effect=\"non-scaling-stroke\"/>"
        ).unwrap();
    }
}
