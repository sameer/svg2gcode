//! Really rough implementation of CSS selectors for node filtering.
//!
//! TODO: + / ~ support
//!
//! <https://developer.mozilla.org/en-US/docs/Web/CSS/Guides/Selectors>

use roxmltree::Node;

/// List of selectors separated by commas.
///
/// <https://developer.mozilla.org/en-US/docs/Web/CSS/Reference/Selectors/Selector_list>
#[derive(Debug, Clone)]
pub struct SelectorList(Vec<CombinatorSelector>);

/// A single selector with optional combinators, e.g. `g.layer > path`.
#[derive(Debug, Clone)]
struct CombinatorSelector {
    first: CompoundSelector,
    rest: Vec<(Combinator, CompoundSelector)>,
}

/// List of selectors that must all be satisfied for a node to match.
#[derive(Debug, Clone)]
struct CompoundSelector(Vec<Selector>);

/// Combines selectors
#[derive(Debug, Clone)]
enum Combinator {
    /// Whitespace
    ///
    /// <https://developer.mozilla.org/en-US/docs/Web/CSS/Reference/Selectors/Descendant_combinator>
    Descendant,
    /// `>`
    ///
    /// <https://developer.mozilla.org/en-US/docs/Web/CSS/Reference/Selectors/Child_combinator>
    Child,
}

/// <https://developer.mozilla.org/en-US/docs/Web/CSS/Guides/Selectors>
#[derive(Debug, Clone)]
enum Selector {
    /// `*`
    Star,
    /// `p`
    Type(String),
    /// `#id`
    Id(String),
    /// `.class`
    Class(String),
    /// `[attr]`
    Attribute(AttributeSelector),
    /// `:not(...)`
    ///
    /// <https://developer.mozilla.org/en-US/docs/Web/CSS/Reference/Selectors/:not>
    Not(SelectorList),
    /// `:is(...)`
    ///
    /// <https://developer.mozilla.org/en-US/docs/Web/CSS/Reference/Selectors/:is>
    Is(SelectorList),
    /// `:has(...)`
    ///
    /// <https://developer.mozilla.org/en-US/docs/Web/CSS/Reference/Selectors/:has>
    Has(RelativeSelectorList),
}

/// A selector list used inside `:has()` where each entry may optionally start with
/// a combinator (relative selector syntax). No leading combinator defaults to descendant.
///
/// <https://developer.mozilla.org/en-US/docs/Web/CSS/CSS_selectors/Selectors_and_combinators>
#[derive(Debug, Clone)]
struct RelativeSelectorList(Vec<RelativeComplexSelector>);

#[derive(Debug, Clone)]
struct RelativeComplexSelector {
    /// Leading combinator; `None` means descendant (the default).
    leading: Option<Combinator>,
    selector: CombinatorSelector,
}

/// <https://developer.mozilla.org/en-US/docs/Web/CSS/Reference/Selectors/Attribute_selectors>
#[derive(Debug, Clone)]
struct AttributeSelector {
    name: String,
    /// No `op` means there just exists an attribute `name`.
    op: Option<(AttributeOp, String)>,
}

#[derive(Debug, Clone)]
enum AttributeOp {
    /// `[attr=val]` exact match
    Equal,
    /// `[attr~=val]` space-separated list includes val
    Includes,
    /// `[attr|=val]` equals val or starts with `val-`
    DashMatch,
    /// `[attr^=val]` starts with val
    Prefix,
    /// `[attr$=val]` ends with val
    Suffix,
    /// `[attr*=val]` contains val
    Substring,
}

// --- Parser ---

