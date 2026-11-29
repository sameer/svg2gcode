use std::fmt::Debug;

use log::warn;
use lyon_geom::{
    ArcFlags, Box2D, CubicBezierSegment, LineSegment, Point, QuadraticBezierSegment, SvgArc,
    Vector,
    euclid::{Angle, default::Transform2D},
    point, vector,
};
use svgtypes::PathSegment;

use self::elements::{Shape, Transformed};
use crate::turtle::elements::{DrawCommand, FillRule, Stroke, clip::ClipStack};

/// Intermediate representation of elements used by a [`Turtle`].
pub mod elements;

mod cleanup;
mod collect;
mod dpi;

mod preprocess;
mod svg_preview;

pub use self::{
    cleanup::CleanupTurtle, collect::StrokeCollectingTurtle, dpi::DpiConvertingTurtle,
    preprocess::PreprocessTurtle, svg_preview::SvgPreviewTurtle,
};

/// The coordinate system expected by a [`Turtle`] implementation.
///
/// Passed as a parameter to [`crate::lower::svg_to_turtle`] so each backend can declare
/// whether it needs SVG's native Y-down space or Y-up (typical for machine tools / G-code).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CoordinateSystem {
    /// Y increases downward (SVG default). No extra transform is applied.
    #[default]
    YDown,
    /// Y increases upward (typical for machine tools / G-code).
    ///
    /// [`crate::lower::svg_to_turtle`] will flip the Y axis so that coordinates delivered to
    /// the turtle have the origin at the bottom-left and Y increasing upward.
    YUp,
}

/// Abstraction for drawing paths based on [Turtle graphics](https://en.wikipedia.org/wiki/Turtle_graphics)
pub trait Turtle: Debug {
    fn begin(&mut self);
    fn end(&mut self);
    fn stroke(&mut self, stroke: Stroke);

    #[cfg(feature = "image")]
    fn image(&mut self, image: self::elements::RasterImage);
    fn fill(&mut self, shape: Shape);
}

/// Handles SVG complexities outside of [Turtle] scope (transforms, position, offsets, etc.)
/// <https://www.w3.org/TR/SVG/paths.html>
#[derive(Debug)]
pub(crate) struct Terrarium<T: Turtle + std::fmt::Debug> {
    turtle: T,
    has_begun: bool,
    current_position: Point<f64>,
    initial_position: Point<f64>,
    transform_stack: TransformStack,
    previous_quadratic_control: Option<Point<f64>>,
    previous_cubic_control: Option<Point<f64>>,
    comment: Option<String>,
    current_bounds: Option<Box2D<f64>>,
    bounds_stack: Vec<Option<Box2D<f64>>>,
    clip_stack: ClipStack,
}

impl<T: Turtle + std::fmt::Debug> Terrarium<T> {
    /// Create a turtle at the origin with no transform
    pub fn new(turtle: T) -> Self {
        Self {
            turtle,
            has_begun: false,
            current_position: Point::zero(),
            initial_position: Point::zero(),
            transform_stack: TransformStack::default(),
            previous_quadratic_control: None,
            previous_cubic_control: None,
            comment: None,
            current_bounds: None,
            bounds_stack: vec![],
            clip_stack: ClipStack::default(),
        }
    }

    pub fn push_clip_layer(&mut self, shapes: Vec<Shape>) {
        self.clip_stack.push_clip(shapes);
    }

    pub fn pop_clip_layer(&mut self) -> Option<Vec<Shape>> {
        self.clip_stack.pop_clip()
    }

    pub fn push_viewport_bounds(&mut self, viewport_box: Box2D<f64>) {
        let new_bounds = self
            .current_transform()
            .outer_transformed_box(&viewport_box);
        let combined_bounds = match self.current_bounds {
            Some(parent) => parent.intersection(&new_bounds),
            None => Some(new_bounds),
        };
        self.push_bounds(combined_bounds);
    }

