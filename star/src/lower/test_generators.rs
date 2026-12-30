//! Shared `hegel` SVG document and element generators for `lower` property tests.

use std::fmt::Write as _;

use hegel::{TestCase, generators as gs};

use crate::{
    geom::primitives::{Box2D, Point, point},
    turtle::elements::test_generators::{coord, point_in, rect_in},
};

pub const TAGS: &[&str] = &["g", "path", "rect", "circle", "line"];
pub const CLASSES: &[&str] = &["a", "b", "cut", "draft"];
pub const IDS: &[&str] = &["n1", "n2", "layer1", "nested"];
pub const LABEL_VALS: &[&str] = &["Layer 1", "foo", "foo-bar", "bar baz", "display:none"];
const CLIP_IDS: &[&str] = &["clip1", "clip2"];

#[derive(Debug, Clone)]
pub enum SvgNodeKind {
    Group(Vec<SvgNode>),
    Rect(Box2D),
    Circle { center: Point, r: f64 },
    Line { from: Point, to: Point },
    Path(Vec<Point>),
}

#[derive(Debug, Clone)]
pub struct SvgNode {
    pub kind: SvgNodeKind,
    pub id: Option<&'static str>,
    pub classes: Vec<&'static str>,
    pub label: Option<&'static str>,
    pub transform: Option<String>,
    pub fill: Option<&'static str>,
    pub stroke: Option<&'static str>,
    pub clip_path: Option<&'static str>,
}

