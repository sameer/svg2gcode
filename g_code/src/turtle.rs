use std::{borrow::Cow, fmt::Debug};

use ::g_code::{
    command,
    emit::{Field, Token, Value, command::Command},
};
use rust_decimal::{Decimal, prelude::*};
use svg2star::{
    geom::{
        curves::{LineSegment, SvgArc},
        flatten::{ArcOrLineSegment, Flatten, FlattenWithArcs},
        primitives::Point,
        traits::ParamCurve,
    },
    turtle::{
        Turtle,
        elements::{DrawCommand, Shape, Stroke},
    },
};

use crate::machine::Machine;

/// Maps path segments into g-code operations
#[derive(Debug)]
pub struct GCodeTurtle<'input> {
    pub machine: Machine<'input>,
    pub tolerance: Decimal,
    pub feedrate: Decimal,
    pub program: Vec<Token<'input>>,
    last_position: Option<(Decimal, Decimal)>,
    /// Whether the current stroke has already set the feedrate.
    ///
    /// `F` is modal, so it only needs to be given on the first cutting move of a stroke.
    feedrate_set: bool,
}

impl<'input> GCodeTurtle<'input> {
    pub fn new(machine: Machine<'input>, tolerance: Decimal, feedrate: Decimal) -> Self {
        Self {
            machine,
            tolerance,
            feedrate,
            program: vec![],
            last_position: None,
            feedrate_set: false,
        }
    }
    /// Rounds `val` to the number of decimal places in [`Self::tolerance`].
    ///
    /// i.e. 3 decimal places for 0.002
    fn round(&self, val: f64) -> Decimal {
        let places = self.tolerance.scale();
        Decimal::from_f64(val).unwrap_or_default().round_dp(places)
    }

    /// Tolerance passed to curve flattening calls for line segments.
    ///
    /// Reserves some headroom so that [`Self::round`] won't take
    /// the measurement outside of the overall tolerance bounds.
    ///
    /// i.e. e.g. 0.002 & 3 dp returns 0.0015 so we have +/- 0.0005
    fn flattening_tolerance(&self) -> f64 {
        let rounding_epsilon = Decimal::new(5, self.tolerance.scale() + 1);
        if rounding_epsilon < self.tolerance {
            self.tolerance - rounding_epsilon
        } else {
            self.tolerance
        }
        .as_f64()
    }

    /// Tolerance passed to curve flattening calls when circular interpolation is used.
    ///
    /// For G2/G3 arcs, X, Y, and R are all rounded independently.
    /// The worst-case combined error is:
    /// - endpoint 2D: `rounding_epsilon * sqrt(2)`
    /// - radius: `rounding_epsilon`
    /// - total: `rounding_epsilon * (sqrt(2) + 1)`
    fn arc_flattening_tolerance(&self) -> f64 {
        let rounding_epsilon = Decimal::new(5, self.tolerance.scale() + 1)
            * Decimal::from_f64(std::f64::consts::SQRT_2 + 1.).unwrap();
        if rounding_epsilon < self.tolerance {
            self.tolerance - rounding_epsilon
        } else {
            self.tolerance
        }
        .as_f64()
    }

    /// Emits a cutting move, adding the feedrate if this stroke hasn't set it yet.
    fn push_cutting_move(&mut self, mut command: Command<'input>) {
        if !self.feedrate_set {
            command
                .push(Field {
                    letters: Cow::Borrowed("F"),
                    value: Value::from(self.feedrate),
                })
                .expect("cutting moves accept a feedrate");
            self.feedrate_set = true;
        }
        self.program.extend(command.into_token_iter());
    }

    fn push_line_to(&mut self, to: Point) {
        let x = self.round(to.x);
        let y = self.round(to.y);
        if self.last_position == Some((x, y)) {
            return;
        }
        self.last_position = Some((x, y));
        self.push_cutting_move(command!(LinearInterpolation { X: x, Y: y }));
    }

    fn push_circular_interpolation(&mut self, svg_arc: SvgArc) {
        if svg_arc.is_straight_line() {
            self.push_line_to(svg_arc.to);
            return;
        }

        if svg_arc.flags.large_arc {
            let (left, right) = svg_arc.to_arc().split(0.5);
            self.push_circular_interpolation(left.to_svg_arc());
            self.push_circular_interpolation(right.to_svg_arc());
            return;
        }

        let x = self.round(svg_arc.to.x);
        let y = self.round(svg_arc.to.y);
        if self.last_position == Some((x, y)) {
            return;
        }
        self.last_position = Some((x, y));

        let r = self.round(svg_arc.radii.x);
        if r.is_zero() {
            self.push_cutting_move(command!(LinearInterpolation { X: x, Y: y }));
        } else if svg_arc.flags.sweep {
            self.push_cutting_move(command!(CounterclockwiseCircularInterpolation {
                X: x,
                Y: y,
                R: r,
            }));
        } else {
            self.push_cutting_move(command!(ClockwiseCircularInterpolation {
                X: x,
                Y: y,
                R: r,
            }));
        }
    }

