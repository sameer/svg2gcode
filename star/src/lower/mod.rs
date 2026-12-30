use std::{borrow::Cow, fmt::Debug};

use roxmltree::{Document, Node};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};
use svgtypes::Length;
use uom::si::{
    f64::Length as UomLength,
    length::{inch, millimeter},
};

use crate::{
    geom::primitives::{Box2D, Point, Transform},
    lower::{
        elements::{ClipPathState, UseState, ViewportState},
        selector::SelectorList,
        visit::ExpansionState,
    },
    turtle::{
        CoordinateSystem, DpiConvertingTurtle, PreprocessTurtle, StrokeCollectingTurtle, Terrarium,
        Turtle,
        elements::{Stroke, minimize_travel_time},
    },
};

mod elements;
#[cfg(feature = "serde")]
mod length_serde;
mod selector;
mod style;
#[cfg(test)]
pub(crate) mod test_generators;
mod transform;
mod units;
mod visit;

pub use selector::validate as validate_selector_filter;

/// High-level output configuration
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct ConversionConfig {
    /// Dots per inch for scaling pixel and unitless SVG units.
    ///
    /// Physical units (`mm`, `cm`, `in`, `pt`, `pc`) remain invariant regardless of DPI.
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
}

const fn zero_origin() -> [Option<f64>; 2] {
    [Some(0.); 2]
}

impl Default for ConversionConfig {
    fn default() -> Self {
        Self {
            dpi: units::CSS_DEFAULT_DPI,
            origin: zero_origin(),
            extra_attribute_name: None,
            optimize_path_order: false,
            selector_filter: None,
            starting_point: zero_origin(),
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
            self.terrarium.push_transform(Transform::scale(1., -1.));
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
            viewport: ViewportState::new(config.dpi),
            expansions: ExpansionState::default(),
            use_state: UseState::default(),
            visiting: vec![],
            clip_paths: ClipPathState::default(),
        };

        visitor.begin();
        visit::depth_first_visit(doc, &mut visitor);
        visitor.end();

        visitor
            .terrarium
            .finish()
            .into_inner()
            .into_inner()
            // Include the origin so drawings within the page keep their layout.
            .map_or_else(Box2D::default, |bb| {
                Box2D::from_points(Point::zero(), [bb.min, bb.max])
            })
    };

    // Convert from millimeters to user units
    let mm_to_user_units = |mm: f64| UomLength::new::<millimeter>(mm).get::<inch>() * config.dpi;

    let starting_point = config.starting_point.map(|dim| dim.map(mm_to_user_units));

    let origin_transform = match config.origin {
        [None, Some(origin_y)] => {
            let bb = bounding_box_generator();
            Transform::translation(0., mm_to_user_units(origin_y - bb.min.y))
        }
        [Some(origin_x), None] => {
            let bb = bounding_box_generator();
            Transform::translation(mm_to_user_units(origin_x - bb.min.x), 0.)
        }
        [Some(origin_x), Some(origin_y)] => {
            let bb = bounding_box_generator();
            Transform::translation(
                mm_to_user_units(origin_x - bb.min.x),
                mm_to_user_units(origin_y - bb.min.y),
            )
        }
        [None, None] => Transform::identity(),
    };

    let mut conversion_visitor = ConversionVisitor {
        terrarium: Terrarium::new(DpiConvertingTurtle::new(config.dpi, turtle)),
        coordinate_system,
        config,
        options: options.clone(),
        name_stack: vec![],
        selector_filter: selector_filter.clone(),
        css_rules: &css_rules,
        viewport: ViewportState::new(config.dpi),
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

    conversion_visitor.terrarium.finish().into_inner()
}

#[allow(clippy::too_many_arguments)]
fn svg_to_optimized_strokes<'a, 'input>(
    doc: &Document<'input>,
    config: &'a ConversionConfig,
    options: ConversionOptions,
    origin_transform: Transform,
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
        viewport: ViewportState::new(config.dpi),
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
    use hegel::{TestCase, generators as gs};
    use svgtypes::LengthUnit;

    use super::*;

    const ALL_LENGTH_UNITS: [LengthUnit; 10] = [
        LengthUnit::None,
        LengthUnit::Em,
        LengthUnit::Ex,
        LengthUnit::Px,
        LengthUnit::In,
        LengthUnit::Cm,
        LengthUnit::Mm,
        LengthUnit::Pt,
        LengthUnit::Pc,
        LengthUnit::Percent,
    ];

    #[hegel::composite]
    fn optional_length(tc: &TestCase) -> Option<Length> {
        tc.draw(gs::booleans()).then(|| {
            let number = tc.draw(
                gs::floats::<f64>()
                    .allow_nan(false)
                    .allow_infinity(false)
                    .allow_subnormal(false),
            );
            let unit = tc.draw(gs::sampled_from(&ALL_LENGTH_UNITS));
            Length { number, unit }
        })
    }

    #[hegel::test]
    fn serde_conversion_options_roundtrip(tc: TestCase) {
        let options = ConversionOptions {
            dimensions: tc.draw(gs::arrays(optional_length())),
        };
        let json = serde_json::to_string(&options).unwrap();
        let decoded: ConversionOptions = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, options);
    }

