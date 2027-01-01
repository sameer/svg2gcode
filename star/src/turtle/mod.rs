use std::fmt::Debug;

use log::warn;
use svgtypes::PathSegment;

use self::elements::Shape;
use crate::{
    geom::{
        curves::{ArcFlags, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc},
        primitives::{Angle, Box2D, Point, Transform, Vector, point, vector},
        traits::Transformable,
    },
    turtle::elements::{DrawCommand, FillRule, Stroke, clip::ClipStack},
};

/// Intermediate representation of elements used by a [`Turtle`].
pub mod elements;

mod collect;
mod dpi;

mod preprocess;
mod svg_preview;

pub use self::{
    collect::{Geometry, StrokeCollectingTurtle},
    dpi::DpiConvertingTurtle,
    preprocess::PreprocessTurtle,
    svg_preview::SvgPreviewTurtle,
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
    fn image(&mut self, _image: self::elements::RasterImage) {}
    fn fill(&mut self, shape: Shape);
}

/// Handles SVG complexities outside of [Turtle] scope (transforms, position, offsets, etc.)
/// <https://www.w3.org/TR/SVG/paths.html>
#[derive(Debug)]
pub(crate) struct Terrarium<T: Turtle + std::fmt::Debug> {
    turtle: T,
    has_begun: bool,
    current_position: Point,
    initial_position: Point,
    transform_stack: TransformStack,
    previous_quadratic_control: Option<Point>,
    previous_cubic_control: Option<Point>,
    comment: Option<String>,
    current_bounds: Option<Box2D>,
    bounds_stack: Vec<Option<Box2D>>,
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

    pub fn push_viewport_bounds(&mut self, viewport_box: Box2D) {
        let new_bounds = self
            .current_transform()
            .outer_transformed_box(&viewport_box);
        let combined_bounds = match self.current_bounds {
            Some(parent) => parent.intersection(&new_bounds),
            None => Some(new_bounds),
        };
        self.push_bounds(combined_bounds);
    }