    pub fn push_viewport_clip(&mut self, viewport_box: Box2D<f64>) {
        // TODO: this is breaking the turtle abstraction a little
        let t = self.current_transform();
        let p1 = t.transform_point(point(viewport_box.min.x, viewport_box.min.y));
        let p2 = t.transform_point(point(viewport_box.max.x, viewport_box.min.y));
        let p3 = t.transform_point(point(viewport_box.max.x, viewport_box.max.y));
        let p4 = t.transform_point(point(viewport_box.min.x, viewport_box.max.y));
        self.push_clip_layer(vec![Shape {
            outer: Stroke::new(
                p1,
                vec![
                    DrawCommand::LineTo(LineSegment { from: p1, to: p2 }),
                    DrawCommand::LineTo(LineSegment { from: p2, to: p3 }),
                    DrawCommand::LineTo(LineSegment { from: p3, to: p4 }),
                    DrawCommand::LineTo(LineSegment { from: p4, to: p1 }),
                ],
                None,
            ),
            holes: vec![],
        }]);
    }

    pub fn push_bounds(&mut self, bounds: Option<Box2D<f64>>) {
        self.bounds_stack.push(self.current_bounds);
        self.current_bounds = bounds;
    }

    pub fn pop_bounds(&mut self) {
        self.current_bounds = self.bounds_stack.pop().expect("bounds stack underflow");
    }

    /// Move the turtle to the given absolute/relative coordinates in the current transform
    /// <https://www.w3.org/TR/SVG/paths.html#PathDataMovetoCommands>
    fn move_to(&mut self, abs: bool, x: f64, y: f64) -> Point<f64> {
        let inverse_transform = self
            .current_transform_inverse()
            .expect("transform is invertible");
        let original_current_position = inverse_transform.transform_point(self.current_position);
        let x = if abs {
            x
        } else {
            original_current_position.x + x
        };

        let y = if abs {
            y
        } else {
            original_current_position.y + y
        };

        let to = self.current_transform().transform_point(point(x, y));
        self.current_position = to;
        self.initial_position = to;
        self.previous_quadratic_control = None;
        self.previous_cubic_control = None;
        to
    }

    /// Close an SVG path, cutting back to its initial position
    /// <https://www.w3.org/TR/SVG/paths.html#PathDataClosePathCommand>
    fn close(&mut self) -> Option<DrawCommand> {
        // See https://www.w3.org/TR/SVG/paths.html#Segment-CompletingClosePath
        let command = if (self.current_position - self.initial_position)
            .abs()
            .lower_than(vector(f64::EPSILON, f64::EPSILON))
            .all()
        {
            None
        } else {
            Some(DrawCommand::LineTo(LineSegment {
                from: self.current_position,
                to: self.initial_position,
            }))
        };
        self.current_position = self.initial_position;
        self.previous_quadratic_control = None;
        self.previous_cubic_control = None;

        command
    }

    /// Draw a line from the current position in the current transform to the specified position
    /// <https://www.w3.org/TR/SVG/paths.html#PathDataLinetoCommands>
    fn line(&mut self, abs: bool, x: Option<f64>, y: Option<f64>) -> DrawCommand {
        let inverse_transform = self
            .current_transform_inverse()
            .expect("transform is invertible");
        let original_current_position = inverse_transform.transform_point(self.current_position);
        let x = x.map_or(original_current_position.x, |x| {
            if abs {
                x
            } else {
                original_current_position.x + x
            }
        });
        let y = y.map_or(original_current_position.y, |y| {
            if abs {
                y
            } else {
                original_current_position.y + y
            }
        });

        let from = self.current_position;
        let to = self.current_transform().transform_point(point(x, y));
        self.current_position = to;
        self.previous_quadratic_control = None;
        self.previous_cubic_control = None;

        DrawCommand::LineTo(LineSegment { from, to })
    }

    /// Draw a cubic curve from the current point to (x, y) with specified control points (x1, y1) and (x2, y2)
    /// <https://www.w3.org/TR/SVG/paths.html#PathDataCubicBezierCommands>
    fn cubic_bezier(
        &mut self,
        abs: bool,
        mut ctrl1: Point<f64>,
        mut ctrl2: Point<f64>,
        mut to: Point<f64>,
    ) -> DrawCommand {
        let from = self.current_position;
        if !abs {
            let inverse_transform = self.current_transform_inverse().unwrap();
            let original_current_position = inverse_transform.transform_point(from);
            ctrl1 = original_current_position + ctrl1.to_vector();
            ctrl2 = original_current_position + ctrl2.to_vector();
            to = original_current_position + to.to_vector();
        }
        ctrl1 = self.current_transform().transform_point(ctrl1);
        ctrl2 = self.current_transform().transform_point(ctrl2);
        to = self.current_transform().transform_point(to);

        let cbs = CubicBezierSegment {
            from,
            ctrl1,
            ctrl2,
            to,
        };

        self.current_position = cbs.to;

        // See https://www.w3.org/TR/SVG/paths.html#ReflectedControlPoints
        self.previous_cubic_control = Some(point(
            2. * self.current_position.x - cbs.ctrl2.x,
            2. * self.current_position.y - cbs.ctrl2.y,
        ));
        self.previous_quadratic_control = None;

        DrawCommand::CubicBezier(cbs)
    }

