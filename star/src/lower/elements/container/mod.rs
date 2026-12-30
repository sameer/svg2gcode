//! SVG elements with complex container behavior.

use std::str::FromStr;

use log::warn;
use roxmltree::Node;
use smallvec::SmallVec;
use svgtypes::{AspectRatio, Length, LengthUnit, ViewBox};

use crate::{
    geom::primitives::{Box2D, Point, Transform, vector},
    lower::{
        ConversionVisitor,
        style::{CssRules, calculate_presentation_attr},
        transform::get_viewport_transform,
        units::{CSS_DEFAULT_DPI, DimensionHint, parse_length_attr},
        visit::parse_view_box,
    },
    turtle::{CoordinateSystem, Turtle},
};

pub const SVG_TAG_NAME: &str = "svg";
pub const USE_TAG_NAME: &str = "use";
pub const SYMBOL_TAG_NAME: &str = "symbol";

pub use clip_path::*;
pub use pattern::*;

mod clip_path;
mod pattern;

/// State of the viewport when rendering
///
/// <https://www.w3.org/TR/SVG/coords.html>
#[derive(Debug, Clone)]
pub struct ViewportState {
    /// Dots per inch for converting physical lengths into user units.
    dpi: f64,
    /// Tracks width/height for percentage conversions.
    dim_stack: Vec<[f64; 2]>,
}

impl Default for ViewportState {
    fn default() -> Self {
        Self::new(CSS_DEFAULT_DPI)
    }
}

impl ViewportState {
    pub fn new(dpi: f64) -> Self {
        Self {
            dpi,
            dim_stack: Vec::new(),
        }
    }

    pub fn dpi(&self) -> f64 {
        self.dpi
    }

    pub fn current_dims(&self) -> Option<[f64; 2]> {
        self.dim_stack.last().copied()
    }

    fn push_dims(&mut self, dims: [f64; 2]) {
        self.dim_stack.push(dims);
    }

    fn pop_dims(&mut self) {
        self.dim_stack.pop();
    }
}

#[derive(Debug, Clone, Copy)]
pub struct UseEntry {
    pub use_id: roxmltree::NodeId,
    /// Root node of the referenced target while expanding this `<use>`'s shadow tree.
    pub target_id: Option<roxmltree::NodeId>,
    pub size: [Option<f64>; 2],
}

#[derive(Debug, Clone, Default)]
pub struct UseState {
    /// Tracks active `<use>` shadow-tree scopes and any width/height override.
    stack: SmallVec<[UseEntry; Self::EXPECTED_MAX_DEPTH]>,
}

impl UseState {
    const EXPECTED_MAX_DEPTH: usize = 3;

    fn push(&mut self, use_id: roxmltree::NodeId, size: [Option<f64>; 2]) {
        self.stack.push(UseEntry {
            use_id,
            target_id: None,
            size,
        });
    }

    pub fn set_current_target(&mut self, target_id: Option<roxmltree::NodeId>) {
        if let Some(entry) = self.stack.last_mut() {
            entry.target_id = target_id;
        }
    }

    fn pop(&mut self) {
        self.stack.pop();
    }

    fn current_size(&self) -> [Option<f64>; 2] {
        self.stack.last().map_or([None, None], |entry| entry.size)
    }

    pub fn as_slice(&self) -> &[UseEntry] {
        &self.stack
    }
}

pub struct ContainerElement<'a, 'input> {
    kind: Kind,
    node: Node<'a, 'input>,
}

enum Kind {
    Svg,
    Use,
    Symbol,
}

impl Kind {
    fn parse(node: Node) -> Option<Self> {
        Some(match node.tag_name().name() {
            SVG_TAG_NAME => Self::Svg,
            USE_TAG_NAME => Self::Use,
            SYMBOL_TAG_NAME => Self::Symbol,
            _ => return None,
        })
    }
}

impl<'a, 'input> ContainerElement<'a, 'input> {
    pub fn new(node: Node<'a, 'input>) -> Option<Self> {
        Some(Self {
            kind: Kind::parse(node)?,
            node,
        })
    }

    pub fn enter<T: Turtle>(
        &self,
        visitor: &mut ConversionVisitor<'a, 'input, T>,
        flattened_transform: &mut Transform,
    ) {
        match self.kind {
            Kind::Svg => enter_svg(self.node, visitor, flattened_transform),
            Kind::Use => enter_use(
                self.node,
                &visitor.viewport,
                &mut visitor.use_state,
                flattened_transform,
            ),
            Kind::Symbol => enter_symbol(self.node, visitor, flattened_transform),
        }
    }

