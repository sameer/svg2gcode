//! Handles SVG unit conversion.

use std::{f64, str::FromStr};

use log::warn;
use roxmltree::Node;
use svgtypes::Length;

use super::elements::ViewportState;

/// The DPI assumed by CSS is 96.
///
/// <https://www.w3.org/TR/css3-values/#absolute-lengths>
pub(crate) const CSS_DEFAULT_DPI: f64 = 96.;

/// Used to compute percentages correctly
///
/// <https://www.w3.org/TR/SVG/coords.html#Units>
#[derive(Clone, Copy)]
pub enum DimensionHint {
    Horizontal,
    Vertical,
    Other,
}

/// Parse a single SVG `<length>` attribute value.
///
/// Rejects values with trailing tokens or syntax errors.
pub fn parse_length_attr(node: Node, attr: &str) -> Option<Length> {
    Length::from_str(node.attribute(attr)?.trim()).ok()
}

impl ViewportState {
    /// Convenience function for converting a length attribute to user units
    pub fn length_attr_to_user_units(&self, node: Node, attr: &str) -> Option<f64> {
        Some(self.length_to_user_units(
            parse_length_attr(node, attr)?,
            match attr {
                "x" | "x1" | "x2" | "cx" | "rx" | "width" => DimensionHint::Horizontal,
                "y" | "y1" | "y2" | "cy" | "ry" | "height" => DimensionHint::Vertical,
                _ => DimensionHint::Other,
            },
        ))
    }
    /// Convenience function for converting [`Length`] to user units
    ///
    /// Absolute physical lengths (`cm`, `mm`, `in`, `pc`, `pt`) are listed in
    /// [CSS 4 §6.2](https://www.w3.org/TR/css-values/#absolute-lengths) and converted using the
    /// configured DPI so physical dimensions remain invariant when user units are later converted
    /// to millimeters. Unitless and `px` values remain in user units and scale with the configured
    /// DPI. Relative lengths in [CSS 4 §6.1](https://www.w3.org/TR/css-values/#relative-lengths)
    /// assume `1em = 2ex = 16px`.
    pub fn length_to_user_units(&self, l: Length, hint: DimensionHint) -> f64 {
        use svgtypes::LengthUnit::{Cm, Em, Ex, In, Mm, None, Pc, Percent, Pt, Px};
        use uom::si::{
            f64::Length,
            length::{centimeter, inch, millimeter, pica_computer, point_computer},
        };

        let dpi = self.dpi();
        match l.unit {
            Cm => Length::new::<centimeter>(l.number).get::<inch>() * dpi,
            Mm => Length::new::<millimeter>(l.number).get::<inch>() * dpi,
            In => Length::new::<inch>(l.number).get::<inch>() * dpi,
            Pc => Length::new::<pica_computer>(l.number).get::<inch>() * dpi,
            Pt => Length::new::<point_computer>(l.number).get::<inch>() * dpi,
            // https://www.w3.org/TR/SVG/coords.html#ViewportSpace says None should be treated as Px
            Px | None => l.number,
            Em => {
                warn!("Converting from em to user units assumes 1em = 16px");
                16. * l.number
            }
            Ex => {
                warn!("Converting from ex to user units assumes 1ex = 8px");
                8. * l.number
            }
            // https://www.w3.org/TR/SVG/coords.html#Units
            Percent => {
                if let Some([width, height]) = self.current_dims() {
                    let scale = match hint {
                        DimensionHint::Horizontal => width,
                        DimensionHint::Vertical => height,
                        DimensionHint::Other => {
                            (width.powi(2) + height.powi(2)).sqrt() / f64::consts::SQRT_2
                        }
                    };
                    l.number / 100. * scale
                } else {
                    warn!("A percentage without an established viewport is not valid!");
                    l.number / 100.
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};
    use roxmltree::Document;
    use svgtypes::LengthUnit;

    use super::*;
    use crate::turtle::elements::test_generators::coord;

    #[hegel::test]
    fn parse_length_attr_roundtrips_and_rejects_trailing_tokens(tc: TestCase) {
        let number = tc.draw(coord(-1000.0, 1000.0));
        let (unit_str, unit) = tc.draw(gs::sampled_from(&[
            ("", LengthUnit::None),
            ("px", LengthUnit::Px),
            ("mm", LengthUnit::Mm),
            ("cm", LengthUnit::Cm),
            ("in", LengthUnit::In),
            ("pt", LengthUnit::Pt),
            ("pc", LengthUnit::Pc),
            ("em", LengthUnit::Em),
            ("ex", LengthUnit::Ex),
            ("%", LengthUnit::Percent),
        ]));
        let ws_pre = tc.draw(gs::sampled_from(&["", " ", "\t\n "]));
        let ws_post = tc.draw(gs::sampled_from(&["", " ", " \n"]));
        let trailing = tc.draw(gs::sampled_from(&["bogus", "10", "10mm", "px"]));

        let xml = format!(
            r#"<rect valid="{ws_pre}{number}{unit_str}{ws_post}" trailing="{number}{unit_str} {trailing}" bad_unit="{number}foo" empty="{ws_pre}"/>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let node = doc.root_element();

        let parsed = parse_length_attr(node, "valid").expect("valid length should parse");
        assert_eq!(parsed.unit, unit);
        assert!((parsed.number - number).abs() < 1e-12);

        assert_eq!(parse_length_attr(node, "trailing"), None);
        assert_eq!(parse_length_attr(node, "bad_unit"), None);
        assert_eq!(parse_length_attr(node, "empty"), None);
        assert_eq!(parse_length_attr(node, "missing"), None);
    }
}