    /// Draw a shorthand/smooth cubic bezier segment, where the first control point was already given
    /// <https://www.w3.org/TR/SVG/paths.html#PathDataCubicBezierCommands>
    fn smooth_cubic_bezier(
        &mut self,
        abs: bool,
        mut ctrl2: Point<f64>,
        mut to: Point<f64>,
    ) -> DrawCommand {
        let from = self.current_position;
        let ctrl1 = self.previous_cubic_control.unwrap_or(self.current_position);
        if !abs {
            let inverse_transform = self
                .current_transform_inverse()
                .expect("transform is invertible");
            let original_current_position = inverse_transform.transform_point(from);
            ctrl2 = original_current_position + ctrl2.to_vector();
            to = original_current_position + to.to_vector();
        }
        ctrl2 = self.current_transform().transform_point(ctrl2);
        to = self.current_transform().transform_point(to);

        let cbs = CubicBezierSegment {
            from,
            ctrl1,
            ctrl2,
            to,
        };

        self.current_position = cbs.to;

        // See https://www.w3.org/TR/SVG/paths.html#ReflectedControlPoints
        self.previous_cubic_control = Some(point(
            2. * self.current_position.x - cbs.ctrl2.x,
            2. * self.current_position.y - cbs.ctrl2.y,
        ));
        self.previous_quadratic_control = None;

        DrawCommand::CubicBezier(cbs)
    }

    /// Draw a shorthand/smooth cubic bezier segment, where the control point was already given
    /// <https://www.w3.org/TR/SVG/paths.html#PathDataQuadraticBezierCommands>
    fn smooth_quadratic_bezier(&mut self, abs: bool, mut to: Point<f64>) -> DrawCommand {
        let from = self.current_position;
        let ctrl = self
            .previous_quadratic_control
            .unwrap_or(self.current_position);
        if !abs {
            let inverse_transform = self
                .current_transform_inverse()
                .expect("transform is invertible");
            let original_current_position = inverse_transform.transform_point(from);
            to = original_current_position + to.to_vector();
        }
        to = self.current_transform().transform_point(to);

        let qbs = QuadraticBezierSegment { from, ctrl, to };

        self.current_position = qbs.to;

        // See https://www.w3.org/TR/SVG/paths.html#ReflectedControlPoints
        self.previous_quadratic_control = Some(point(
            2. * self.current_position.x - qbs.ctrl.x,
            2. * self.current_position.y - qbs.ctrl.y,
        ));
        self.previous_cubic_control = None;

        DrawCommand::QuadraticBezier(qbs)
    }

    /// Draw a quadratic bezier segment
    /// <https://www.w3.org/TR/SVG/paths.html#PathDataQuadraticBezierCommands>
    fn quadratic_bezier(
        &mut self,
        abs: bool,
        mut ctrl: Point<f64>,
        mut to: Point<f64>,
    ) -> DrawCommand {
        let from = self.current_position;
        if !abs {
            let inverse_transform = self
                .current_transform_inverse()
                .expect("transform is invertible");
            let original_current_position = inverse_transform.transform_point(from);
            to = original_current_position + to.to_vector();
            ctrl = original_current_position + ctrl.to_vector();
        }
        ctrl = self.current_transform().transform_point(ctrl);
        to = self.current_transform().transform_point(to);

        let qbs = QuadraticBezierSegment { from, ctrl, to };

        self.current_position = qbs.to;

        // See https://www.w3.org/TR/SVG/paths.html#ReflectedControlPoints
        self.previous_quadratic_control = Some(point(
            2. * self.current_position.x - qbs.ctrl.x,
            2. * self.current_position.y - qbs.ctrl.y,
        ));
        self.previous_cubic_control = None;

        DrawCommand::QuadraticBezier(qbs)
    }

