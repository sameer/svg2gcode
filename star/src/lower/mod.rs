use std::{borrow::Cow, fmt::Debug};

use lyon_geom::{Box2D, Point, euclid::default::Transform2D};
use roxmltree::{Document, Node};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};
use svgtypes::Length;
use uom::si::{
    f64::Length as UomLength,
    length::{inch, millimeter},
};

use crate::{
    lower::{
        elements::{ClipPathState, UseState, ViewportState},
        selector::SelectorList,
        visit::ExpansionState,
    },
    turtle::{
        CleanupTurtle, CoordinateSystem, DpiConvertingTurtle, PreprocessTurtle,
        StrokeCollectingTurtle, Terrarium, Turtle,
        elements::{Stroke, minimize_travel_time},
    },
};

mod elements;
#[cfg(feature = "serde")]
mod length_serde;
mod selector;
mod style;
mod transform;
mod units;
mod visit;

pub use selector::validate as validate_selector_filter;

/// High-level output configuration
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct ConversionConfig {
    /// Dots per inch for pixels, picas, points, etc.
    pub dpi: f64,
    /// Set the position in millimeters of the page's origin corner (see [`CoordinateSystem`]).
    ///
    /// If the drawing has negative coordiantes, it is shifted so it starts at the origin.
    ///
    /// Setting an axis to `None` disables the behavior.
    pub origin: [Option<f64>; 2],
    /// Set extra attribute to add when printing node name
    pub extra_attribute_name: Option<String>,
    /// Reorder paths to minimize travel time
    pub optimize_path_order: bool,
    /// CSS selector to filter which SVG elements are converted.
    ///
    /// Only the `:not`, `:is`, and `:has` pseudo classes are supported.
    ///
    /// <https://developer.mozilla.org/en-US/docs/Web/CSS/Guides/Selectors>
    pub selector_filter: Option<String>,
    pub starting_point: [Option<f64>; 2],
    /// Uniformly scale the drawing so it fits within an area of this width and height in millimeters.
    ///
    /// The drawing's tight bounding box is scaled (up or down) while preserving its aspect ratio,
    /// then placed with its corner at [`ConversionConfig::origin`] (an empty origin axis is treated as `0`).
    ///
    /// Setting an axis to `None` leaves that axis unconstrained. Setting both to `None` disables the behavior.
    pub fit_to_area: [Option<f64>; 2],
    /// Only shrink drawings that are too large for [`ConversionConfig::fit_to_area`].
    ///
    /// Drawings that already fit keep their size, but are still moved to the origin.
    pub fit_shrink_only: bool,
    /// Trace the outline of filled shapes that have no stroke, so they are drawn instead of ignored.
    ///
    /// Useful for SVGs traced from images, which are often made of filled shapes only.
    pub fill_as_outline: bool,
    /// Skip paths whose width and height are both smaller than this, in millimeters.
    ///
    /// Removes specks such as dithering from traced images. Measured on the final drawing,
    /// after scaling. `None` disables the behavior.
    pub min_shape_size: Option<f64>,
    /// Simplify paths so they stay within this distance of the original, in millimeters.
    ///
    /// Removes detail finer than the pen, such as wobble from tracing. Simplified paths are made of
    /// straight lines only. Measured on the final drawing, after scaling. `None` disables the behavior.
    pub simplify: Option<f64>,
}

const fn zero_origin() -> [Option<f64>; 2] {
    [Some(0.); 2]
}

impl Default for ConversionConfig {
    fn default() -> Self {
        Self {
            dpi: 96.0,
            origin: zero_origin(),
            extra_attribute_name: None,
            optimize_path_order: false,
            selector_filter: None,
            starting_point: zero_origin(),
            fit_to_area: [None; 2],
            fit_shrink_only: false,
            fill_as_outline: false,
            min_shape_size: None,
            simplify: None,
        }
    }
}