    #[test]
    fn serde_conversion_options_wire_format() {
        let options = ConversionOptions {
            dimensions: [
                Some(Length {
                    number: 4.0,
                    unit: LengthUnit::Mm,
                }),
                None,
            ],
        };
        assert_eq!(
            serde_json::to_string(&options).unwrap(),
            r#"{"dimensions":[{"number":4.0,"unit":"Mm"},null]}"#
        );
    }
}

#[cfg(test)]
mod pipeline_tests {
    use hegel::{TestCase, generators as gs};

    use super::{test_generators::svg_doc, *};
    use crate::turtle::elements::test_generators::coord;

    #[hegel::test]
    fn svg_to_turtle_emits_finite_strokes(tc: TestCase) {
        let generated = tc.draw(svg_doc(3));
        let xml = generated.to_xml();
        let doc = Document::parse(&xml).unwrap();

        let coord_sys = if tc.draw(gs::booleans()) {
            CoordinateSystem::YUp
        } else {
            CoordinateSystem::YDown
        };
        let optimize_path_order = tc.draw(gs::booleans());
        let dpi = tc.draw(coord(25.4, 600.0));
        let base_config = ConversionConfig {
            optimize_path_order,
            ..ConversionConfig::default()
        };
        let dpi_config = ConversionConfig {
            dpi,
            ..base_config.clone()
        };

        let base_strokes = svg_to_turtle(
            &doc,
            &base_config,
            ConversionOptions::default(),
            StrokeCollectingTurtle::default(),
            coord_sys,
        )
        .into_strokes();
        let dpi_strokes = svg_to_turtle(
            &doc,
            &dpi_config,
            ConversionOptions::default(),
            StrokeCollectingTurtle::default(),
            coord_sys,
        )
        .into_strokes();

        for stroke in &dpi_strokes {
            let bb = stroke.bounding_box();
            assert!(
                bb.min.x.is_finite()
                    && bb.min.y.is_finite()
                    && bb.max.x.is_finite()
                    && bb.max.y.is_finite(),
                "non-finite stroke bbox {bb:?} from SVG:\n{xml}"
            );
        }

        // Physical root units (mm, cm, in, pt, pc) are invariant across DPI;
        // pixel and unitless root units scale inversely with DPI.
        let expected_scale = if generated.is_physical_unit() {
            1.0
        } else {
            units::CSS_DEFAULT_DPI / dpi
        };
        let union_bbox = |strokes: &[Stroke]| {
            strokes
                .iter()
                .map(Stroke::bounding_box)
                .reduce(|a, b| a.union(&b))
        };
        match (union_bbox(&base_strokes), union_bbox(&dpi_strokes)) {
            (Some(base_bb), Some(dpi_bb)) => {
                let scale = dpi_bb
                    .size()
                    .length()
                    .max(base_bb.size().length() * expected_scale)
                    .max(1.0);
                let tol = 1e-4 * scale;
                for (actual, expected) in [
                    (dpi_bb.min.x, base_bb.min.x * expected_scale),
                    (dpi_bb.min.y, base_bb.min.y * expected_scale),
                    (dpi_bb.max.x, base_bb.max.x * expected_scale),
                    (dpi_bb.max.y, base_bb.max.y * expected_scale),
                ] {
                    assert!(
                        (actual - expected).abs() <= tol,
                        "DPI scaling mismatch (unit={:?}, dpi={dpi}, expected_scale={expected_scale}): actual={dpi_bb:?}, base={base_bb:?}\n{xml}",
                        generated.unit
                    );
                }
            }
            (None, None) => {}
            (base_bb, dpi_bb) => panic!(
                "stroke presence changed across DPI (unit={:?}, dpi={dpi}): base={base_bb:?}, dpi={dpi_bb:?}\n{xml}",
                generated.unit
            ),
        }
    }
}