    /// Draw an elliptical arc segment
    /// <https://www.w3.org/TR/SVG/paths.html#PathDataEllipticalArcCommands>
    fn elliptical(
        &mut self,
        abs: bool,
        radii: Vector<f64>,
        x_rotation: Angle<f64>,
        flags: ArcFlags,
        mut to: Point<f64>,
    ) -> DrawCommand {
        let from = self
            .current_transform_inverse()
            .expect("transform is invertible")
            .transform_point(self.current_position);

        if !abs {
            to = from + to.to_vector();
        }
        let svg_arc = SvgArc {
            from,
            to,
            radii,
            x_rotation,
            flags,
        }
        .transformed(&self.current_transform());

        self.current_position = svg_arc.to;
        self.previous_quadratic_control = None;
        self.previous_cubic_control = None;

        if svg_arc.is_straight_line() {
            DrawCommand::LineTo(LineSegment {
                from: svg_arc.from,
                to: svg_arc.to,
            })
        } else {
            DrawCommand::Arc(svg_arc)
        }
    }

    fn begin(&mut self) {
        if !self.has_begun {
            self.turtle.begin();
            self.has_begun = true;
        }
    }

    /// Reset the position of the turtle to the origin in the current transform stack
    /// Used for starting a new path
    fn reset(&mut self) {
        self.current_position = self.current_transform().transform_point(Point::zero());
        self.initial_position = self.current_position;
        self.previous_quadratic_control = None;
        self.previous_cubic_control = None;
    }

    /// <https://www.w3.org/TR/SVG/embedded.html#ImageElement>
    #[cfg(feature = "image")]
    pub fn image(
        &mut self,
        image: image::DynamicImage,
        image_to_user: Transform2D<f64>,
        preserve_aspect_ratio: svgtypes::AspectRatio,
    ) {
        let (image, transformed_box) = self::elements::image_ops::transform_image(
            image,
            image_to_user,
            &self.current_transform(),
            preserve_aspect_ratio,
        );

        let final_raster_image = if let Some(bounds) = self.current_bounds {
            self::elements::image_ops::crop_image_to_bounds(image, transformed_box, bounds)
        } else {
            Some(crate::turtle::elements::RasterImage {
                dimensions: transformed_box,
                image,
            })
        };

        if let Some(raster_image) = final_raster_image {
            self.turtle.image(raster_image);
        }
    }

    /// Push a generic transform onto the stack
    /// Could be any valid CSS transform <https://drafts.csswg.org/css-transforms-1/#typedef-transform-function>
    /// <https://www.w3.org/TR/SVG/coords.html#InterfaceSVGTransform>
    pub fn push_transform(&mut self, trans: Transform2D<f64>) {
        self.transform_stack.push(trans);
    }

    /// Pop a generic transform off the stack, returning to the previous transform state
    /// This means that most recent transform went out of scope
    pub fn pop_transform(&mut self) {
        self.transform_stack.pop();
    }

    pub fn current_transform(&self) -> Transform2D<f64> {
        self.transform_stack.current()
    }

    pub fn current_transform_inverse(&self) -> Option<Transform2D<f64>> {
        self.transform_stack.current_inverse()
    }

    pub fn comment(&mut self, comment: String) {
        self.comment = Some(comment);
    }

