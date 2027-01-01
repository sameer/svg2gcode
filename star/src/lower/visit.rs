use std::{iter, str::FromStr};

use log::warn;
use roxmltree::{Document, Node};
use svgtypes::{Length, ViewBox};

use super::{
    ConversionVisitor, TemplatedExpansion,
    style::{calculate_presentation_attr, get_node_presentation_attr},
    transform::node_transform,
};
use crate::{
    lower::{
        elements::{
            CLIP_PATH_TAG_NAME, ClipPathElement, ContainerElement, PATTERN_TAG_NAME,
            PatternElement, SVG_TAG_NAME, SYMBOL_TAG_NAME, SimpleElement, USE_TAG_NAME,
            svg_explicit_dimensions,
        },
        node_name,
    },
    turtle::{Turtle, elements::FillRule},
};

const LINE_TAG_NAME: &str = "line";
pub const DEFS_TAG_NAME: &str = "defs";
const MARKER_TAG_NAME: &str = "marker";
const GROUP_TAG_NAME: &str = "g";
const ANCHOR_TAG_NAME: &str = "a";
const TEXT_TAG_NAME: &str = "text";
const TEXT_PATH_TAG_NAME: &str = "textPath";
const VIEW_TAG_NAME: &str = "view";
const MASK_TAG_NAME: &str = "mask";
#[cfg(feature = "image")]
use crate::lower::elements::{IMAGE_TAG_NAME, ImageElement};

#[derive(Debug, Clone, Default)]
pub struct ExpansionState {
    /// Stack of active template expansion scopes.
    stack: Vec<TemplatedExpansion>,
}

impl ExpansionState {
    fn is_expanding(&self) -> bool {
        !self.stack.is_empty()
    }

    pub(crate) fn push(&mut self, expansion: TemplatedExpansion) {
        self.stack.push(expansion);
    }

    pub(crate) fn pop_expected(&mut self, expected: TemplatedExpansion) {
        let popped = self.stack.pop();
        debug_assert_eq!(popped, Some(expected));
    }
}

pub trait XmlVisitor<'a, 'input> {
    fn visiting_mut(&mut self) -> &mut Vec<roxmltree::NodeId>;
    fn set_use_target(&mut self, target: Option<roxmltree::NodeId>);

    fn visit_dfs(
        &mut self,
        start: Node<'a, 'input>,
        expanding_template: Option<TemplatedExpansion>,
    ) {
        let doc = start.document();
        let mut stack = vec![(start, true)];

        while let Some((node, entering)) = stack.pop() {
            if !entering {
                self.visit_exit(node);
                self.visiting_mut().pop();
                continue;
            }
            if !self.should_visit(node, expanding_template) {
                continue;
            }

            let expand_use = node.tag_name().name() == USE_TAG_NAME && self.should_draw_node(node);
            self.visiting_mut().push(node.id());
            self.visit_enter(node);
            if expand_use && let Some(referenced) = resolve_href(doc, node) {
                if self.visiting_mut().contains(&referenced.id()) {
                    warn!("Cyclic <use> detected: {node:?}");
                } else {
                    self.set_use_target(Some(referenced.id()));
                    // Expand the target
                    self.visit_dfs(referenced, Some(TemplatedExpansion::Use));
                    self.set_use_target(None);
                }
                self.visit_exit(node);
                self.visiting_mut().pop();
            } else {
                stack.extend(
                    iter::once((node, false)).chain(node.children().rev().map(|n| (n, true))),
                );
            }
        }
    }

    fn should_visit(
        &self,
        node: Node<'a, 'input>,
        expanding_template: Option<TemplatedExpansion>,
    ) -> bool;
    fn should_draw_node(&self, node: Node<'a, 'input>) -> bool;
    fn visit_enter(&mut self, node: Node<'a, 'input>);
    fn visit_exit(&mut self, node: Node<'a, 'input>);
}

impl TemplatedExpansion {
    pub fn from_tag_name(tag_name: &str) -> Option<Self> {
        match tag_name {
            USE_TAG_NAME => Some(Self::Use),
            MARKER_TAG_NAME => Some(Self::Marker),
            PATTERN_TAG_NAME => Some(Self::Pattern),
            _ => None,
        }
    }
}

/// Used to skip over non-element nodes and unreferenced template elements.
fn is_renderable(node: Node, expanding_template: Option<TemplatedExpansion>) -> bool {
    let tag_name = node.tag_name().name();
    node.is_element()
        && !matches!(tag_name, DEFS_TAG_NAME | CLIP_PATH_TAG_NAME | MASK_TAG_NAME)
        // Template elements are not directly rendered, unless referenced
        && (expanding_template.is_some()
            || !matches!(tag_name, MARKER_TAG_NAME | PATTERN_TAG_NAME | SYMBOL_TAG_NAME))
}

