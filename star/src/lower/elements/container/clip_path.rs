use log::warn;
use roxmltree::Node;

use crate::{
    geom::primitives::{Box2D, Transform, vector},
    lower::{
        ConversionVisitor, TemplatedExpansion,
        elements::{SVG_TAG_NAME, SYMBOL_TAG_NAME, SimpleElement, USE_TAG_NAME},
        style::{calculate_presentation_attr, get_node_presentation_attr},
        transform::node_transform,
        visit::{XmlVisitor, resolve_href, resolve_url_ref},
    },
    turtle::{
        CoordinateSystem, PreprocessTurtle, StrokeCollectingTurtle, Terrarium, Turtle,
        elements::{FillRule, Shape},
    },
};

pub const CLIP_PATH_TAG_NAME: &str = "clipPath";

/// Tracks clip layers and the [`Shape`]s thy contain during visit.
#[derive(Debug, Default)]
pub struct ClipPathState {
    layer_counts: Vec<usize>,
    collecting: Option<Vec<Shape>>,
}

impl ClipPathState {
    /// Whether we are already collecting the children of a clipPath element,
    /// used to gate nested clipPath procssing.
    pub fn is_collecting(&self) -> bool {
        self.collecting.is_some()
    }
}

/// <https://developer.mozilla.org/en-US/docs/Web/SVG/Reference/Element/clipPath>
pub struct ClipPathElement<'a, 'input>(pub Node<'a, 'input>);

impl<'a, 'input> ClipPathElement<'a, 'input> {
    pub fn enter<T: Turtle>(
        visitor: &mut ConversionVisitor<'a, 'input, T>,
        node: Node<'a, 'input>,
    ) {
        if visitor.clip_paths.is_collecting() {
            if get_node_presentation_attr(node, "clip-path", visitor.css_rules)
                .is_some_and(|v| !v.eq_ignore_ascii_case("none"))
            {
                warn!("clip-path on a child of <clipPath> is not yet supported: {node:?}");
            }
            visitor.clip_paths.layer_counts.push(0);
            return;
        }

        let pushed_clips = push_clip_for_node(visitor, node, Some(node));
        visitor.clip_paths.layer_counts.push(pushed_clips);
    }

    pub fn exit<T: Turtle>(visitor: &mut ConversionVisitor<'_, '_, T>) {
        if let Some(pushed) = visitor.clip_paths.layer_counts.pop() {
            for _ in 0..pushed {
                visitor.terrarium.pop_clip_layer();
            }
        }
    }