peg::parser!(grammar selector_parser() for str {
    rule whitespace() = [' ' | '\t' | '\n' | '\r']
    rule _()          = whitespace()*
    rule s()          = whitespace()+

    rule escape() -> char = "\\" c:[_] { c }

    rule ident_char() -> char
        = escape()
        / c:['a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_'] { c }

    // Tag names, class names, and IDs
    rule ident() -> String = chars:ident_char()+ { chars.into_iter().collect() }

    // Attribute names
    rule attr_name() -> String = chars:ident_char()+ { chars.into_iter().collect() }

    // Attribute value
    rule unquoted() -> char = [c if c != ']' && !c.is_ascii_whitespace()]
    rule attr_value() -> String
        = "\"" s:$((!"\"" [_])*) "\"" { s.to_string() }
        / "'"  s:$((!"'"  [_])*) "'"  { s.to_string() }
        / cs:unquoted()+             { cs.into_iter().collect() }

    rule attr_op() -> AttributeOp
        = "~=" { AttributeOp::Includes  }
        / "|=" { AttributeOp::DashMatch }
        / "^=" { AttributeOp::Prefix    }
        / "$=" { AttributeOp::Suffix    }
        / "*=" { AttributeOp::Substring }
        / "="  { AttributeOp::Equal     }

    rule attribute_selector() -> AttributeSelector
        = "[" _() name:attr_name() _() op:(op:attr_op() _() val:attr_value() { (op, val) })? _() "]"
        { AttributeSelector { name, op } }

    rule selector() -> Selector
        = "*"                              { Selector::Star  }
        / "#" id:ident()                   { Selector::Id(id)     }
        / "." cls:ident()                  { Selector::Class(cls) }
        / a:attribute_selector()           { Selector::Attribute(a) }
        / ":not(" _() list:selector_list() _() ")" { Selector::Not(list) }
        / ":is("  _() list:selector_list() _() ")" { Selector::Is(list)  }
        / ":has(" _() list:relative_selector_list_no_has() _() ")" { Selector::Has(list) }
        / t:ident()                        { Selector::Type(t)    }

    rule compound() -> CompoundSelector
        = selectors:selector()+ { CompoundSelector(selectors) }

    rule combinator() -> Combinator
        = _() ">" _() { Combinator::Child      }
        / s()         { Combinator::Descendant }

    rule complex() -> CombinatorSelector
        = first:compound() rest:(c:combinator() cs:compound() { (c, cs) })*
        { CombinatorSelector { first, rest } }

    pub rule selector_list() -> SelectorList
        = _() selectors:(complex() ++ (_() "," _())) _()
        { SelectorList(selectors) }

    // Restricted variants used inside :has() — identical to the above but omit :has(),
    // enforcing the spec prohibition on nesting :has() inside :has() at parse time.
    rule selector_no_has() -> Selector
        = "*"                              { Selector::Star  }
        / "#" id:ident()                   { Selector::Id(id)     }
        / "." cls:ident()                  { Selector::Class(cls) }
        / a:attribute_selector()           { Selector::Attribute(a) }
        / ":not(" _() list:selector_list_no_has() _() ")" { Selector::Not(list) }
        / ":is("  _() list:selector_list_no_has() _() ")" { Selector::Is(list)  }
        / t:ident()                        { Selector::Type(t)    }

    rule compound_no_has() -> CompoundSelector
        = selectors:selector_no_has()+ { CompoundSelector(selectors) }

    rule complex_no_has() -> CombinatorSelector
        = first:compound_no_has() rest:(c:combinator() cs:compound_no_has() { (c, cs) })*
        { CombinatorSelector { first, rest } }

    rule selector_list_no_has() -> SelectorList
        = _() selectors:(complex_no_has() ++ (_() "," _())) _()
        { SelectorList(selectors) }

    // Relative selector list: used inside :has(), each entry may start with a combinator.
    // No leading combinator defaults to descendant.
    rule relative_complex_no_has() -> RelativeComplexSelector
        = _() leading:combinator()? first:compound_no_has() rest:(c:combinator() cs:compound_no_has() { (c, cs) })*
        { RelativeComplexSelector { leading, selector: CombinatorSelector { first, rest } } }

    rule relative_selector_list_no_has() -> RelativeSelectorList
        = selectors:(relative_complex_no_has() ++ (_() "," _())) _()
        { RelativeSelectorList(selectors) }
});