    /// Maps [`PathSegments`](PathSegment) into concrete operations.
    pub fn apply_path(&mut self, path: impl IntoIterator<Item = PathSegment>) {
        use PathSegment::{
            ClosePath, CurveTo, EllipticalArc, HorizontalLineTo, LineTo, MoveTo, Quadratic,
            SmoothCurveTo, SmoothQuadratic, VerticalLineTo,
        };
        self.begin();
        self.reset();

        let mut start_point = Point::zero();
        let mut commands = vec![];
        let mut path_comment = self.comment.take();
        let mut strokes = vec![];

        let mut push_stroke = |stroke_start: Point<f64>, commands: &mut Vec<DrawCommand>| {
            if commands.is_empty() {
                return;
            }
            let cmds = std::mem::take(commands);
            strokes.push(Stroke::new(stroke_start, cmds, path_comment.take()));
        };

        for segment in path {
            match segment {
                MoveTo { abs, x, y } => {
                    push_stroke(start_point, &mut commands);
                    start_point = self.move_to(abs, x, y);
                }
                ClosePath { .. } => {
                    if let Some(command) = self.close() {
                        commands.push(command);
                    }
                    push_stroke(start_point, &mut commands);
                }
                LineTo { abs, x, y } => {
                    commands.push(self.line(abs, Some(x), Some(y)));
                }
                HorizontalLineTo { abs, x } => {
                    commands.push(self.line(abs, Some(x), None));
                }
                VerticalLineTo { abs, y } => {
                    commands.push(self.line(abs, None, Some(y)));
                }
                CurveTo {
                    abs,
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    commands.push(self.cubic_bezier(
                        abs,
                        point(x1, y1),
                        point(x2, y2),
                        point(x, y),
                    ));
                }
                SmoothCurveTo { abs, x2, y2, x, y } => {
                    commands.push(self.smooth_cubic_bezier(abs, point(x2, y2), point(x, y)));
                }
                Quadratic { abs, x1, y1, x, y } => {
                    commands.push(self.quadratic_bezier(abs, point(x1, y1), point(x, y)));
                }
                SmoothQuadratic { abs, x, y } => {
                    commands.push(self.smooth_quadratic_bezier(abs, point(x, y)));
                }
                EllipticalArc {
                    abs,
                    rx,
                    ry,
                    x_axis_rotation,
                    large_arc,
                    sweep,
                    x,
                    y,
                } => {
                    commands.push(self.elliptical(
                        abs,
                        vector(rx, ry),
                        Angle::degrees(x_axis_rotation),
                        ArcFlags { large_arc, sweep },
                        point(x, y),
                    ));
                }
            }
        }

        // Handle unclosed path
        push_stroke(start_point, &mut commands);

        self.apply_strokes(strokes);
    }

    pub fn apply_strokes(&mut self, strokes: impl IntoIterator<Item = Stroke>) {
        self.begin();
        if self.clip_stack.is_active() {
            let strokes = self.clip_stack.clip_strokes(strokes).collect::<Vec<_>>();
            for stroke in strokes {
                self.reset();
                self.turtle.stroke(stroke);
            }
        } else {
            for stroke in strokes {
                self.reset();
                self.turtle.stroke(stroke);
            }
        }
    }

    /// Simplifies a sequence of closed paths into a list of [`Shape`],
    /// applying the SVG fill rule. Does not affect the turtle.
    pub fn to_shapes(
        &self,
        closed_paths: impl IntoIterator<Item = PathSegment>,
        fill_rule: FillRule,
    ) -> Vec<Shape> {
        self.to_shapes_inner(closed_paths, fill_rule, true)
    }

    /// Same as [`Self::to_shapes`], without applying or warning about active clip layers.
    pub fn to_shapes_unclipped(
        &self,
        closed_paths: impl IntoIterator<Item = PathSegment>,
        fill_rule: FillRule,
    ) -> Vec<Shape> {
        self.to_shapes_inner(closed_paths, fill_rule, false)
    }

    fn to_shapes_inner(
        &self,
        closed_paths: impl IntoIterator<Item = PathSegment>,
        fill_rule: FillRule,
        apply_clip: bool,
    ) -> Vec<Shape> {
        let mut sub = Terrarium {
            has_begun: false,
            turtle: StrokeCollectingTurtle::default(),
            current_position: self.current_position,
            initial_position: self.initial_position,
            transform_stack: self.transform_stack.clone(),
            previous_quadratic_control: self.previous_quadratic_control,
            previous_cubic_control: self.previous_cubic_control,
            comment: self.comment.clone(),
            current_bounds: self.current_bounds,
            bounds_stack: vec![],
            clip_stack: if apply_clip {
                self.clip_stack.clone()
            } else {
                ClipStack::default()
            },
        };
        sub.apply_path(closed_paths);
        let mut strokes = sub.finish().into_strokes();
        for s in &mut strokes {
            s.closed();
        }
        let shapes = self::elements::fill::strokes_to_shapes(&strokes, fill_rule);
        if apply_clip && self.clip_stack.is_active() {
            // TODO: shape clipping is non-trivial, does this technically work because the inner is
            // does clipping on strokes?
            warn!("Clipping is not yet unimplemented, skipping clip");
        }
        shapes
    }