    fn tool_on(&mut self) {
        self.program.extend(self.machine.tool_on());
        if let Some(seq) = self.machine.absolute() {
            self.program.extend(seq);
        }
    }

    fn tool_off(&mut self) {
        let len_before = self.program.len();
        self.program.extend(self.machine.tool_off());
        if self.program.len() > len_before {
            self.last_position = None;
        }
        if let Some(seq) = self.machine.absolute() {
            self.program.extend(seq);
        }
    }
}

impl Turtle for GCodeTurtle<'_> {
    fn begin(&mut self) {
        self.program
            .extend(command!(UnitsMillimeters {}).into_token_iter());
        if let Some(seq) = self.machine.absolute() {
            self.program.extend(seq);
        }
        self.program.extend(self.machine.program_begin());
        if let Some(seq) = self.machine.absolute() {
            self.program.extend(seq);
        }
    }

    fn end(&mut self) {
        self.program.extend(self.machine.tool_off());
        if let Some(seq) = self.machine.absolute() {
            self.program.extend(seq);
        }
        self.program.extend(self.machine.program_end());
    }

    fn stroke(&mut self, stroke: Stroke) {
        let start = stroke.start_point();

        self.tool_off();

        // Comments should be inline after tool_off but before a rapid move.
        if let Some(comment) = stroke.comment() {
            self.program.push(Token::Comment {
                is_inline: false,
                inner: Cow::Owned(comment.to_owned()),
            });
        }

        let start_pos = (self.round(start.x), self.round(start.y));
        if self.last_position != Some(start_pos) {
            self.program.extend(
                command!(RapidPositioning {
                    X: start_pos.0,
                    Y: start_pos.1,
                })
                .into_token_iter(),
            );
            self.last_position = Some(start_pos);
        }
        self.tool_on();
        // The tool on sequence or another program may have changed the feedrate since the last stroke.
        self.feedrate_set = false;

        for command in stroke.into_commands() {
            match command {
                DrawCommand::LineTo(LineSegment { from: _, to }) => {
                    self.push_line_to(to);
                }
                DrawCommand::Arc(svg_arc) => {
                    if self
                        .machine
                        .supported_functionality()
                        .circular_interpolation
                    {
                        for segment in
                            FlattenWithArcs::flattened(&svg_arc, self.arc_flattening_tolerance())
                        {
                            match segment {
                                ArcOrLineSegment::Arc(arc) => {
                                    self.push_circular_interpolation(arc);
                                }
                                ArcOrLineSegment::Line(line) => {
                                    self.push_line_to(line.to);
                                }
                            }
                        }
                    } else {
                        for point in
                            Flatten::flattened(&svg_arc.to_arc(), self.flattening_tolerance())
                        {
                            self.push_line_to(point);
                        }
                    }
                }
                DrawCommand::CubicBezier(cbs) => {
                    if self
                        .machine
                        .supported_functionality()
                        .circular_interpolation
                    {
                        for segment in
                            FlattenWithArcs::flattened(&cbs, self.arc_flattening_tolerance())
                        {
                            match segment {
                                ArcOrLineSegment::Arc(arc) => {
                                    self.push_circular_interpolation(arc);
                                }
                                ArcOrLineSegment::Line(line) => {
                                    self.push_line_to(line.to);
                                }
                            }
                        }
                    } else {
                        for point in Flatten::flattened(&cbs, self.flattening_tolerance()) {
                            self.push_line_to(point);
                        }
                    }
                }
                DrawCommand::QuadraticBezier(qbs) => {
                    if self
                        .machine
                        .supported_functionality()
                        .circular_interpolation
                    {
                        for segment in
                            FlattenWithArcs::flattened(&qbs, self.arc_flattening_tolerance())
                        {
                            match segment {
                                ArcOrLineSegment::Arc(arc) => {
                                    self.push_circular_interpolation(arc);
                                }
                                ArcOrLineSegment::Line(line) => {
                                    self.push_line_to(line.to);
                                }
                            }
                        }
                    } else {
                        for point in Flatten::flattened(&qbs, self.flattening_tolerance()) {
                            self.push_line_to(point);
                        }
                    }
                }
            }
        }
    }

    #[cfg(feature = "image")]
    fn image(&mut self, _image: svg2star::turtle::elements::RasterImage) {
        // TODO (?)
    }

    fn fill(&mut self, _shape: Shape) {
        // TODO
    }
}