/// Checks that `input` is a selector [`crate::lower::ConversionConfig::selector_filter`] accepts.
///
/// Returns a short, human readable error otherwise.
pub fn validate(input: &str) -> Result<(), String> {
    selector_parser::selector_list(input)
        .map(|_| ())
        .map_err(|e| {
            format!(
                "Invalid selector at character {}: expected {}",
                e.location.column, e.expected
            )
        })
}

impl SelectorList {
    pub fn parse(input: &str) -> Result<Self, String> {
        selector_parser::selector_list(input)
            .map_err(|e| format!("Parse error at `{:?}`: expected {}", e.location, e.expected))
    }

    pub fn matches(&self, node: Node) -> bool {
        self.0.iter().any(|s| s.matches(node))
    }
}

impl RelativeSelectorList {
    /// Matches if any relative selector finds a candidate under `node`.
    fn matches(&self, node: Node) -> bool {
        self.0.iter().any(|rel| {
            let leading = rel.leading.as_ref().unwrap_or(&Combinator::Descendant);
            node.descendants()
                .skip(1)
                .filter(roxmltree::Node::is_element)
                .any(|d| rel.selector.matches_relative(d, node, leading))
        })
    }
}

impl CombinatorSelector {
    /// Match by working right-to-left: the rightmost compound must match the node,
    /// then each combinator+compound is satisfied working up the DOM with backtracking.
    fn matches(&self, node: Node) -> bool {
        self.matches_scoped(node, None)
    }

    fn matches_relative(&self, node: Node, scope_root: Node, leading: &Combinator) -> bool {
        self.matches_scoped(node, Some((scope_root, leading)))
    }

    fn matches_scoped(&self, node: Node, scope: Option<(Node, &Combinator)>) -> bool {
        let Some((_, rightmost)) = self.rest.last() else {
            return self.first.matches(node)
                && scope.is_none_or(|(root, leading)| match leading {
                    Combinator::Descendant => true,
                    Combinator::Child => node.parent() == Some(root),
                });
        };
        rightmost.matches(node) && self.matches_left(self.rest.as_slice(), node, scope)
    }

    fn matches_left(
        &self,
        rest_slice: &[(Combinator, CompoundSelector)],
        current: Node,
        scope: Option<(Node, &Combinator)>,
    ) -> bool {
        let (target, combinator) = match rest_slice {
            [.., second_last, last] => (&second_last.1, &last.0),
            [last] => (&self.first, &last.0),
            [] => unreachable!(),
        };

        let satisfied = |candidate: Node| {
            if let Some((root, leading)) = scope {
                if candidate == root {
                    return false;
                }
                if rest_slice.len() == 1
                    && matches!(leading, Combinator::Child)
                    && candidate.parent() != Some(root)
                {
                    return false;
                }
            }
            target.matches(candidate)
                && (rest_slice.len() == 1
                    || self.matches_left(
                        rest_slice.split_last().expect("non-empty").1,
                        candidate,
                        scope,
                    ))
        };

        match combinator {
            Combinator::Descendant => {
                std::iter::successors(current.parent(), roxmltree::Node::parent)
                    .take_while(|n| scope.is_none_or(|(root, _)| *n != root))
                    .filter(roxmltree::Node::is_element)
                    .any(satisfied)
            }
            Combinator::Child => current
                .parent()
                .filter(roxmltree::Node::is_element)
                .is_some_and(satisfied),
        }
    }
}

impl CompoundSelector {
    fn matches(&self, node: Node) -> bool {
        self.0.iter().all(|s| s.matches(node))
    }
}

impl Selector {
    fn matches(&self, node: Node) -> bool {
        match self {
            Self::Star => true,
            Self::Type(t) => node.tag_name().name() == t,
            Self::Id(id) => node.attribute("id") == Some(id),
            Self::Class(cls) => node
                .attribute("class")
                .is_some_and(|c| c.split_whitespace().any(|w| w == cls)),
            Self::Attribute(attr) => attr.matches(node),
            Self::Not(list) => !list.matches(node),
            Self::Is(list) => list.matches(node),
            Self::Has(list) => list.matches(node),
        }
    }
}

