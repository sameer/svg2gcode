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
        visit::ExpansionState,
    },
    turtle::{
        CoordinateSystem, DpiConvertingTurtle, Geometry, PreprocessTurtle, StrokeCollectingTurtle,
        Terrarium, Turtle,
        elements::{
            Stroke, bridge_pen_down_gaps, dedupe_strokes, drop_overlapping_strokes,
            join_collinear_overlaps, merge_connected_strokes, minimize_travel_time, stitch_strokes,
        },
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
    /// Remove strokes that duplicate the geometry of an earlier stroke
    /// (CAD/blender exports often emit the same shape many times).
    pub deduplicate: bool,
    /// Maximum distance in millimeters at which two parallel strokes count as
    /// the same ink.
    ///
    /// The geometric dedup pass drops a stroke when it is fully covered by
    /// earlier geometry at this distance. Set it to your pen width (1 mm is a
    /// clean default for a 0.7 mm ballpoint). `0` disables the geometric pass;
    /// exact duplicates are still removed while [`Self::deduplicate`] is on.
    pub dedupe_tolerance_mm: f64,
    /// Bridge gaps up to this many **paper** millimeters with the pen down
    /// instead of lifting.
    ///
    /// A connector is only drawn when it runs along ink that is already in the
    /// drawing, so it cannot show. `0` always lifts.
    pub pen_down_bridge_mm: f64,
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
            deduplicate: true,
            dedupe_tolerance_mm: 1.0,
            pen_down_bridge_mm: 0.5,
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

    let mut collect_visitor = ConversionVisitor {
        terrarium: Terrarium::new(StrokeCollectingTurtle::default()),
        coordinate_system,
        config,
        options,
        name_stack: vec![],
        selector_filter: selector_filter.clone(),
        css_rules: &css_rules,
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
    let Geometry {
        strokes,
        fill_regions,
        #[cfg(feature = "image")]
        images,
    } = collect_visitor.terrarium.finish().into_geometry();

    let strokes = clean_strokes(strokes, config);

    let strokes = if config.optimize_path_order {
        minimize_travel_time(strokes, starting_point)
    } else {
        strokes
    };

    let stitch_tolerance = mm_to_user_units_at_dpi(STITCH_TOLERANCE_MM, config.dpi);
    let strokes = bridge_pen_down_gaps(
        strokes,
        stitch_tolerance,
        bridge_tolerance(config),
        mm_to_user_units_at_dpi(BRIDGE_INVISIBLE_MM, config.dpi),
        mm_to_user_units_at_dpi(BRIDGE_INK_RADIUS_MM, config.dpi),
    );
    let strokes = merge_connected_strokes(strokes, stitch_tolerance);

    let mut terrarium = Terrarium::new(DpiConvertingTurtle::new(config.dpi, turtle));
    #[cfg(feature = "image")]
    terrarium.apply_images(images);
    terrarium.apply_fills(fill_regions);
    terrarium.apply_strokes(strokes);
    terrarium.finish().into_inner()
}

/// Tolerance for treating two stroke endpoints as coincident, in paper
/// millimeters.
const STITCH_TOLERANCE_MM: f64 = 0.05;

/// Gaps below this many paper millimeters are bridged with the pen down
/// without looking for ink: such a connector is narrower than the pen.
const BRIDGE_INVISIBLE_MM: f64 = 0.3;

/// How close a longer pen-down connector must stay to existing ink, in paper
/// millimeters.
const BRIDGE_INK_RADIUS_MM: f64 = 0.3;

/// Relative cap on the geometric overlap tolerance: a fraction of the drawing
/// diagonal, so small drawings are not treated as one big duplicate.
const OVERLAP_TOLERANCE_FRACTION: f64 = 0.005;

fn mm_to_user_units_at_dpi(mm: f64, dpi: f64) -> f64 {
    UomLength::new::<millimeter>(mm).get::<inch>() * dpi
}

fn bridge_tolerance(config: &ConversionConfig) -> f64 {
    let mm = config.pen_down_bridge_mm;
    if !mm.is_finite() || mm <= 0.0 {
        return 0.0;
    }
    mm_to_user_units_at_dpi(mm, config.dpi)
}

fn clean_strokes(strokes: Vec<Stroke>, config: &ConversionConfig) -> Vec<Stroke> {
    if !config.deduplicate {
        return strokes;
    }
    let strokes = dedupe_strokes(strokes);
    let stitch_tolerance = mm_to_user_units_at_dpi(STITCH_TOLERANCE_MM, config.dpi);
    let strokes = stitch_strokes(strokes, stitch_tolerance);
    let strokes = join_collinear_overlaps(strokes, stitch_tolerance);

    let requested_mm = config.dedupe_tolerance_mm;
    if !requested_mm.is_finite() || requested_mm <= 0.0 {
        return strokes;
    }
    let diagonal_mm = strokes
        .iter()
        .map(Stroke::bounding_box)
        .reduce(|a, b| Box2D::from_points(a.min, [a.max, b.min, b.max]))
        .map_or(0.0, |bb| (bb.max - bb.min).length() * 25.4 / config.dpi);
    let tolerance_mm = requested_mm.min(OVERLAP_TOLERANCE_FRACTION * diagonal_mm);
    drop_overlapping_strokes(strokes, mm_to_user_units_at_dpi(tolerance_mm, config.dpi))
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

#[cfg(test)]
mod cleanup_tests {
    use roxmltree::Document;

    use super::*;

    fn strokes(svg: &str, config: &ConversionConfig) -> Vec<Stroke> {
        let doc = Document::parse(svg).unwrap();
        svg_to_turtle(
            &doc,
            config,
            ConversionOptions::default(),
            StrokeCollectingTurtle::default(),
            CoordinateSystem::YDown,
        )
        .into_strokes()
    }

    #[test]
    fn duplicate_strokes_are_removed_and_touching_chains_stitched() {
        let svg = r#"<svg width="100" height="100" viewBox="0 0 100 100">
            <line x1="0" y1="10" x2="20" y2="10" stroke="black"/>
            <line x1="0" y1="10" x2="20" y2="10" stroke="black"/>
            <line x1="30" y1="20" x2="40" y2="20" stroke="black"/>
            <line x1="40" y1="20" x2="50" y2="20" stroke="black"/>
        </svg>"#;
        let config = ConversionConfig {
            dpi: 25.4,
            origin: [None, None],
            optimize_path_order: false,
            ..Default::default()
        };
        let cleaned = strokes(svg, &config);
        assert_eq!(cleaned.len(), 2);
        let chain = cleaned
            .iter()
            .find(|stroke| {
                stroke.commands().len() == 1 && (stroke.end_point().x - 50.).abs() < 1e-6
            })
            .expect("touching collinear segments should form one stroke");
        assert!((chain.start_point().x - 30.).abs() < 1e-6);

        let raw = strokes(
            svg,
            &ConversionConfig {
                deduplicate: false,
                pen_down_bridge_mm: 0.,
                ..config
            },
        );
        assert!(raw.len() >= 3, "cleanup off keeps the duplicates");
    }
}