/// Options are specific to this conversion.
///
/// This is separate from [`ConversionConfig`] to support bulk processing in the web interface.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ConversionOptions {
    /// Width and height override
    ///
    /// Useful when an SVG does not have a set width and height or you want to override it.
    #[cfg_attr(feature = "serde", serde(with = "length_serde"))]
    pub dimensions: [Option<Length>; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplatedExpansion {
    Use,
    Pattern,
    Marker,
    ClipPath,
}

/// Maps SVG [`Node`]s and their attributes into operations on a [`Terrarium`]
#[derive(Debug)]
struct ConversionVisitor<'a, 'input, T: Turtle> {
    terrarium: Terrarium<T>,
    /// Whether to flip the Y axis to convert from SVG (Y-down) to the output coordinate system (Y-up?).
    coordinate_system: CoordinateSystem,
    name_stack: Vec<Cow<'input, str>>,
    config: &'a ConversionConfig,
    options: ConversionOptions,
    /// Parsed CSS include selector — only draw elements that match (or are inside a matching ancestor)
    selector_filter: Option<selector::SelectorList>,
    /// Resolved CSS class rules
    css_rules: &'a style::CssRules<'input>,
    viewport: ViewportState,
    expansions: ExpansionState,
    use_state: UseState,
    /// Nodes active in the current DFS visit call.
    visiting: Vec<roxmltree::NodeId>,
    clip_paths: ClipPathState,
}

impl<T: Turtle> ConversionVisitor<'_, '_, T> {
    fn comment(&mut self) {
        self.terrarium.comment(self.name_stack.join(" > "));
    }

    fn begin(&mut self) {
        if self.coordinate_system == CoordinateSystem::YUp {
            // Part 1 of converting from SVG (Y-down) to output (Y-up) coordinates
            self.terrarium.push_transform(Transform2D::scale(1., -1.));
        }
    }

    fn end(&mut self) {
        if self.coordinate_system == CoordinateSystem::YUp {
            self.terrarium.pop_transform();
        }
    }
}

/// Drives any [`Turtle`] implementation through the full SVG conversion pipeline.
///
/// This is the generic entry point for custom backends. The turtle receives resolved,
/// absolute, world-space geometry in millimeters after all SVG transforms, DPI conversion,
/// and optional origin alignment have been applied.
///
/// Path optimization (TSP reordering) is applied automatically when
/// [`ConversionConfig::optimize_path_order`] is `true`.
///
/// The turtle is returned so callers can extract its internal state (e.g. generated output).
pub fn svg_to_turtle<T: Turtle>(
    doc: &Document,
    config: &ConversionConfig,
    options: ConversionOptions,
    turtle: T,
    coordinate_system: CoordinateSystem,
) -> T {
    let selector_filter = config
        .selector_filter
        .as_deref()
        .map(|s| selector::SelectorList::parse(s).expect("invalid selector_filter"));

    let css_rules = style::parse_css(doc);

    let bounding_box_generator = || {
        let mut visitor = ConversionVisitor {
            terrarium: Terrarium::new(DpiConvertingTurtle::new(
                config.dpi,
                PreprocessTurtle::default(),
            )),
            coordinate_system,
            config,
            options: options.clone(),
            name_stack: vec![],
            selector_filter: selector_filter.clone(),
            css_rules: &css_rules,
            viewport: ViewportState::default(),
            expansions: ExpansionState::default(),
            use_state: UseState::default(),
            visiting: vec![],
            clip_paths: ClipPathState::default(),
        };

        visitor.begin();
        visit::depth_first_visit(doc, &mut visitor);
        visitor.end();

        visitor.terrarium.finish().into_inner()
    };

    // Convert from millimeters to user units
    let mm_to_user_units = |mm: f64| UomLength::new::<millimeter>(mm).get::<inch>() * config.dpi;

    let starting_point = config.starting_point.map(|dim| dim.map(mm_to_user_units));

    let origin_transform = if config.fit_to_area.iter().any(Option::is_some) {
        fit_to_area_transform(
            bounding_box_generator().into_stroke_bounding_box(),
            config.fit_to_area,
            config.fit_shrink_only,
            config.origin,
            mm_to_user_units,
        )
    } else {
        // Include the origin so drawings within the page keep their layout.
        let page_bounding_box = || {
            bounding_box_generator()
                .into_inner()
                .map_or_else(Box2D::default, |bb| {
                    Box2D::from_points([Point::zero(), bb.min, bb.max])
                })
        };
        match config.origin {
            [None, Some(origin_y)] => {
                let bb = page_bounding_box();
                Transform2D::translation(0., mm_to_user_units(origin_y - bb.min.y))
            }
            [Some(origin_x), None] => {
                let bb = page_bounding_box();
                Transform2D::translation(mm_to_user_units(origin_x - bb.min.x), 0.)
            }
            [Some(origin_x), Some(origin_y)] => {
                let bb = page_bounding_box();
                Transform2D::translation(
                    mm_to_user_units(origin_x - bb.min.x),
                    mm_to_user_units(origin_y - bb.min.y),
                )
            }
            [None, None] => Transform2D::identity(),
        }
    };

    let mut conversion_visitor = ConversionVisitor {
        terrarium: Terrarium::new(DpiConvertingTurtle::new(
            config.dpi,
            CleanupTurtle::new(turtle, config.min_shape_size, config.simplify),
        )),
        coordinate_system,
        config,
        options: options.clone(),
        name_stack: vec![],
        selector_filter: selector_filter.clone(),
        css_rules: &css_rules,
        viewport: ViewportState::default(),
        expansions: ExpansionState::default(),
        use_state: UseState::default(),
        visiting: vec![],
        clip_paths: ClipPathState::default(),
    };

    conversion_visitor
        .terrarium
        .push_transform(origin_transform);
    conversion_visitor.begin();

    if config.optimize_path_order {
        let strokes = svg_to_optimized_strokes(
            doc,
            config,
            options,
            origin_transform,
            selector_filter,
            &css_rules,
            coordinate_system,
            starting_point,
        );
        conversion_visitor.terrarium.apply_strokes(strokes);
    } else {
        visit::depth_first_visit(doc, &mut conversion_visitor);
    }

    conversion_visitor.end();
    conversion_visitor.terrarium.pop_transform();

    conversion_visitor
        .terrarium
        .finish()
        .into_inner()
        .into_inner()
}

/// Builds a transform (in user units) that uniformly scales the drawing's bounding box `bb` (in mm)
/// to fit within `area` (in mm) and moves its corner to `origin` (in mm).
///
/// Axes of `area` that are `None` do not constrain the scale. Degenerate (zero-size) axes are ignored.
/// With `shrink_only`, the scale never exceeds `1`.
fn fit_to_area_transform(
    bb: Option<Box2D<f64>>,
    area: [Option<f64>; 2],
    shrink_only: bool,
    origin: [Option<f64>; 2],
    mm_to_user_units: impl Fn(f64) -> f64,
) -> Transform2D<f64> {
    let Some(bb) = bb else {
        return Transform2D::identity();
    };
    let size = [bb.width(), bb.height()];
    let scale = area
        .iter()
        .zip(size)
        .filter_map(|(target, actual)| match target {
            Some(target) if *target > 0. && actual > f64::EPSILON => Some(target / actual),
            _ => None,
        })
        .reduce(f64::min)
        .unwrap_or(1.);
    let scale = if shrink_only { scale.min(1.) } else { scale };
    let [origin_x, origin_y] = origin.map(|o| o.unwrap_or(0.));

    Transform2D::translation(-mm_to_user_units(bb.min.x), -mm_to_user_units(bb.min.y))
        .then_scale(scale, scale)
        .then_translate(lyon_geom::vector(
            mm_to_user_units(origin_x),
            mm_to_user_units(origin_y),
        ))
}

#[allow(clippy::too_many_arguments)]
fn svg_to_optimized_strokes<'a, 'input>(
    doc: &Document<'input>,
    config: &'a ConversionConfig,
    options: ConversionOptions,
    origin_transform: Transform2D<f64>,
    selector_filter: Option<SelectorList>,
    css_rules: &'a style::CssRules<'input>,
    coordinate_system: CoordinateSystem,
    starting_point: [Option<f64>; 2],
) -> Vec<Stroke> {
    let mut collect_visitor = ConversionVisitor {
        terrarium: Terrarium::new(StrokeCollectingTurtle::default()),
        coordinate_system,
        config,
        options,
        name_stack: vec![],
        selector_filter,
        css_rules,
        viewport: ViewportState::default(),
        expansions: ExpansionState::default(),
        use_state: UseState::default(),
        visiting: vec![],
        clip_paths: ClipPathState::default(),
    };
    collect_visitor.terrarium.push_transform(origin_transform);
    collect_visitor.begin();
    visit::depth_first_visit(doc, &mut collect_visitor);
    collect_visitor.end();
    collect_visitor.terrarium.pop_transform();
    let strokes = collect_visitor.terrarium.finish().into_strokes();
    minimize_travel_time(strokes, starting_point)
}

fn node_name<'input>(node: Node<'_, 'input>, attr_to_print: Option<&str>) -> Cow<'input, str> {
    let tag = node.tag_name().name();

    node.attribute("id")
        .map(|id| {
            Cow::Owned(
                if let Some(attr_val) = attr_to_print.and_then(|a| node.attribute(a)) {
                    [tag, "#", id, " ( ", attr_val, " ) "].concat()
                } else {
                    [tag, "#", id].concat()
                },
            )
        })
        .unwrap_or(Cow::Borrowed(tag))
}

#[cfg(all(test, feature = "serde"))]
mod test {
    use svgtypes::LengthUnit;

    use super::*;

    #[test]
    fn serde_conversion_options_is_correct() {
        let default_struct = ConversionOptions::default();
        let default_json = r#"{"dimensions":[null,null]}"#;

        assert_eq!(
            serde_json::to_string(&default_struct).unwrap(),
            default_json
        );
        assert_eq!(
            serde_json::from_str::<ConversionOptions>(default_json).unwrap(),
            default_struct
        );
    }

    #[test]
    fn serde_conversion_options_with_single_dimension_is_correct() {
        let mut r#struct = ConversionOptions::default();
        r#struct.dimensions[0] = Some(Length {
            number: 4.,
            unit: LengthUnit::Mm,
        });
        let json = r#"{"dimensions":[{"number":4.0,"unit":"Mm"},null]}"#;

        assert_eq!(serde_json::to_string(&r#struct).unwrap(), json);
        assert_eq!(
            serde_json::from_str::<ConversionOptions>(json).unwrap(),
            r#struct
        );
    }

    #[test]
    fn serde_conversion_options_with_both_dimensions_is_correct() {
        let r#struct = ConversionOptions {
            dimensions: [
                Some(Length {
                    number: 4.,
                    unit: LengthUnit::Mm,
                }),
                Some(Length {
                    number: 10.5,
                    unit: LengthUnit::In,
                }),
            ],
        };
        let json = r#"{"dimensions":[{"number":4.0,"unit":"Mm"},{"number":10.5,"unit":"In"}]}"#;

        assert_eq!(serde_json::to_string(&r#struct).unwrap(), json);
        assert_eq!(
            serde_json::from_str::<ConversionOptions>(json).unwrap(),
            r#struct
        );
    }
}