impl AttributeSelector {
    fn matches(&self, node: Node) -> bool {
        // Use attribute-name matching across all attributes to support namespaced attrs
        // like `inkscape:label` which roxmltree may expose under a namespace.
        let value = node
            .attributes()
            .find(|a| {
                if let Some((prefix, local)) = self.name.split_once(':') {
                    if let Some(ns_uri) = node.lookup_namespace_uri(Some(prefix)) {
                        a.namespace() == Some(ns_uri) && a.name() == local
                    } else {
                        false
                    }
                } else {
                    a.name() == self.name
                }
            })
            .map(|a| a.value());

        match (&self.op, value) {
            (None, Some(_)) => true,
            (None | Some(_), None) => false,
            (Some((op, expected)), Some(val)) => match op {
                AttributeOp::Equal => val == expected,
                AttributeOp::Includes => val.split_whitespace().any(|w| w == expected),
                AttributeOp::DashMatch => {
                    val == expected
                        || (val.starts_with(expected.as_str())
                            && val.as_bytes().get(expected.len()) == Some(&b'-'))
                }
                AttributeOp::Prefix => val.starts_with(expected),
                AttributeOp::Suffix => val.ends_with(expected),
                AttributeOp::Substring => val.contains(expected),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};

    use super::*;
    use crate::lower::test_generators::{CLASSES, IDS, LABEL_VALS, TAGS, svg_doc};

    #[hegel::composite]
    fn simple_selector(tc: &TestCase, depth: u8, allow_has: bool) -> String {
        let max_choice = if depth > 0 {
            if allow_has { 7 } else { 6 }
        } else {
            4
        };
        match tc.draw(gs::integers::<u8>().min_value(0).max_value(max_choice)) {
            // anything
            0 => "*".to_string(),
            // element tag
            1 => tc.draw(gs::sampled_from(TAGS)).to_string(),
            // by id
            2 => format!("#{}", tc.draw(gs::sampled_from(IDS))),
            // by class
            3 => format!(".{}", tc.draw(gs::sampled_from(CLASSES))),
            // by attribute value
            4 => {
                let val = tc.draw(gs::sampled_from(LABEL_VALS));
                if tc.draw(gs::booleans()) {
                    format!("[inkscape\\:label=\"{val}\"]")
                } else {
                    format!("[data-k*=\"{val}\"]")
                }
            }
            // needs a nested selector
            5 => format!(":not({})", tc.draw(selector_list(depth - 1, allow_has))),
            // needs a nested selector
            6 => format!(":is({})", tc.draw(selector_list(depth - 1, allow_has))),
            _ => {
                // parent combinator
                let prefix = if tc.draw(gs::booleans()) { "> " } else { "" };
                format!(
                    ":has({prefix}{})",
                    tc.draw(complex_selector(depth - 1, false))
                )
            }
        }
    }

    #[test]
    fn test_validate() {
        assert!(validate(r#":not([d^=" M 0.00 0.00 L 683.00 0.00"])"#).is_ok());
        assert!(validate(r"g > path:not(#\#fafafcff)").is_ok());
        let err = validate("g >").unwrap_err();
        assert!(err.starts_with("Invalid selector at character"), "{err}");
    }

    #[test]
    fn test_parse() {
        // (selector, whether expected to parse successfully)
        let cases: &[(&str, bool)] = &[
            // types
            ("path", true),
            ("g", true),
            ("svg", true),
            // id & class
            ("#layer1", true),
            ("g#layer1", true),
            (".cut", true),
            ("path.cut", true),
            // attributes
            ("[id]", true),
            ("[id=foo]", true),
            ("[id=\"foo bar\"]", true),
            ("[style*=\"display:none\"]", true),
            ("[inkscape\\:label=\"Layer 1\"]", true),
            ("[inkscape:label=\"Layer 1\"]", false),
            ("g\\#layer1", true),
            // combinators
            ("g path", true),
            ("g > path", true),
            ("g.layer1 > path.cut", true),
            // selector list
            ("path, rect", true),
            ("path,rect", true),
            (".cut, .engrave, #border", true),
            // pseudo-classes
            (":not(.draft)", true),
            ("path:not(.draft)", true),
            (":is(path, rect)", true),
            (":is(path, rect):not(.draft)", true),
            (":not(path, rect)", true),
            (":has(path)", true),
            (":has(path.cut)", true),
            (":has(> path)", true),
            (":has(:not(.draft))", true),
            (":has(:is(path, rect))", true),
            // :has() inside :has() is forbidden
            (":has(:has(path))", false),
            (":has(:is(:has(path)))", false),
            (":has(:not(:has(path)))", false),
            // errors
            ("", false),
            (",", false),
            ("path >", false),
        ];

        for &(input, ok) in cases {
            let result = SelectorList::parse(input);
            if ok {
                result.unwrap_or_else(|e| panic!("expected parse ok for {input:?}: {e}"));
            } else {
                assert!(result.is_err(), "expected parse error for {input:?}");
            }
        }
    }

    #[hegel::composite]
    fn compound_selector(tc: &TestCase, depth: u8, allow_has: bool) -> String {
        let parts = tc.draw(
            gs::vecs(simple_selector(depth, allow_has))
                .min_size(1)
                .max_size(2),
        );
        parts.concat()
    }

    #[hegel::composite]
    fn complex_selector(tc: &TestCase, depth: u8, allow_has: bool) -> String {
        let mut out = tc.draw(compound_selector(depth, allow_has));
        let extra = tc.draw(gs::integers::<usize>().min_value(0).max_value(2));
        for _ in 0..extra {
            out.push_str(tc.draw(gs::sampled_from(&[" ", " > "])));
            out.push_str(&tc.draw(compound_selector(depth, allow_has)));
        }
        out
    }

    #[hegel::composite]
    fn selector_list(tc: &TestCase, depth: u8, allow_has: bool) -> String {
        let items = tc.draw(
            gs::vecs(complex_selector(depth, allow_has))
                .min_size(1)
                .max_size(2),
        );
        items.join(", ")
    }

    #[hegel::test]
    fn parse_accepts_valid_and_rejects_nested_has(tc: TestCase) {
        let valid = tc.draw(selector_list(2, true));
        assert!(
            SelectorList::parse(&valid).is_ok(),
            "generated valid selector failed to parse: {valid:?}"
        );

        let inner = tc.draw(complex_selector(0, false));
        for nested in [
            format!(":has(:has({inner}))"),
            format!(":has(:is(:has({inner})))"),
            format!(":has(:not(:has({inner})))"),
        ] {
            assert!(
                SelectorList::parse(&nested).is_err(),
                "nested :has() must be rejected: {nested:?}"
            );
        }
    }

    #[hegel::test]
    fn boolean_and_combinator_laws(tc: TestCase) {
        let xml = tc.draw(svg_doc(3)).to_xml();
        let doc = roxmltree::Document::parse(&xml).unwrap();

        let s1_str = tc.draw(complex_selector(1, true));
        let s2_str = tc.draw(complex_selector(1, true));
        let a_str = tc.draw(compound_selector(0, false));
        let b_str = tc.draw(compound_selector(0, false));

        let star = SelectorList::parse("*").unwrap();
        let s1 = SelectorList::parse(&s1_str).unwrap();
        let s2 = SelectorList::parse(&s2_str).unwrap();
        let not_s1 = SelectorList::parse(&format!(":not({s1_str})")).unwrap();
        let or_list = SelectorList::parse(&format!("{s1_str}, {s2_str}")).unwrap();
        let is_list = SelectorList::parse(&format!(":is({s1_str}, {s2_str})")).unwrap();
        let and_list = SelectorList::parse(&format!(":is({s1_str}):is({s2_str})")).unwrap();
        let a = SelectorList::parse(&a_str).unwrap();
        let b = SelectorList::parse(&b_str).unwrap();
        let child = SelectorList::parse(&format!("{a_str} > {b_str}")).unwrap();
        let desc = SelectorList::parse(&format!("{a_str} {b_str}")).unwrap();

        for node in doc.descendants().filter(roxmltree::Node::is_element) {
            assert!(star.matches(node));

            let m1 = s1.matches(node);
            let m2 = s2.matches(node);
            assert_eq!(not_s1.matches(node), !m1);
            assert_eq!(or_list.matches(node), m1 || m2);
            assert_eq!(is_list.matches(node), m1 || m2);
            assert_eq!(and_list.matches(node), m1 && m2);

            let expected_child = b.matches(node)
                && node
                    .parent()
                    .filter(roxmltree::Node::is_element)
                    .is_some_and(|p| a.matches(p));
            assert_eq!(child.matches(node), expected_child);

            let expected_desc = b.matches(node)
                && std::iter::successors(node.parent(), roxmltree::Node::parent)
                    .filter(roxmltree::Node::is_element)
                    .any(|anc| a.matches(anc));
            assert_eq!(desc.matches(node), expected_desc);

            if child.matches(node) {
                assert!(desc.matches(node));
            }
        }
    }

    #[hegel::test]
    fn has_scoping_matches_strict_descendants_only(tc: TestCase) {
        let xml = tc.draw(svg_doc(3)).to_xml();
        let doc = roxmltree::Document::parse(&xml).unwrap();

        let a_str = tc.draw(compound_selector(0, false));
        let b_str = tc.draw(compound_selector(0, false));

        let a = SelectorList::parse(&a_str).unwrap();
        let b = SelectorList::parse(&b_str).unwrap();
        let has_desc = SelectorList::parse(&format!(":has({b_str})")).unwrap();
        let has_child = SelectorList::parse(&format!(":has(> {b_str})")).unwrap();
        let has_nested_pair = SelectorList::parse(&format!(":has({a_str} > {b_str})")).unwrap();
        let has_direct_pair = SelectorList::parse(&format!(":has(> {a_str} > {b_str})")).unwrap();

        for node in doc.descendants().filter(roxmltree::Node::is_element) {
            let strict_descendants: Vec<_> = node
                .descendants()
                .skip(1)
                .filter(roxmltree::Node::is_element)
                .collect();

            assert_eq!(
                has_desc.matches(node),
                strict_descendants.iter().any(|&d| b.matches(d))
            );
            assert_eq!(
                has_child.matches(node),
                node.children()
                    .filter(roxmltree::Node::is_element)
                    .any(|c| b.matches(c))
            );
            // `a` must also be a strict descendant of `node`
            assert_eq!(
                has_nested_pair.matches(node),
                strict_descendants.iter().any(|&d| {
                    b.matches(d)
                        && d.parent().is_some_and(|p| {
                            p != node && strict_descendants.contains(&p) && a.matches(p)
                        })
                })
            );
            assert_eq!(
                has_direct_pair.matches(node),
                strict_descendants.iter().any(|&d| {
                    b.matches(d)
                        && d.parent()
                            .is_some_and(|p| p.parent() == Some(node) && a.matches(p))
                })
            );
        }
    }

    #[hegel::composite]
    fn ascii_token(tc: &TestCase) -> String {
        let bytes: [u8; 3] = tc.draw(gs::arrays(
            gs::integers::<u8>().min_value(b'a').max_value(b'z'),
        ));
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[hegel::test]
    fn attribute_selector_laws(tc: TestCase) {
        let xml = tc.draw(svg_doc(3)).to_xml();
        let doc = roxmltree::Document::parse(&xml).unwrap();

        let needle = tc.draw(gs::sampled_from(&[
            "foo", "bar", "Layer", "1", "display", "baz", "none",
        ]));

        let presence_sel = SelectorList::parse("[data-k]").unwrap();
        let namespaced_presence_sel = SelectorList::parse("[inkscape\\:label]").unwrap();
        let equal_sel = SelectorList::parse(&format!("[data-k=\"{needle}\"]")).unwrap();
        let includes_sel = SelectorList::parse(&format!("[data-k~=\"{needle}\"]")).unwrap();
        let dash_match_sel = SelectorList::parse(&format!("[data-k|=\"{needle}\"]")).unwrap();
        let prefix_sel = SelectorList::parse(&format!("[data-k^=\"{needle}\"]")).unwrap();
        let suffix_sel = SelectorList::parse(&format!("[data-k$=\"{needle}\"]")).unwrap();
        let substring_sel = SelectorList::parse(&format!("[data-k*=\"{needle}\"]")).unwrap();

        let op = tc.draw(gs::sampled_from(&["=", "~=", "|=", "^=", "$=", "*="]));
        let double_quoted = SelectorList::parse(&format!("[data-k{op}\"{needle}\"]")).unwrap();
        let single_quoted = SelectorList::parse(&format!("[data-k{op}'{needle}']")).unwrap();
        let unquoted = SelectorList::parse(&format!("[data-k{op}{needle}]")).unwrap();
        let namespaced =
            SelectorList::parse(&format!("[inkscape\\:label{op}\"{needle}\"]")).unwrap();

        for node in doc.descendants().filter(roxmltree::Node::is_element) {
            let has_attr = presence_sel.matches(node);
            assert_eq!(namespaced_presence_sel.matches(node), has_attr);

            let matches_equal = equal_sel.matches(node);
            let matches_includes = includes_sel.matches(node);
            let matches_dash_match = dash_match_sel.matches(node);
            let matches_prefix = prefix_sel.matches(node);
            let matches_suffix = suffix_sel.matches(node);
            let matches_substring = substring_sel.matches(node);

            // Assert by implication. If A, then X, Y, Z must necessarily be true.
            if matches_equal {
                assert!(
                    matches_includes
                        && matches_dash_match
                        && matches_prefix
                        && matches_suffix
                        && matches_substring
                );
            }
            if matches_dash_match {
                assert!(matches_prefix);
            }
            if matches_includes || matches_prefix || matches_suffix {
                assert!(matches_substring);
            }
            if matches_substring {
                assert!(has_attr);
            }

            let expected = double_quoted.matches(node);
            assert_eq!(single_quoted.matches(node), expected);
            assert_eq!(unquoted.matches(node), expected);
            assert_eq!(namespaced.matches(node), expected);
        }
    }

    #[hegel::test]
    fn attribute_selector_operator_witnesses(tc: TestCase) {
        let [first, second, third] = tc.draw(gs::arrays(ascii_token()));
        tc.assume(first != second && second != third && first != third);

        let xml = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><g id="dash" v="{first}-{second}"/><g id="words" v="{first} {second} {third}"/><g id="concat" v="{first}{second}"/></svg>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let node_by_id = |id: &str| {
            doc.descendants()
                .find(|node| node.attribute("id") == Some(id))
                .unwrap()
        };
        let matches = |node, selector: &str| SelectorList::parse(selector).unwrap().matches(node);

        let dash_node = node_by_id("dash");
        assert!(matches(dash_node, &format!("[v|={first}]")));
        assert!(matches(dash_node, &format!("[v^={first}]")));
        assert!(matches(dash_node, &format!("[v$={second}]")));
        assert!(!matches(dash_node, &format!("[v={first}]")));
        assert!(!matches(dash_node, &format!("[v~={first}]")));
        assert!(!matches(dash_node, &format!("[v|={second}]")));

        let words_node = node_by_id("words");
        assert!(matches(words_node, &format!("[v~={second}]")));
        assert!(matches(words_node, &format!("[v*={second}]")));
        assert!(!matches(words_node, &format!("[v={second}]")));
        assert!(!matches(words_node, &format!("[v^={second}]")));
        assert!(!matches(words_node, &format!("[v$={second}]")));
        assert!(!matches(words_node, &format!("[v|={second}]")));

        let concat_node = node_by_id("concat");
        assert!(matches(concat_node, &format!("[v^={first}]")));
        assert!(matches(concat_node, &format!("[v$={second}]")));
        assert!(!matches(concat_node, &format!("[v|={first}]")));
        assert!(!matches(concat_node, &format!("[v~={first}]")));
        assert!(!matches(concat_node, &format!("[v={first}]")));
    }
}