    pub fn collect_node<T: Turtle>(
        visitor: &mut ConversionVisitor<'a, 'input, T>,
        node: Node<'a, 'input>,
    ) {
        let Ok(elem) = SimpleElement::new(node) else {
            return;
        };
        let is_hidden = calculate_presentation_attr(
            node,
            "visibility",
            visitor.css_rules,
            visitor.use_state.as_slice(),
        )
        .is_some_and(|v| v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse"));
        if is_hidden {
            return;
        }

        let segments = match elem.segments(&visitor.viewport) {
            Ok(segments) => segments,
            Err(err) => {
                warn!("Failed to parse {node:?} inside <clipPath>, skipping: {err}");
                return;
            }
        };
        let clip_rule = calculate_presentation_attr(
            node,
            "clip-rule",
            visitor.css_rules,
            visitor.use_state.as_slice(),
        )
        .map_or(FillRule::NonZero, |v| {
            if v.eq_ignore_ascii_case("evenodd") {
                FillRule::EvenOdd
            } else {
                FillRule::NonZero
            }
        });
        let shapes = visitor.terrarium.to_shapes_unclipped(segments, clip_rule);
        if let Some(buf) = visitor.clip_paths.collecting.as_mut() {
            buf.extend(shapes);
        }
    }

    /// Collects the shapes defined by this `<clipPath>` and pushes the resulting
    /// clip layer(s) onto `visitor.terrarium`.
    ///
    /// Returns the number of clip layers pushed (0 if invalid or cyclic).
    fn push_layers<T: Turtle>(
        &self,
        visitor: &mut ConversionVisitor<'a, 'input, T>,
        target_node: Option<Node<'a, 'input>>,
    ) -> usize {
        let clip_node = self.0;
        let clip_id = clip_node.id();
        if visitor.visiting.contains(&clip_id) {
            warn!("Cyclic <clipPath> reference detected: {clip_node:?}");
            return 0;
        }

        let units_transform = match clip_node.attribute("clipPathUnits") {
            Some("userSpaceOnUse") | None => Transform::identity(),
            Some("objectBoundingBox") => {
                let Some(bbox) = target_node.and_then(|n| local_element_bbox(visitor, n)) else {
                    warn!("Could not compute objectBoundingBox for {clip_node:?}");
                    return 0;
                };
                // Completely excluded.
                if bbox.width() <= 0. || bbox.height() <= 0. {
                    visitor.terrarium.push_clip_layer(vec![]);
                    return 1;
                }
                Transform::scale(bbox.width(), bbox.height())
                    .then_translate(vector(bbox.min.x, bbox.min.y))
            }
            Some(other) => {
                warn!("Invalid clipPathUnits attribute value: {other}");
                return 0;
            }
        };

        let clip_transform = node_transform(clip_node, &visitor.viewport);
        visitor
            .terrarium
            .push_transform(units_transform.then(&clip_transform));
        visitor.visiting.push(clip_id);

        let pushed_layers = push_clip_for_node(visitor, clip_node, None);

        let saved_use_state = std::mem::take(&mut visitor.use_state);
        visitor.clip_paths.collecting = Some(Vec::new());
        visitor.expansions.push(TemplatedExpansion::ClipPath);
        for child in clip_node.children() {
            visitor.visit_dfs(child, Some(TemplatedExpansion::ClipPath));
        }
        visitor
            .expansions
            .pop_expected(TemplatedExpansion::ClipPath);
        let shapes = visitor.clip_paths.collecting.take().unwrap_or_default();
        visitor.use_state = saved_use_state;

        visitor.visiting.pop();
        visitor.terrarium.pop_transform();

        visitor.terrarium.push_clip_layer(shapes);
        pushed_layers + 1
    }
}

fn push_clip_for_node<'a, 'input, T: Turtle>(
    visitor: &mut ConversionVisitor<'a, 'input, T>,
    node: Node<'a, 'input>,
    target_node: Option<Node<'a, 'input>>,
) -> usize {
    let Some(clip_attr) = get_node_presentation_attr(node, "clip-path", visitor.css_rules) else {
        return 0;
    };
    if clip_attr.eq_ignore_ascii_case("none") {
        return 0;
    }
    let Some(clip_node) = resolve_url_ref(node.document(), clip_attr) else {
        warn!("Could not resolve clip-path reference: {clip_attr}");
        return 0;
    };
    if !clip_node.has_tag_name(CLIP_PATH_TAG_NAME) {
        warn!("clip-path target is not a <clipPath>: {clip_node:?}");
        return 0;
    }
    ClipPathElement(clip_node).push_layers(visitor, target_node)
}

fn local_element_bbox<'a, 'input, T: Turtle>(
    visitor: &ConversionVisitor<'a, 'input, T>,
    node: Node<'a, 'input>,
) -> Option<Box2D> {
    if let Ok(elem) = SimpleElement::new(node) {
        let segments = elem.segments(&visitor.viewport).ok()?;
        let mut sub = Terrarium::new(StrokeCollectingTurtle::default());
        sub.apply_path(segments);
        let strokes = sub.finish().into_strokes();
        return strokes
            .into_iter()
            .map(|s| s.bounding_box())
            .reduce(|a, b| a.union(&b));
    }

    #[cfg(feature = "image")]
    if node.has_tag_name("image") {
        let [x, y, width, height] = ["x", "y", "width", "height"].map(|a| {
            visitor
                .viewport
                .length_attr_to_user_units(node, a)
                .unwrap_or(0.)
        });
        return (width > 0. && height > 0.).then(|| {
            Box2D::new(
                crate::geom::primitives::point(x, y),
                crate::geom::primitives::point(x + width, y + height),
            )
        });
    }

    let mut bbox_visitor = ConversionVisitor {
        terrarium: Terrarium::new(PreprocessTurtle::default()),
        coordinate_system: CoordinateSystem::YDown,
        name_stack: vec![],
        config: visitor.config,
        options: visitor.options.clone(),
        selector_filter: None,
        css_rules: visitor.css_rules,
        viewport: visitor.viewport.clone(),
        expansions: visitor.expansions.clone(),
        use_state: visitor.use_state.clone(),
        visiting: visitor.visiting.clone(),
        clip_paths: ClipPathState::default(),
    };

    if node.has_tag_name(USE_TAG_NAME) {
        let referenced = resolve_href(node.document(), node)?;
        if !bbox_visitor.visiting.contains(&referenced.id()) {
            bbox_visitor.set_use_target(Some(referenced.id()));
            bbox_visitor.visit_dfs(referenced, Some(TemplatedExpansion::Use));
            bbox_visitor.set_use_target(None);
        }
    } else if matches!(node.tag_name().name(), "g" | SVG_TAG_NAME | SYMBOL_TAG_NAME) {
        for child in node.children() {
            bbox_visitor.visit_dfs(child, None);
        }
    } else {
        return None;
    }

    bbox_visitor.terrarium.finish().into_inner()
}

#[cfg(test)]
mod tests {
    use hegel::TestCase;
    use roxmltree::Document;