impl SvgNode {
    pub fn write_xml(&self, out: &mut String) {
        let tag = match &self.kind {
            SvgNodeKind::Group(_) => "g",
            SvgNodeKind::Rect(_) => "rect",
            SvgNodeKind::Circle { .. } => "circle",
            SvgNodeKind::Line { .. } => "line",
            SvgNodeKind::Path(_) => "path",
        };
        let _ = write!(out, "<{tag}");
        if let Some(id) = self.id {
            let _ = write!(out, " id=\"{id}\"");
        }
        if !self.classes.is_empty() {
            let _ = write!(out, " class=\"{}\"", self.classes.join(" "));
        }
        if let Some(label) = self.label {
            let _ = write!(out, " data-k=\"{label}\" inkscape:label=\"{label}\"");
        }
        if let Some(transform) = &self.transform {
            let _ = write!(out, " transform=\"{transform}\"");
        }
        if let Some(fill) = self.fill {
            let _ = write!(out, " fill=\"{fill}\"");
        }
        if let Some(stroke) = self.stroke {
            let _ = write!(out, " stroke=\"{stroke}\"");
        }
        if let Some(clip_id) = self.clip_path {
            let _ = write!(out, " clip-path=\"url(#{clip_id})\"");
        }

        match &self.kind {
            SvgNodeKind::Group(children) => {
                if children.is_empty() {
                    out.push_str("/>");
                } else {
                    out.push('>');
                    for child in children {
                        child.write_xml(out);
                    }
                    out.push_str("</g>");
                }
            }
            SvgNodeKind::Rect(r) => {
                let _ = write!(
                    out,
                    " x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"/>",
                    r.min.x,
                    r.min.y,
                    r.width(),
                    r.height()
                );
            }
            SvgNodeKind::Circle { center, r } => {
                let _ = write!(out, " cx=\"{}\" cy=\"{}\" r=\"{r}\"/>", center.x, center.y);
            }
            SvgNodeKind::Line { from, to } => {
                let _ = write!(
                    out,
                    " x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>",
                    from.x, from.y, to.x, to.y
                );
            }
            SvgNodeKind::Path(pts) => {
                out.push_str(" d=\"");
                for (i, p) in pts.iter().enumerate() {
                    let cmd = if i == 0 { 'M' } else { 'L' };
                    let _ = write!(out, "{cmd} {} {} ", p.x, p.y);
                }
                if pts.len() >= 3 {
                    out.push('Z');
                }
                out.push_str("\"/>");
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct SvgDoc {
    pub width: f64,
    pub height: f64,
    pub unit: &'static str,
    pub clip_paths: Vec<(&'static str, Box2D)>,
    pub children: Vec<SvgNode>,
}

impl SvgDoc {
    pub fn is_physical_unit(&self) -> bool {
        matches!(self.unit, "mm" | "cm" | "in" | "pt" | "pc")
    }

    pub fn to_xml(&self) -> String {
        let mut out = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:inkscape="http://www.inkscape.org/namespaces/inkscape" width="{}{}" height="{}{}" viewBox="0 0 {} {}">"#,
            self.width, self.unit, self.height, self.unit, self.width, self.height
        );
        if !self.clip_paths.is_empty() {
            out.push_str("<defs>");
            for &(id, r) in &self.clip_paths {
                let _ = write!(
                    out,
                    "<clipPath id=\"{id}\"><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"/></clipPath>",
                    r.min.x,
                    r.min.y,
                    r.width(),
                    r.height()
                );
            }
            out.push_str("</defs>");
        }
        for child in &self.children {
            child.write_xml(&mut out);
        }
        out.push_str("</svg>");
        out
    }
}

#[hegel::composite]
fn optional_transform(tc: &TestCase) -> Option<String> {
    if !tc.draw(gs::booleans()) {
        return None;
    }
    Some(
        match tc.draw(gs::integers::<u8>().min_value(0).max_value(2)) {
            0 => format!(
                "translate({}, {})",
                tc.draw(coord(-20.0, 20.0)),
                tc.draw(coord(-20.0, 20.0))
            ),
            1 => format!(
                "scale({}, {})",
                tc.draw(coord(0.25, 2.0)),
                tc.draw(coord(0.25, 2.0))
            ),
            _ => format!("rotate({})", tc.draw(coord(-180.0, 180.0))),
        },
    )
}

#[hegel::composite]
pub fn svg_node(tc: &TestCase, max_depth: u8, bounds: Box2D) -> SvgNode {
    let max_kind = if max_depth > 0 { 4 } else { 3 };
    let kind = match tc.draw(gs::integers::<u8>().min_value(0).max_value(max_kind)) {
        0 => SvgNodeKind::Rect(tc.draw(rect_in(bounds, 1.0))),
        1 => SvgNodeKind::Circle {
            center: tc.draw(point_in(bounds)),
            r: tc.draw(coord(
                1.0,
                (bounds.width().min(bounds.height()) * 0.25).max(1.0),
            )),
        },
        2 => {
            let [from, to] = tc.draw(gs::arrays(point_in(bounds)));
            SvgNodeKind::Line { from, to }
        }
        3 => {
            let pts = tc.draw(gs::vecs(point_in(bounds)).min_size(2).max_size(4));
            SvgNodeKind::Path(pts)
        }
        _ => {
            let children = tc.draw(gs::vecs(svg_node(max_depth - 1, bounds)).max_size(3));
            SvgNodeKind::Group(children)
        }
    };

    let id = tc
        .draw(gs::booleans())
        .then(|| tc.draw(gs::sampled_from(IDS)));
    let classes = tc.draw(gs::vecs(gs::sampled_from(CLASSES)).max_size(3));
    let label = tc
        .draw(gs::booleans())
        .then(|| tc.draw(gs::sampled_from(LABEL_VALS)));
    let transform = tc.draw(optional_transform());
    let fill = tc
        .draw(gs::booleans())
        .then(|| tc.draw(gs::sampled_from(&["none", "black"])));
    let stroke = tc
        .draw(gs::booleans())
        .then(|| tc.draw(gs::sampled_from(&["none", "black"])));
    let clip_path = tc
        .draw(gs::booleans())
        .then(|| tc.draw(gs::sampled_from(CLIP_IDS)));

    SvgNode {
        kind,
        id,
        classes,
        label,
        transform,
        fill,
        stroke,
        clip_path,
    }
}

#[hegel::composite]
pub fn svg_doc(tc: &TestCase, max_depth: u8) -> SvgDoc {
    let width = tc.draw(coord(20.0, 200.0));
    let height = tc.draw(coord(20.0, 200.0));
    let unit = tc.draw(gs::sampled_from(&["mm", "cm", "in", "pt", "pc", "px", ""]));
    let bounds = Box2D::new(point(0.0, 0.0), point(width, height));

    let clip_paths: Vec<_> = CLIP_IDS
        .iter()
        .filter(|_| tc.draw(gs::booleans()))
        .map(|&id| (id, tc.draw(rect_in(bounds, 2.0))))
        .collect();

    let children = tc.draw(
        gs::vecs(svg_node(max_depth, bounds))
            .min_size(1)
            .max_size(3),
    );
    SvgDoc {
        width,
        height,
        unit,
        clip_paths,
        children,
    }
}