    pub fn exit<T: Turtle>(&self, visitor: &mut ConversionVisitor<'a, 'input, T>) {
        match self.kind {
            Kind::Svg | Kind::Symbol => exit_viewport(self.node, visitor),
            Kind::Use => {
                visitor.use_state.pop();
            }
        }
    }
}

fn enter_svg<'a, 'input, T: Turtle>(
    node: Node<'a, 'input>,
    visitor: &mut ConversionVisitor<'a, 'input, T>,
    flattened_transform: &mut Transform,
) {
    let view_box = parse_view_box(node);
    let preserve_aspect_ratio = node
        .attribute("preserveAspectRatio")
        .map(|attr| AspectRatio::from_str(attr).expect("could not parse preserveAspectRatio"));
    let viewport_size =
        svg_explicit_dimensions(node, &visitor.viewport, visitor.options.dimensions);

    // https://www.w3.org/TR/SVG/coords.html#SizingSVGInCSS
    // aka _natural_ aspect ratio
    let intrinsic_aspect_ratio = match (view_box, viewport_size) {
        (None, [Some(ref width), Some(ref height)]) => Some(*width / *height),
        (Some(ref view_box), _) => Some(view_box.w / view_box.h),
        (None, [None | Some(_), None] | [None, Some(_)]) => None,
    };

    // https://www.w3.org/TR/css-images-3/#default-sizing
    let viewport_size = match (viewport_size, intrinsic_aspect_ratio, view_box) {
        ([Some(w), Some(h)], _, _) => [w, h],
        ([Some(w), None], Some(ratio), _) => [w, w / ratio],
        ([None, Some(h)], Some(ratio), _) => [h * ratio, h],
        ([None, None], _, Some(view_box)) => {
            // Fallback: if there is no width or height, assume the coordinate system is just pixels on the viewport
            [view_box.w, view_box.h]
        }
        ([Some(d), None] | [None, Some(d)], None, None) => [d, d],
        ([None, None], _, None) => {
            // We have no info at all, nothing can be done
            [1., 1.]
        }
        ([None, Some(_)] | [Some(_), None], None, Some(_)) => {
            unreachable!("intrinsic ratio necessarily exists")
        }
    };

    let viewport_pos =
        ["x", "y"].map(|attr| visitor.viewport.length_attr_to_user_units(node, attr));

    visitor
        .viewport
        .push_dims(match (view_box.as_ref(), &viewport_size) {
            (Some(ViewBox { w, h, .. }), _) | (None, [w, h]) => [*w, *h],
        });

    if let Some(view_box) = view_box {
        let viewport_transform =
            get_viewport_transform(view_box, preserve_aspect_ratio, viewport_size, viewport_pos);
        *flattened_transform = viewport_transform.then(flattened_transform);
    } else {
        let [px, py] = viewport_pos.map(Option::unwrap_or_default);
        if px != 0. || py != 0. {
            *flattened_transform = flattened_transform.pre_translate(vector(px, py));
        }
    }
    if visitor.coordinate_system == CoordinateSystem::YUp && node.parent_element().is_none() {
        // Part 2 of converting from SVG (Y-down) to output (Y-up) coordinates:
        // shift the origin from the top-left to the bottom-left of the viewport.
        *flattened_transform = flattened_transform.then(&Transform::translation(
            0.,
            -(viewport_size[1] + viewport_pos[1].unwrap_or(0.)),
        ));
    }

    push_viewport_bounds_and_clip(visitor, node, view_box, viewport_size, flattened_transform);
}

fn exit_viewport<'a, 'input, T: Turtle>(
    node: Node<'a, 'input>,
    visitor: &mut ConversionVisitor<'a, 'input, T>,
) {
    if node.has_tag_name(SVG_TAG_NAME) || parse_view_box(node).is_some() {
        if is_overflow_hidden(node, visitor.css_rules, &visitor.use_state) {
            visitor.terrarium.pop_clip_layer();
        }
        visitor.viewport.pop_dims();
        visitor.terrarium.pop_bounds();
    }
}

fn enter_use(
    node: Node,
    viewport: &ViewportState,
    use_state: &mut UseState,
    flattened_transform: &mut Transform,
) {
    if node.has_attribute("viewBox") {
        warn!("View box is not supported on a {}", node.tag_name().name());
    }
    // Per SVG spec, <use> x/y translate is appended to the element's transform, so it applies first
    // https://www.w3.org/TR/SVG2/struct.html#UseLayout
    let [x, y] = ["x", "y"].map(|a| viewport.length_attr_to_user_units(node, a).unwrap_or(0.));
    *flattened_transform = Transform::translation(x, y).then(flattened_transform);
    use_state.push(
        node.id(),
        ["width", "height"].map(|a| viewport.length_attr_to_user_units(node, a)),
    );
}