    use crate::{
        lower::{ConversionConfig, ConversionOptions, svg_to_turtle},
        turtle::{
            CoordinateSystem, StrokeCollectingTurtle,
            elements::{Stroke, test_generators::coord},
        },
    };

    fn collect_strokes(svg: &str) -> Vec<Stroke> {
        let doc = Document::parse(svg).unwrap();
        let config = ConversionConfig {
            dpi: 25.4, // 1 user unit = 1 mm
            origin: [None, None],
            ..Default::default()
        };
        svg_to_turtle(
            &doc,
            &config,
            ConversionOptions::default(),
            StrokeCollectingTurtle::default(),
            CoordinateSystem::YDown,
        )
        .into_strokes()
    }

    fn stroke_x_range(stroke: &Stroke) -> (f64, f64) {
        let start = stroke.start_point();
        let end = stroke
            .commands()
            .last()
            .map_or(start, crate::turtle::elements::DrawCommand::end_point);
        (start.x.min(end.x), start.x.max(end.x))
    }

    fn assert_approx(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-4,
            "expected {actual} ~= {expected}"
        );
    }

    #[hegel::test]
    fn user_space_clip_path_bounds_transform_and_sibling_isolation(tc: TestCase) {
        let rect_x = tc.draw(coord(5.0, 40.0));
        let rect_width = tc.draw(coord(5.0, 30.0));
        let translate_x = tc.draw(coord(0.0, 15.0));
        let use_offset_x = tc.draw(coord(0.0, 10.0));
        let line_y = tc.draw(coord(10.0, 90.0));

        let svg = format!(
            r##"
            <svg width="100" height="100" viewBox="0 0 100 100">
                <defs>
                    <rect id="r" x="{rect_x}" y="0" width="{rect_width}" height="100"/>
                    <clipPath id="c" transform="translate({translate_x}, 0)">
                        <use href="#r" x="{use_offset_x}"/>
                    </clipPath>
                </defs>
                <line x1="0" y1="{line_y}" x2="100" y2="{line_y}" stroke="black" clip-path="url(#c)"/>
                <line x1="0" y1="{line_y}" x2="100" y2="{line_y}" stroke="black"/>
            </svg>
            "##
        );
        let strokes = collect_strokes(&svg);
        let [clipped_stroke, sibling_stroke] = strokes.as_slice() else {
            panic!("expected 2 strokes, got {}", strokes.len());
        };

        let (clipped_min, clipped_max) = stroke_x_range(clipped_stroke);
        assert_approx(clipped_min, rect_x + translate_x + use_offset_x);
        assert_approx(
            clipped_max,
            (rect_x + translate_x + use_offset_x + rect_width).min(100.0),
        );

        // Sibling line must not inherit the clip-path.
        let (sibling_min, sibling_max) = stroke_x_range(sibling_stroke);
        assert_approx(sibling_min, 0.0);
        assert_approx(sibling_max, 100.0);
    }