fn find_node_by_id<'a, 'input>(doc: &'a Document<'input>, id: &str) -> Option<Node<'a, 'input>> {
    doc.root()
        .descendants()
        .find(|n| n.attribute("id").map(str::trim) == Some(id))
}

/// Parse a `url(#id)` reference, returning the fragment `id`.
pub fn parse_url_id(attr: &str) -> Option<&str> {
    let inner = attr.trim().strip_prefix("url(")?.strip_suffix(')')?.trim();
    inner.trim_matches(['\'', '"']).strip_prefix('#')
}

/// Resolve a `url(#id)` attribute value to a node in `doc`.
pub fn resolve_url_ref<'a, 'input: 'a>(
    doc: &'a Document<'input>,
    attr: &str,
) -> Option<Node<'a, 'input>> {
    parse_url_id(attr).and_then(|id| find_node_by_id(doc, id))
}

/// Resolve `href` or `xlink:href` on a `<use>` element to a document node.
/// Only fragment references (`#id`) within the same document are supported.
pub fn resolve_href<'a, 'input: 'a>(
    doc: &'a Document<'input>,
    node: Node<'a, 'input>,
) -> Option<Node<'a, 'input>> {
    let href = node
        .attribute("href")
        .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))?;
    let id = href.strip_prefix('#')?;
    find_node_by_id(doc, id)
}

/// When referenced, a pattern is typically `fill="url(#id)"`.
pub fn parse_view_box(node: Node) -> Option<ViewBox> {
    let attr = node.attribute("viewBox")?;
    match ViewBox::from_str(attr) {
        Ok(vb) if vb.w > 0. && vb.h > 0. => Some(vb),
        Ok(vb) => {
            warn!("Invalid viewBox: {vb:?}");
            None
        }
        Err(err) => {
            warn!("Invalid viewBox {attr:?}: {err}");
            None
        }
    }
}

pub fn depth_first_visit<'a, 'input, V: XmlVisitor<'a, 'input>>(
    doc: &'a Document<'input>,
    visitor: &mut V,
) {
    for c in doc.root().children() {
        visitor.visit_dfs(c, None);
    }
}

fn is_zero_opacity(val: &str) -> bool {
    let num = val.trim().strip_suffix('%').unwrap_or(val).trim();
    num.parse::<f64>().is_ok_and(|n| n <= 0.)
}

fn is_zero_length(val: &str) -> bool {
    Length::from_str(val.trim()).is_ok_and(|l| l.number <= 0.)
}

fn is_none_or_transparent(val: &str) -> bool {
    val.eq_ignore_ascii_case("none") || val.eq_ignore_ascii_case("transparent")
}

impl<'a, 'input, T: Turtle> XmlVisitor<'a, 'input> for ConversionVisitor<'a, 'input, T> {
    fn visiting_mut(&mut self) -> &mut Vec<roxmltree::NodeId> {
        &mut self.visiting
    }

    fn set_use_target(&mut self, target: Option<roxmltree::NodeId>) {
        self.use_state.set_current_target(target);
    }
    fn should_visit(
        &self,
        node: Node<'a, 'input>,
        expanding_template: Option<TemplatedExpansion>,
    ) -> bool {
        is_renderable(node, expanding_template)
            && get_node_presentation_attr(node, "display", self.css_rules)
                .is_none_or(|v| !v.eq_ignore_ascii_case("none"))
            && (expanding_template == Some(TemplatedExpansion::ClipPath)
                || get_node_presentation_attr(node, "opacity", self.css_rules)
                    .is_none_or(|v| !is_zero_opacity(v)))
            && (!node.has_tag_name(SVG_TAG_NAME)
                || svg_explicit_dimensions(node, &self.viewport, self.options.dimensions)
                    .into_iter()
                    .flatten()
                    .all(|d| d > 0.))
    }

    fn should_draw_node(&self, node: Node<'a, 'input>) -> bool {
        if self.expansions.is_expanding() {
            true
        } else {
            self.selector_filter
                .as_ref()
                .is_none_or(|s| s.matches(node))
        }
    }