fn enter_symbol<'a, 'input, T: Turtle>(
    node: Node<'a, 'input>,
    visitor: &mut ConversionVisitor<'a, 'input, T>,
    flattened_transform: &mut Transform,
) {
    let view_box = parse_view_box(node);
    let preserve_aspect_ratio = node
        .attribute("preserveAspectRatio")
        .map(|attr| AspectRatio::from_str(attr).expect("could not parse preserveAspectRatio"));
    let use_size = visitor.use_state.current_size();
    // Viewport size: <use> override, symbol's own width/height, viewBox dims, or parent viewport
    let viewport_size = match (
        use_size[0].or_else(|| visitor.viewport.length_attr_to_user_units(node, "width")),
        use_size[1].or_else(|| visitor.viewport.length_attr_to_user_units(node, "height")),
        &view_box,
    ) {
        (Some(w), Some(h), _) => [w, h],
        (Some(w), None, Some(vb)) => [w, w * vb.h / vb.w],
        (None, Some(h), Some(vb)) => [h * vb.w / vb.h, h],
        (_, _, Some(vb)) => [vb.w, vb.h],
        _ => visitor.viewport.current_dims().unwrap_or([1., 1.]),
    };
    if let Some(view_box) = view_box {
        visitor.viewport.push_dims([view_box.w, view_box.h]);
        let viewport_transform =
            get_viewport_transform(view_box, preserve_aspect_ratio, viewport_size, [None, None]);
        *flattened_transform = viewport_transform.then(flattened_transform);
        // Does not need Y-axis translation unlike <svg>, already in g-code coords space.
    }
    if view_box.is_some() {
        push_viewport_bounds_and_clip(visitor, node, view_box, viewport_size, flattened_transform);
    }
}

fn push_viewport_bounds_and_clip<'a, 'input, T: Turtle>(
    visitor: &mut ConversionVisitor<'a, 'input, T>,
    node: Node<'a, 'input>,
    view_box_opt: Option<ViewBox>,
    viewport_size_opt: [f64; 2],
    flattened_transform: &Transform,
) {
    let local_box = if let Some(vb) = view_box_opt {
        Box2D::new(Point::new(vb.x, vb.y), Point::new(vb.x + vb.w, vb.y + vb.h))
    } else {
        Box2D::new(
            Point::new(0., 0.),
            Point::new(viewport_size_opt[0], viewport_size_opt[1]),
        )
    };
    let viewport_box = flattened_transform.outer_transformed_box(&local_box);
    visitor.terrarium.push_viewport_bounds(viewport_box);
    if is_overflow_hidden(node, visitor.css_rules, &visitor.use_state) {
        visitor.terrarium.push_viewport_clip(viewport_box);
    }
}

pub fn svg_explicit_dimensions(
    node: Node,
    viewport: &ViewportState,
    dimensions: [Option<Length>; 2],
) -> [Option<f64>; 2] {
    let mut size = ["width", "height"].map(|attr| parse_length_attr(node, attr));
    let mut root_viewport = None;
    // SVG root only
    if node.parent_element().is_none() {
        for (orig, ovr) in size.iter_mut().zip(dimensions) {
            *orig = ovr.or(*orig);
        }

        // There is no outer viewport to resolve percentages against, use the viewBox instead.
        // If the other dimension is absolute, leave it to the aspect ratio.
        let is_percentage = |l: Length| l.unit == LengthUnit::Percent;
        if let [Some(width), Some(height)] = size
            && is_percentage(width) != is_percentage(height)
        {
            size = size.map(|l| l.filter(|&l| !is_percentage(l)));
        }
        root_viewport = parse_view_box(node).map(|vb| ViewportState {
            dpi: viewport.dpi(),
            dim_stack: vec![[vb.w, vb.h]],
        });
    }

    let viewport = root_viewport.as_ref().unwrap_or(viewport);
    let [width, height] = size;
    [
        width.map(|l| viewport.length_to_user_units(l, DimensionHint::Horizontal)),
        height.map(|l| viewport.length_to_user_units(l, DimensionHint::Vertical)),
    ]
}

fn is_overflow_hidden<'input>(
    node: Node<'_, 'input>,
    css_rules: &CssRules<'input>,
    use_state: &UseState,
) -> bool {
    match calculate_presentation_attr(node, "overflow", css_rules, use_state.as_slice()) {
        Some("hidden" | "scroll") => true,
        Some(_) => false,
        None => {
            let is_root = node.parent_element().is_none() && node.tag_name().name() == SVG_TAG_NAME;
            !is_root
        }
    }
}