    pub fn push_viewport_clip(&mut self, viewport_box: Box2D) {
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

    pub fn push_bounds(&mut self, bounds: Option<Box2D>) {
        self.bounds_stack.push(self.current_bounds);
        self.current_bounds = bounds;
    }

    pub fn pop_bounds(&mut self) {
        self.current_bounds = self.bounds_stack.pop().expect("bounds stack underflow");
    }

    /// Move the turtle to the given absolute/relative coordinates in the current transform
    /// <https://www.w3.org/TR/SVG/paths.html#PathDataMovetoCommands>
    fn move_to(&mut self, abs: bool, x: f64, y: f64) -> Point {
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
        let diff = self.current_position - self.initial_position;
        let command = if diff.x.abs() < f64::EPSILON && diff.y.abs() < f64::EPSILON {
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
        mut ctrl1: Point,
        mut ctrl2: Point,
        mut to: Point,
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
    fn smooth_cubic_bezier(&mut self, abs: bool, mut ctrl2: Point, mut to: Point) -> DrawCommand {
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
    fn smooth_quadratic_bezier(&mut self, abs: bool, mut to: Point) -> DrawCommand {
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
    fn quadratic_bezier(&mut self, abs: bool, mut ctrl: Point, mut to: Point) -> DrawCommand {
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
        radii: Vector,
        x_rotation: Angle,
        flags: ArcFlags,
        mut to: Point,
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
        image_to_user: Transform,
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
    pub fn push_transform(&mut self, trans: Transform) {
        self.transform_stack.push(trans);
    }

    /// Pop a generic transform off the stack, returning to the previous transform state
    /// This means that most recent transform went out of scope
    pub fn pop_transform(&mut self) {
        self.transform_stack.pop();
    }

    pub fn current_transform(&self) -> Transform {
        self.transform_stack.current()
    }

    pub fn current_transform_inverse(&self) -> Option<Transform> {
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

        let mut push_stroke = |stroke_start: Point, commands: &mut Vec<DrawCommand>| {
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

    /// Passes already-built fill shapes (with transforms attached) to the
    /// underlying turtle.
    pub fn apply_fills(&mut self, shapes: impl IntoIterator<Item = Shape>) {
        let shapes: Vec<Shape> = shapes.into_iter().collect();
        if shapes.is_empty() {
            return;
        }
        self.begin();
        for shape in shapes {
            self.turtle.fill(shape);
        }
    }

    /// Passes already-transformed raster images to the underlying turtle.
    #[cfg(feature = "image")]
    pub fn apply_images(&mut self, images: impl IntoIterator<Item = elements::RasterImage>) {
        let images: Vec<elements::RasterImage> = images.into_iter().collect();
        if images.is_empty() {
            return;
        }
        self.begin();
        for image in images {
            self.turtle.image(image);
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
    stack: Vec<(Transform, Option<Transform>)>,
    current: Transform,
    inverse_current: Option<Transform>,
}

impl Default for TransformStack {
    fn default() -> Self {
        Self {
            stack: vec![],
            current: Transform::identity(),
            inverse_current: Some(Transform::identity()),
        }
    }
}

impl TransformStack {
    fn current(&self) -> Transform {
        self.current
    }

    fn current_inverse(&self) -> Option<Transform> {
        self.inverse_current
    }

    fn push(&mut self, transform: Transform) {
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
    use hegel::{TestCase, generators as gs};

    use super::*;
    use crate::{
        lower::{ConversionConfig, ConversionOptions, svg_to_turtle},
        turtle::elements::test_generators::coord,
    };

    #[derive(Debug, Default)]
    struct BoundsTurtle {
        bounds: Option<Box2D>,
    }

    impl Turtle for BoundsTurtle {
        fn begin(&mut self) {}
        fn end(&mut self) {}
        fn stroke(&mut self, stroke: Stroke) {
            let stroke_bounds = stroke.bounding_box();
            self.bounds = Some(match self.bounds {
                Some(old) => old.union(&stroke_bounds),
                None => stroke_bounds,
            });
        }
        fn fill(&mut self, _shape: Shape) {}
        #[cfg(feature = "image")]
        fn image(&mut self, _image: super::elements::RasterImage) {}
    }

    /// [`ConversionConfig::origin`] shifts overflowing geometry relative to the coordinate system.
    #[hegel::test]
    fn origin_adheres_to_coordinate_system(tc: TestCase) {
        let page_width = tc.draw(coord(20.0, 200.0));
        let page_height = tc.draw(coord(20.0, 200.0));
        let x0 = tc.draw(coord(-50.0, page_width - 5.0));
        let x1 = tc.draw(coord(x0 + 1.0, page_width + 50.0));
        let y0 = tc.draw(coord(-50.0, page_height - 5.0));
        let y1 = tc.draw(coord(y0 + 1.0, page_height + 50.0));
        let origin_x = tc.draw(coord(-20.0, 20.0));
        let origin_y = tc.draw(coord(-20.0, 20.0));
        let dpi = tc.draw(coord(25.4, 300.0));
        let coordinate_system = if tc.draw(gs::booleans()) {
            CoordinateSystem::YUp
        } else {
            CoordinateSystem::YDown
        };

        let svg = format!(
            r#"<svg width="{page_width}mm" height="{page_height}mm" viewBox="0 0 {page_width} {page_height}" style="overflow:visible"
                xmlns="http://www.w3.org/2000/svg">
                <path d="M {x0},{y0} H {x1} V {y1} H {x0} Z" fill="none" stroke="black"/></svg>"#
        );
        let doc = roxmltree::Document::parse(&svg).unwrap();

        let config = ConversionConfig {
            dpi,
            origin: [Some(origin_x), Some(origin_y)],
            ..ConversionConfig::default()
        };
        let min = svg_to_turtle(
            &doc,
            &config,
            ConversionOptions::default(),
            BoundsTurtle::default(),
            coordinate_system,
        )
        .bounds
        .unwrap()
        .min;

        let expected_min = match coordinate_system {
            CoordinateSystem::YDown => point(origin_x + x0.max(0.0), origin_y + y0.max(0.0)),
            CoordinateSystem::YUp => point(
                origin_x + x0.max(0.0),
                origin_y + (page_height - y1).max(0.0),
            ),
        };

        assert!(
            (min - expected_min).length() < 1e-4,
            "{coordinate_system:?}: expected {expected_min:?}, got {min:?}"
        );
    }
}