    fn visit_enter(&mut self, node: Node<'a, 'input>) {
        if let tag @ (TEXT_TAG_NAME | TEXT_PATH_TAG_NAME | VIEW_TAG_NAME) = node.tag_name().name() {
            warn!("Tag {tag} is not supported: {node:?}");
        }

        let mut flattened_transform = node_transform(node, &self.viewport);

        // https://www.w3.org/TR/SVG/coords.html#EstablishingANewSVGViewport
        if let Some(container) = ContainerElement::new(node) {
            container.enter(self, &mut flattened_transform);
        } else if node.has_attribute("viewBox") {
            warn!("View box is not supported on a {}", node.tag_name().name());
        }

        self.terrarium.push_transform(flattened_transform);
        self.name_stack
            .push(node_name(node, self.config.extra_attribute_name.as_deref()));
        ClipPathElement::enter(self, node);

        let should_draw = self.should_draw_node(node);

        if let Some(expansion) = TemplatedExpansion::from_tag_name(node.tag_name().name()) {
            self.expansions.push(expansion);
        }

        if !should_draw {
            return;
        }

        if self.clip_paths.is_collecting() {
            ClipPathElement::collect_node(self, node);
            return;
        }

        let is_hidden = calculate_presentation_attr(
            node,
            "visibility",
            self.css_rules,
            self.use_state.as_slice(),
        )
        .is_some_and(|v| v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse"));
        if is_hidden {
            return;
        }

        let fill_attr =
            calculate_presentation_attr(node, "fill", self.css_rules, self.use_state.as_slice());
        let fill_opacity_zero = calculate_presentation_attr(
            node,
            "fill-opacity",
            self.css_rules,
            self.use_state.as_slice(),
        )
        .is_some_and(is_zero_opacity);
        // SVGs fill by default
        let has_fill_attr =
            !fill_opacity_zero && fill_attr.is_none_or(|attr| !is_none_or_transparent(attr));
        let fill_rule = calculate_presentation_attr(
            node,
            "fill-rule",
            self.css_rules,
            self.use_state.as_slice(),
        )
        .map_or_default(|v| {
            if v.eq_ignore_ascii_case("evenodd") {
                FillRule::EvenOdd
            } else {
                FillRule::NonZero
            }
        });

        let stroke_opacity_zero = calculate_presentation_attr(
            node,
            "stroke-opacity",
            self.css_rules,
            self.use_state.as_slice(),
        )
        .is_some_and(is_zero_opacity);
        let stroke_width_zero = calculate_presentation_attr(
            node,
            "stroke-width",
            self.css_rules,
            self.use_state.as_slice(),
        )
        .is_some_and(is_zero_length);
        // Default to false which is spec compliant.
        let has_stroke_attr = !stroke_opacity_zero
            && !stroke_width_zero
            && calculate_presentation_attr(
                node,
                "stroke",
                self.css_rules,
                self.use_state.as_slice(),
            )
            .is_some_and(|attr| !is_none_or_transparent(attr));

        if !(has_stroke_attr || has_fill_attr || node.tag_name().name() == "image") {
            return;
        }

        #[cfg(feature = "image")]
        if node.tag_name().name() == IMAGE_TAG_NAME {
            ImageElement(node).render(self);
            return;
        }

        // Containers are handled above and draw nothing themselves
        if matches!(
            node.tag_name().name(),
            SVG_TAG_NAME
                | GROUP_TAG_NAME
                | ANCHOR_TAG_NAME
                | USE_TAG_NAME
                | SYMBOL_TAG_NAME
                | MARKER_TAG_NAME
                | PATTERN_TAG_NAME
        ) {
            return;
        }
        let elem = match SimpleElement::new(node) {
            Ok(elem) => elem,
            Err(err) => {
                warn!("Skipping unknown tag: {err}");
                return;
            }
        };
        let segments = match elem.segments(&self.viewport) {
            Ok(segments) => segments,
            Err(err) => {
                warn!("Failed to parse {node:?}, skipping: {err}");
                return;
            }
        };

        let pattern_id = fill_attr
            .filter(|_| has_fill_attr)
            .and_then(|attr| resolve_url_ref(node.document(), attr));

        if has_stroke_attr {
            self.comment();
            self.terrarium.apply_path(segments.iter().copied());
        }
        if has_fill_attr && !node.has_tag_name(LINE_TAG_NAME) {
            self.comment();
            // TODO: no idea what a vectorized gradient fill would mean practically speaking
            if let Some(pattern_id) = pattern_id {
                PatternElement(pattern_id).render(self, node, segments, fill_rule);
            } else {
                self.terrarium.apply_fill(segments, fill_rule);
            }
        }
    }

    fn visit_exit(&mut self, node: Node<'a, 'input>) {
        ClipPathElement::exit(self);
        self.terrarium.pop_transform();
        self.name_stack.pop();
        if let Some(expected) = TemplatedExpansion::from_tag_name(node.tag_name().name()) {
            self.expansions.pop_expected(expected);
        }
        if let Some(container) = ContainerElement::new(node) {
            container.exit(self);
        }
    }
}

#[cfg(test)]
mod tests {
    use roxmltree::Document;

