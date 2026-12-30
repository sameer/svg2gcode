use std::{collections::HashMap, iter};

use roxmltree::{Document, Node};

use crate::lower::elements::UseEntry;

pub type CssRules<'a> = HashMap<&'a str, HashMap<&'a str, (usize, &'a str)>>;

/// Returns the effective value of the given presentation attribute (i.e. stroke),
/// adhering to precedence rules and checking inheritance.
///
/// 1. Inline style attribute
/// 2. CSS class rules
/// 3. Presentation attribute.
pub fn calculate_presentation_attr<'a, 'input: 'a>(
    node: Node<'a, 'input>,
    name: &str,
    css_rules: &'a CssRules<'input>,
    use_stack: &[UseEntry],
) -> Option<&'a str> {
    let walk_up = |start: Node<'a, 'input>, stop_at: Option<roxmltree::NodeId>| {
        for current in iter::successors(Some(start), Node::parent) {
            if current.is_element()
                && let Some(val) = get_node_presentation_attr(current, name, css_rules)
                && !val.eq_ignore_ascii_case("inherit")
            {
                return Some(val);
            }
            if stop_at == Some(current.id()) {
                break;
            }
        }
        None
    };

    let doc = node.document();
    let mut current = node;
    for frame in use_stack.iter().rev().filter(|e| e.target_id.is_some()) {
        if let Some(val) = walk_up(current, frame.target_id) {
            return Some(val);
        }
        current = doc.get_node(frame.use_id)?;
    }
    walk_up(current, None)
}

/// Helper for [calculate_presentation_attr] that only checks the current node.
pub fn get_node_presentation_attr<'a, 'input: 'a>(
    node: Node<'a, 'input>,
    name: &str,
    css_rules: &'a CssRules<'input>,
) -> Option<&'a str> {
    node.attribute("style")
        .and_then(|style| {
            style.split(';').find_map(|decl| {
                let (k, v) = decl.split_once(':')?;
                (k.trim() == name).then(|| v.trim())
            })
        })
        .or_else(|| {
            node.attribute("class").and_then(|classes| {
                classes
                    .split_whitespace()
                    .filter_map(|cls| css_rules.get(cls)?.get(name))
                    .max_by_key(|(order, _)| *order)
                    .map(|(_, val)| *val)
            })
        })
        .or_else(|| node.attribute(name).map(str::trim))
}

/// Barebones CSS class rules parser.
///
/// Returns a map from class name to property + `(rule_order, value)` pairs. Only simple, flat
/// class selectors (`.classname { prop: val; }`) are handled.
pub fn parse_css<'a>(doc: &'a Document) -> CssRules<'a> {
    let mut rules: CssRules<'a> = HashMap::new();
    let mut rule_order = 0usize;
    for node in doc.descendants() {
        if node.tag_name().name() != "style" {
            continue;
        }
        let Some(css) = node.text() else { continue };
        for block in css.split('}') {
            let Some((selector, declarations)) = block.split_once('{') else {
                continue;
            };
            for subselector in selector.split(',') {
                let Some(class) = subselector.trim().strip_prefix('.') else {
                    continue;
                };
                // Strip pseudo-classes and other complexity.
                let class = class
                    .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
                    .next()
                    .unwrap_or("")
                    .trim();
                if class.is_empty() {
                    continue;
                }
                let entry = rules.entry(class).or_default();
                for decl in declarations.split(';') {
                    let Some((prop, val)) = decl.split_once(':') else {
                        continue;
                    };
                    let prop = prop.trim();
                    let val = val.trim();
                    if !prop.is_empty() && !val.is_empty() {
                        entry.insert(prop, (rule_order, val));
                    }
                }
                rule_order += 1;
            }
        }
    }
    rules
}

#[cfg(test)]
mod tests {
    use roxmltree::Document;

    use super::*;
    use crate::{
        lower::{ConversionConfig, ConversionOptions, svg_to_turtle},
        turtle::{CoordinateSystem, StrokeCollectingTurtle},
    };

    fn node_by_id<'a, 'input>(doc: &'a Document<'input>, id: &str) -> Node<'a, 'input> {
        doc.descendants()
            .find(|n| n.attribute("id") == Some(id))
            .unwrap()
    }

    #[test]
    fn inherits_across_nested_svg_and_through_inherit_keyword() {
        let doc = Document::parse(
            r#"<svg stroke="black" fill="none">
                <svg x="10">
                    <rect id="r1" width="10" height="10"/>
                    <rect id="r2" stroke="inherit" fill="inherit" width="10" height="10"/>
                </svg>
            </svg>"#,
        )
        .unwrap();
        let rules = parse_css(&doc);

        for id in ["r1", "r2"] {
            let n = node_by_id(&doc, id);
            assert_eq!(
                calculate_presentation_attr(n, "stroke", &rules, &[]),
                Some("black")
            );
            assert_eq!(
                calculate_presentation_attr(n, "fill", &rules, &[]),
                Some("none")
            );
        }
    }

    #[test]
    fn use_shadow_tree_stops_at_target_root_instead_of_defs_ancestors() {
        let doc = Document::parse(
            r##"<svg>
                <defs stroke="from-defs">
                    <g stroke="from-defs-group">
                        <g id="g0">
                            <use id="u1" href="#r"/>
                        </g>
                        <rect id="r" fill="inherit"/>
                    </g>
                </defs>
                <g stroke="from-outer" fill="none">
                    <use id="u0" href="#g0"/>
                </g>
            </svg>"##,
        )
        .unwrap();
        let rules = parse_css(&doc);

        let u0 = node_by_id(&doc, "u0");
        let g0 = node_by_id(&doc, "g0");
        let u1 = node_by_id(&doc, "u1");
        let r = node_by_id(&doc, "r");

        let stack = [
            UseEntry {
                use_id: u0.id(),
                target_id: Some(g0.id()),
                size: [None, None],
            },
            UseEntry {
                use_id: u1.id(),
                target_id: Some(r.id()),
                size: [None, None],
            },
        ];

        assert_eq!(
            calculate_presentation_attr(r, "stroke", &rules, &stack),
            Some("from-outer")
        );
        assert_eq!(
            calculate_presentation_attr(r, "fill", &rules, &stack),
            Some("none")
        );
    }

    #[test]
    fn pattern_inside_use_does_not_inherit_use_stroke() {
        // The pattern's <line> has no stroke of its own, so it must not inherit stroke="black"
        // from the enclosing <use>.
        let doc = Document::parse(
            r##"<svg width="100" height="100" viewBox="0 0 100 100">
                <defs>
                    <pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse">
                        <line x1="0" y1="5" x2="10" y2="5"/>
                    </pattern>
                    <rect id="r" width="20" height="20" fill="url(#p)" stroke="none"/>
                </defs>
                <use href="#r" stroke="black"/>
            </svg>"##,
        )
        .unwrap();
        let strokes = svg_to_turtle(
            &doc,
            &ConversionConfig::default(),
            ConversionOptions::default(),
            StrokeCollectingTurtle::default(),
            CoordinateSystem::YDown,
        )
        .into_strokes();
        assert!(
            strokes.is_empty(),
            "pattern line should not inherit stroke from enclosing <use>, got {} strokes",
            strokes.len()
        );
    }
}