    /// Calculates the underlying shapes represented by the closed path and passes them to the turtle.
    pub fn apply_fill(
        &mut self,
        closed_paths: impl IntoIterator<Item = PathSegment>,
        fill_rule: FillRule,
    ) {
        for shape in self.to_shapes(closed_paths, fill_rule) {
            self.turtle.fill(shape);
        }
    }

    pub fn finish(mut self) -> T {
        if self.has_begun {
            self.turtle.end();
        }
        self.turtle
    }
}

#[derive(Clone, Debug)]
struct TransformStack {
    stack: Vec<(Transform2D<f64>, Option<Transform2D<f64>>)>,
    current: Transform2D<f64>,
    inverse_current: Option<Transform2D<f64>>,
}

impl Default for TransformStack {
    fn default() -> Self {
        Self {
            stack: vec![],
            current: Transform2D::identity(),
            inverse_current: Some(Transform2D::identity()),
        }
    }
}

impl TransformStack {
    fn current(&self) -> Transform2D<f64> {
        self.current
    }

    fn current_inverse(&self) -> Option<Transform2D<f64>> {
        self.inverse_current
    }

    fn push(&mut self, transform: Transform2D<f64>) {
        self.stack.push((self.current, self.inverse_current));
        // https://stackoverflow.com/questions/18582935/the-applying-order-of-svg-transforms
        self.current = transform.then(&self.current);
        self.inverse_current = self.current.inverse();
    }