    use crate::{
        lower::{ConversionConfig, ConversionOptions, svg_to_turtle},
        turtle::{
            CoordinateSystem, Turtle,
            elements::{Shape, Stroke},
        },
    };

    #[derive(Debug, Default)]
    struct RecordingTurtle {
        strokes: Vec<Stroke>,
        fills: Vec<Shape>,
    }

    impl Turtle for RecordingTurtle {
        fn begin(&mut self) {}
        fn end(&mut self) {}
        fn stroke(&mut self, stroke: Stroke) {
            self.strokes.push(stroke);
        }
        fn fill(&mut self, shape: Shape) {
            self.fills.push(shape);
        }
    }

    fn run(svg: &str) -> RecordingTurtle {
        let doc = Document::parse(svg).unwrap();
        let config = ConversionConfig {
            dpi: 25.4,
            origin: [None, None],
            ..Default::default()
        };
        svg_to_turtle(
            &doc,
            &config,
            ConversionOptions::default(),
            RecordingTurtle::default(),
            CoordinateSystem::YDown,
        )
    }

    #[test]
    fn visibility_hides_nodes_but_allows_visible_descendants() {
        let res = run(r#"
            <svg width="100" height="100" viewBox="0 0 100 100">
                <g visibility="hidden">
                    <line x1="0" y1="10" x2="50" y2="10" stroke="black"/>
                    <line x1="0" y1="20" x2="50" y2="20" stroke="black" visibility="visible"/>
                </g>
                <rect x="0" y="0" width="10" height="10" visibility="collapse" stroke="black"/>
            </svg>
        "#);
        let [stroke] = res.strokes.as_slice() else {
            panic!("expected 1 stroke, got {}", res.strokes.len());
        };
        assert!((stroke.start_point().y - 20.0).abs() < 1e-6);
        assert!(res.fills.is_empty());
    }

    #[test]
    fn zero_opacity_hides_subtree_but_not_clip_path_or_use_target() {
        let res = run(r##"
            <svg width="100" height="100" viewBox="0 0 100 100">
                <defs>
                    <clipPath id="c">
                        <rect x="10" y="0" width="20" height="100" opacity="0"/>
                    </clipPath>
                </defs>
                <g opacity="0">
                    <line id="l" x1="0" y1="50" x2="100" y2="50" stroke="black" opacity="1"/>
                </g>
                <line x1="0" y1="10" x2="100" y2="10" stroke="black" opacity="0%"/>
                <use href="#l" clip-path="url(#c)"/>
            </svg>
        "##);
        // Only the <use> instance renders, clipped to [10, 30] by the opacity="0" clip rect.
        let [stroke] = res.strokes.as_slice() else {
            panic!("expected 1 stroke, got {}", res.strokes.len());
        };
        assert!((stroke.start_point().x - 10.0).abs() < 1e-6);
        assert!((stroke.end_point().x - 30.0).abs() < 1e-6);
    }

    #[test]
    fn invisible_stroke_and_fill_attributes_are_suppressed() {
        let res = run(r#"
            <svg width="100" height="100" viewBox="0 0 100 100">
                <line x1="0" y1="0" x2="10" y2="0" stroke="black" stroke-width="0"/>
                <line x1="0" y1="1" x2="10" y2="1" stroke="black" stroke-width="0mm"/>
                <line x1="0" y1="2" x2="10" y2="2" stroke="black" stroke-opacity="0"/>
                <line x1="0" y1="3" x2="10" y2="3" stroke="transparent"/>
                <line x1="0" y1="4" x2="10" y2="4" stroke="NONE"/>
                <rect x="0" y="0" width="10" height="10" fill="transparent"/>
                <rect x="0" y="0" width="10" height="10" fill="NONE"/>
                <rect x="0" y="0" width="10" height="10" fill="black" fill-opacity="0"/>
            </svg>
        "#);
        assert!(res.strokes.is_empty());
        assert!(res.fills.is_empty());
    }

    #[test]
    fn path_with_invalid_data_is_drawn_up_to_the_error() {
        // https://www.w3.org/TR/SVG2/paths.html#PathDataErrorHandling
        let res = run(r#"
            <svg width="100" height="100" viewBox="0 0 100 100">
                <path d="M 0 10 L 50 10 L 50 x 0 0" stroke="black"/>
            </svg>
        "#);
        let [stroke] = res.strokes.as_slice() else {
            panic!("expected 1 stroke, got {}", res.strokes.len());
        };
        assert!((stroke.start_point().x - 0.0).abs() < 1e-6);
        assert!((stroke.end_point().x - 50.0).abs() < 1e-6);
        assert!((stroke.end_point().y - 10.0).abs() < 1e-6);
    }
}