    #[hegel::test]
    fn clip_path_union_and_nested_intersection(tc: TestCase) {
        // Union: two disjoint children inside one <clipPath>
        let first_min = tc.draw(coord(5.0, 25.0));
        let first_width = tc.draw(coord(5.0, 20.0));
        let gap = tc.draw(coord(5.0, 15.0));
        let second_width = tc.draw(coord(5.0, 20.0));
        let first_max = first_min + first_width;
        let second_min = first_max + gap;
        let second_max = second_min + second_width;

        let union_svg = format!(
            r#"
            <svg width="100" height="100" viewBox="0 0 100 100">
                <defs>
                    <clipPath id="u">
                        <rect x="{first_min}" y="0" width="{first_width}" height="100"/>
                        <rect x="{second_min}" y="0" width="{second_width}" height="100"/>
                    </clipPath>
                </defs>
                <line x1="0" y1="50" x2="100" y2="50" stroke="black" clip-path="url(#u)"/>
            </svg>
            "#
        );
        let union_strokes = collect_strokes(&union_svg);
        let [first_part, second_part] = union_strokes.as_slice() else {
            panic!("expected 2 union strokes, got {}", union_strokes.len());
        };
        let (start_0, end_0) = stroke_x_range(first_part);
        let (start_1, end_1) = stroke_x_range(second_part);
        assert_approx(start_0, first_min);
        assert_approx(end_0, first_max);
        assert_approx(start_1, second_min);
        assert_approx(end_1, second_max);

        // Intersection: nested clip-paths on <g> and child <line>
        let outer_x = tc.draw(coord(5.0, 40.0));
        let outer_width = tc.draw(coord(10.0, 50.0));
        let inner_x = tc.draw(coord(5.0, 40.0));
        let inner_width = tc.draw(coord(10.0, 50.0));

        let intersection_svg = format!(
            r#"
            <svg width="100" height="100" viewBox="0 0 100 100">
                <defs>
                    <clipPath id="outer"><rect x="{outer_x}" y="0" width="{outer_width}" height="100"/></clipPath>
                    <clipPath id="inner"><rect x="{inner_x}" y="0" width="{inner_width}" height="100"/></clipPath>
                </defs>
                <g clip-path="url(#outer)">
                    <line x1="0" y1="50" x2="100" y2="50" stroke="black" clip-path="url(#inner)"/>
                </g>
            </svg>
            "#
        );
        let intersection_strokes = collect_strokes(&intersection_svg);
        let overlap_min = outer_x.max(inner_x);
        let overlap_max = (outer_x + outer_width).min(inner_x + inner_width);
        if overlap_max - overlap_min > 1e-2 {
            let [clipped] = intersection_strokes.as_slice() else {
                panic!(
                    "expected 1 intersection stroke, got {}",
                    intersection_strokes.len()
                );
            };
            let (start_x, end_x) = stroke_x_range(clipped);
            assert_approx(start_x, overlap_min);
            assert_approx(end_x, overlap_max);
        } else if overlap_min - overlap_max > 1e-2 {
            assert!(intersection_strokes.is_empty());
        }
    }

    #[hegel::test]
    fn clip_rule_evenodd_vs_nonzero_concentric(tc: TestCase) {
        let outer_min = tc.draw(coord(5.0, 20.0));
        let inset = tc.draw(coord(5.0, 15.0));
        let inner_width = tc.draw(coord(10.0, 30.0));
        let inner_min = outer_min + inset;
        let inner_max = inner_min + inner_width;
        let outer_max = inner_max + inset;
        let mid_y = f64::midpoint(outer_min, outer_max);

        let compound_path = format!(
            "M {outer_min} {outer_min} H {outer_max} V {outer_max} H {outer_min} Z \
             M {inner_min} {inner_min} H {inner_max} V {inner_max} H {inner_min} Z"
        );

        let nonzero_svg = format!(
            r#"
            <svg width="100" height="100" viewBox="0 0 100 100">
                <defs><clipPath id="c"><path d="{compound_path}" clip-rule="nonzero"/></clipPath></defs>
                <line x1="0" y1="{mid_y}" x2="100" y2="{mid_y}" stroke="black" clip-path="url(#c)"/>
            </svg>
            "#
        );
        let nonzero_strokes = collect_strokes(&nonzero_svg);
        let [nonzero_stroke] = nonzero_strokes.as_slice() else {
            panic!("expected 1 nonzero stroke, got {}", nonzero_strokes.len());
        };
        let (start_x, end_x) = stroke_x_range(nonzero_stroke);
        assert_approx(start_x, outer_min);
        assert_approx(end_x, outer_max);

        let evenodd_svg = format!(
            r#"
            <svg width="100" height="100" viewBox="0 0 100 100">
                <defs><clipPath id="c"><path d="{compound_path}" clip-rule="evenodd"/></clipPath></defs>
                <line x1="0" y1="{mid_y}" x2="100" y2="{mid_y}" stroke="black" clip-path="url(#c)"/>
            </svg>
            "#
        );
        let evenodd_strokes = collect_strokes(&evenodd_svg);
        let [left_part, right_part] = evenodd_strokes.as_slice() else {
            panic!("expected 2 evenodd strokes, got {}", evenodd_strokes.len());
        };
        let (left_start, left_end) = stroke_x_range(left_part);
        let (right_start, right_end) = stroke_x_range(right_part);
        assert_approx(left_start, outer_min);
        assert_approx(left_end, inner_min);
        assert_approx(right_start, inner_max);
        assert_approx(right_end, outer_max);
    }