    fn pop(&mut self) {
        if let Some((prev_current, prev_inverse_current)) = self.stack.pop() {
            self.current = prev_current;
            self.inverse_current = prev_inverse_current;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lower::{ConversionConfig, ConversionOptions, svg_to_turtle};

    #[test]
    fn test_clip_layer_out_of_bounds_shape_filtered() {
        let svg_text = r#"<svg width="20mm" height="20mm" viewBox="0 0 20 20" xmlns="http://www.w3.org/2000/svg">
  <defs>
    <pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse">
      <circle cx="-2" cy="5" r="5" fill="black"/>
    </pattern>
  </defs>
  <rect x="0" y="0" width="20" height="20" fill="url(#p)"/>
</svg>"#;
        let doc = roxmltree::Document::parse(svg_text).unwrap();

        #[derive(Debug, Default)]
        struct TestTurtle {
            shapes: Vec<Shape>,
        }
        impl Turtle for TestTurtle {
            fn begin(&mut self) {}
            fn end(&mut self) {}
            fn stroke(&mut self, _stroke: Stroke) {}
            fn fill(&mut self, shape: Shape) {
                self.shapes.push(shape);
            }
            #[cfg(feature = "image")]
            fn image(&mut self, _image: super::elements::RasterImage) {}
        }

        let conv = ConversionConfig::default();
        let turtle = TestTurtle::default();
        let result = svg_to_turtle(
            &doc,
            &conv,
            ConversionOptions::default(),
            turtle,
            CoordinateSystem::YDown,
        );

        // All emitted shapes must have non-zero area and bounding boxes strictly inside [0, 20] x [0, 20]
        assert!(!result.shapes.is_empty(), "Should emit clipped shapes");
        for shape in &result.shapes {
            let bbox = shape.outer.bounding_box();
            assert!(
                bbox.min.x >= -1e-3,
                "Min X should be within bounds: {}",
                bbox.min.x
            );
            assert!(
                bbox.max.x <= 20.0 + 1e-3,
                "Max X should be within bounds: {}",
                bbox.max.x
            );
            assert!(
                bbox.min.y >= -1e-3,
                "Min Y should be within bounds: {}",
                bbox.min.y
            );
            assert!(
                bbox.max.y <= 20.0 + 1e-3,
                "Max Y should be within bounds: {}",
                bbox.max.y
            );
        }
    }

    /// [`ConversionConfig::fit_to_area`] uniformly scales the drawing into the area at the origin.
    #[test]
    fn test_fit_to_area_scales_and_positions_drawing() {
        #[derive(Debug, Default)]
        struct BoundsTurtle {
            bounds: Option<lyon_geom::Box2D<f64>>,
        }
        impl Turtle for BoundsTurtle {
            fn begin(&mut self) {}
            fn end(&mut self) {}
            fn stroke(&mut self, stroke: Stroke) {
                let b = stroke.bounding_box();
                self.bounds = Some(match self.bounds {
                    Some(old) => lyon_geom::Box2D::from_points([old.min, old.max, b.min, b.max]),
                    None => b,
                });
            }
            fn fill(&mut self, _shape: Shape) {}
            #[cfg(feature = "image")]
            fn image(&mut self, _image: super::elements::RasterImage) {}
        }

        // A 40mm x 20mm rectangle offset inside a 100mm page.
        let doc = roxmltree::Document::parse(
            r#"<svg width="100mm" height="100mm" viewBox="0 0 100 100"
                xmlns="http://www.w3.org/2000/svg">
                <path d="M 30,30 H 70 V 50 H 30 Z" fill="none" stroke="black"/></svg>"#,
        )
        .unwrap();

        for (area, origin, expected_min, expected_max) in [
            // Width-limited: 40 -> 200 (scale 5), height becomes 100
            (
                [Some(200.), Some(150.)],
                [Some(0.), Some(0.)],
                point(0., 0.),
                point(200., 100.),
            ),
            // Height-limited, scaling down: 20 -> 10 (scale 0.5)
            (
                [Some(200.), Some(10.)],
                [Some(5.), Some(7.)],
                point(5., 7.),
                point(25., 17.),
            ),
            // Only width constrained, empty origin axes treated as 0
            (
                [Some(80.), None],
                [None, None],
                point(0., 0.),
                point(80., 40.),
            ),
        ] {
            for shrink_only in [false, true] {
                // Shrink-only keeps the 40mm x 20mm size when the drawing already fits.
                let (expected_min, expected_max) =
                    if shrink_only && expected_max.x - expected_min.x > 40. {
                        (expected_min, expected_min + lyon_geom::vector(40., 20.))
                    } else {
                        (expected_min, expected_max)
                    };
                let config = ConversionConfig {
                    fit_to_area: area,
                    fit_shrink_only: shrink_only,
                    origin,
                    ..ConversionConfig::default()
                };
                let bounds = svg_to_turtle(
                    &doc,
                    &config,
                    ConversionOptions::default(),
                    BoundsTurtle::default(),
                    CoordinateSystem::YUp,
                )
                .bounds
                .unwrap();
                assert!(
                    (bounds.min - expected_min).length() < 1e-6
                        && (bounds.max - expected_max).length() < 1e-6,
                    "{area:?} {origin:?} shrink_only={shrink_only}: expected {expected_min:?}..{expected_max:?}, got {bounds:?}"
                );
            }
        }
    }

    /// [`ConversionConfig::origin`] shifts overflowing geometry relative to the coordinate system.
    #[test]
    fn test_origin_adheres_to_coordinate_system() {
        #[derive(Debug, Default)]
        struct BoundsTurtle {
            bounds: Option<lyon_geom::Box2D<f64>>,
        }
        impl Turtle for BoundsTurtle {
            fn begin(&mut self) {}
            fn end(&mut self) {}
            fn stroke(&mut self, stroke: Stroke) {
                let b = stroke.bounding_box();
                self.bounds = Some(match self.bounds {
                    Some(old) => lyon_geom::Box2D::from_points([old.min, old.max, b.min, b.max]),
                    None => b,
                });
            }
            fn fill(&mut self, _shape: Shape) {}
            #[cfg(feature = "image")]
            fn image(&mut self, _image: super::elements::RasterImage) {}
        }

        let doc = roxmltree::Document::parse(
            r#"<svg width="100mm" height="100mm" viewBox="0 0 100 100" style="overflow:visible"
                xmlns="http://www.w3.org/2000/svg">
                <path d="M -10,90 H 10 V 110 H -10 Z" fill="none" stroke="black"/></svg>"#,
        )
        .unwrap();

        for (coordinate_system, expected_min) in [
            (CoordinateSystem::YUp, point(0., 0.)),
            (CoordinateSystem::YDown, point(0., 90.)),
        ] {
            let min = svg_to_turtle(
                &doc,
                &ConversionConfig::default(),
                ConversionOptions::default(),
                BoundsTurtle::default(),
                coordinate_system,
            )
            .bounds
            .unwrap()
            .min;
            assert!(
                (min - expected_min).length() < 1e-6,
                "{coordinate_system:?}: expected {expected_min:?}, got {min:?}"
            );
        }
    }
}
