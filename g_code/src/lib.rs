//! Implementation of SVG to G-code conversion.

#![cfg_attr(not(test), deny(unused_crate_dependencies))]

use g_code::emit::Token;
use lyon_geom::Box2D;
use roxmltree::Document;
use rust_decimal::{Decimal, prelude::FromPrimitive};
use svg2star::{
    lower::{ConversionOptions, svg_to_turtle},
    turtle::CoordinateSystem,
};

pub use self::{
    bounds::{OutOfBounds, check_bed_bounds},
    machine::Machine,
    turtle::GCodeTurtle,
};
use crate::config::GCodeConfig;

/// Checks that generated paths stay within the machine's bed.
mod bounds;
pub mod config;
/// Emulates the generic state of an arbitrary machine that runs G-Code.
pub mod machine;
/// Drives G-Code generation.
mod turtle;

#[cfg(test)]
mod tests;

/// Top-level function for converting an SVG [`Document`] into g-code
pub fn svg_to_gcode<'a, 'input: 'a>(
    doc: &'a Document,
    config: &GCodeConfig,
    options: ConversionOptions,
    machine: Machine<'input>,
) -> Vec<Token<'input>> {
    svg_to_gcode_with_bounds(doc, config, options, machine).0
}

/// Like [`svg_to_gcode`], but also returns the bounding box (in mm) of everything drawn with the tool on.
///
/// Pass the bounding box to [`check_bed_bounds`] to verify it fits on the machine's bed.
/// It is `None` when nothing was drawn.
pub fn svg_to_gcode_with_bounds<'a, 'input: 'a>(
    doc: &'a Document,
    config: &GCodeConfig,
    options: ConversionOptions,
    machine: Machine<'input>,
) -> (Vec<Token<'input>>, Option<Box2D<f64>>) {
    let gcode_turtle = self::turtle::GCodeTurtle {
        machine,
        tolerance: Decimal::from_f64(config.tolerance)
            .unwrap_or_default()
            .normalize(),
        feedrate: Decimal::from_f64(config.feedrate)
            .unwrap_or_default()
            .normalize(),
        program: vec![],
        bounds: None,
    };
    let turtle = svg_to_turtle(
        doc,
        &config.inner,
        options,
        gcode_turtle,
        CoordinateSystem::YUp,
    );
    (turtle.program, turtle.bounds)
}