    #[hegel::test]
    fn object_bounding_box_scales_for_leaf_group_and_use(tc: TestCase) {
        let rect_x = tc.draw(coord(5.0, 30.0));
        let rect_width = tc.draw(coord(10.0, 40.0));
        let translate_x = tc.draw(coord(0.0, 15.0));
        let frac_x = tc.draw(coord(0.1, 0.4));
        let frac_width = tc.draw(coord(0.2, 0.5));
        let expected_min = rect_x + translate_x + frac_x * rect_width;
        let expected_max = rect_x + translate_x + (frac_x + frac_width) * rect_width;

        // Leaf shape
        let leaf_svg = format!(
            r#"
            <svg width="100" height="100" viewBox="0 0 100 100">
                <defs>
                    <clipPath id="c" clipPathUnits="objectBoundingBox">
                        <rect x="{frac_x}" y="-0.1" width="{frac_width}" height="1.2"/>
                    </clipPath>
                </defs>
                <rect x="{}" y="20" width="{rect_width}" height="20" fill="none" stroke="black" clip-path="url(#c)"/>
            </svg>
            "#,
            rect_x + translate_x
        );
        let leaf_strokes = collect_strokes(&leaf_svg);
        assert!(!leaf_strokes.is_empty());
        for stroke in &leaf_strokes {
            let bbox = stroke.bounding_box();
            assert!(bbox.min.x >= expected_min - 1e-4);
            assert!(bbox.max.x <= expected_max + 1e-4);
        }

        // Group container with transform
        let group_svg = format!(
            r#"
            <svg width="100" height="100" viewBox="0 0 100 100">
                <defs>
                    <clipPath id="c" clipPathUnits="objectBoundingBox">
                        <rect x="{frac_x}" y="-0.1" width="{frac_width}" height="1.2"/>
                    </clipPath>
                </defs>
                <g transform="translate({translate_x}, 0)" clip-path="url(#c)">
                    <rect x="{rect_x}" y="20" width="{}" height="20" fill="black" stroke="none"/>
                    <line x1="{rect_x}" y1="30" x2="{}" y2="30" stroke="black"/>
                </g>
            </svg>
            "#,
            rect_width * 0.5,
            rect_x + rect_width
        );
        let group_strokes = collect_strokes(&group_svg);
        let [group_stroke] = group_strokes.as_slice() else {
            panic!("expected 1 group stroke, got {}", group_strokes.len());
        };
        let (group_min, group_max) = stroke_x_range(group_stroke);
        assert_approx(group_min, expected_min);
        assert_approx(group_max, expected_max);

        // <use> element
        let use_svg = format!(
            r##"
            <svg width="100" height="100" viewBox="0 0 100 100">
                <defs>
                    <path id="p" d="M {rect_x} 40 H {} V 60 H {rect_x} Z" fill="none" stroke="black"/>
                    <clipPath id="c" clipPathUnits="objectBoundingBox">
                        <rect x="{frac_x}" y="-0.1" width="{frac_width}" height="1.2"/>
                    </clipPath>
                </defs>
                <use href="#p" x="{translate_x}" clip-path="url(#c)"/>
            </svg>
            "##,
            rect_x + rect_width
        );
        let use_strokes = collect_strokes(&use_svg);
        assert!(!use_strokes.is_empty());
        for stroke in &use_strokes {
            let bbox = stroke.bounding_box();
            assert!(bbox.min.x >= expected_min - 1e-4);
            assert!(bbox.max.x <= expected_max + 1e-4);
        }
    }

    #[test]
    fn cyclic_clip_path_does_not_infinite_loop() {
        let svg = r#"
            <svg width="100" height="100" viewBox="0 0 100 100">
                <defs>
                    <clipPath id="a" clip-path="url(#b)">
                        <rect x="10" y="0" width="80" height="100"/>
                    </clipPath>
                    <clipPath id="b" clip-path="url(#a)">
                        <rect x="20" y="0" width="60" height="100"/>
                    </clipPath>
                </defs>
                <line x1="0" y1="50" x2="100" y2="50" stroke="black" clip-path="url(#a)"/>
            </svg>
        "#;
        let strokes = collect_strokes(svg);
        assert_eq!(strokes.len(), 1);
    }
}
