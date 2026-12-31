use ::g_code::emit::{FormatOptions, Token};
use pretty_assertions::assert_eq;
use roxmltree::ParsingOptions;
use svg2star::lower::ConversionConfig;
use svgtypes::{Length, LengthUnit};

use super::*;
use crate::config::SupportedFunctionality;

/// The values change between debug and release builds for circular interpolation,
/// so only check within a rough tolerance
const TOLERANCE: f64 = 1E-10;

fn get_actual(
    input: &str,
    circular_interpolation: bool,
    dimensions: [Option<Length>; 2],
) -> Vec<Token<'_>> {
    let gcode_config = GCodeConfig::default();
    let options = ConversionOptions { dimensions };
    let document = roxmltree::Document::parse_with_options(
        input,
        ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )
    .unwrap();

    let machine = Machine::new(
        SupportedFunctionality {
            circular_interpolation,
        },
        None,
        None,
        None,
        None,
    );
    svg_to_gcode(&document, &gcode_config, options, machine)
}

fn assert_close(left: Vec<Token<'_>>, right: Vec<Token<'_>>) {
    let mut code = String::new();
    ::g_code::emit::format_gcode_fmt(left.iter(), FormatOptions::default(), &mut code).unwrap();
    assert_eq!(left.len(), right.len(), "{code}");
    for (i, pair) in left.into_iter().zip(right).enumerate() {
        match pair {
            (Token::Field(l), Token::Field(r)) => {
                assert_eq!(l.letters, r.letters);
                if let (Some(l_value), Some(r_value)) = (l.value.as_f64(), r.value.as_f64()) {
                    assert!(
                        (l_value - r_value).abs() < TOLERANCE,
                        "Values differ significantly at {i}: {l} vs {r} ({})",
                        (l_value - r_value).abs()
                    );
                } else {
                    assert_eq!(l, r);
                }
            }
            (l, r) => {
                assert_eq!(l, r, "Differs at {i}");
            }
        }
    }
}

#[test]
fn square_produces_expected_gcode() {
    let expected = ::g_code::parse::file_parser(include_str!("../tests/square.gcode"))
        .unwrap()
        .iter_emit_tokens()
        .collect::<Vec<_>>();
    let actual = get_actual(include_str!("../tests/square.svg"), false, [None; 2]);

    assert_close(actual, expected);
}

#[test]
fn square_dimension_override_produces_expected_gcode() {
    let side_length = Length {
        number: 10.,
        unit: LengthUnit::Mm,
    };

    let expected = ::g_code::parse::file_parser(include_str!("../tests/square.gcode"))
        .unwrap()
        .iter_emit_tokens()
        .collect::<Vec<_>>();

    let dimensionless = include_str!("../tests/square_dimensionless.svg");
    let percentage = dimensionless.replacen("<svg", r#"<svg width="100%" height="100%""#, 1);

    for square in [
        include_str!("../tests/square.svg"),
        dimensionless,
        percentage.as_str(),
    ] {
        assert_close(
            get_actual(square, false, [Some(side_length); 2]),
            expected.clone(),
        );
        assert_close(
            get_actual(square, false, [Some(side_length), None]),
            expected.clone(),
        );
        assert_close(
            get_actual(square, false, [None, Some(side_length)]),
            expected.clone(),
        );
    }
}

#[test]
fn square_transformed_produces_expected_gcode() {
    let square_transformed = include_str!("../tests/square_transformed.svg");
    let expected = ::g_code::parse::file_parser(include_str!("../tests/square_transformed.gcode"))
        .unwrap()
        .iter_emit_tokens()
        .collect::<Vec<_>>();
    let actual = get_actual(square_transformed, false, [None; 2]);

    assert_close(actual, expected);
}

#[test]
fn square_transformed_nested_produces_expected_gcode() {
    let square_transformed = include_str!("../tests/square_transformed_nested.svg");
    let expected =
        ::g_code::parse::file_parser(include_str!("../tests/square_transformed_nested.gcode"))
            .unwrap()
            .iter_emit_tokens()
            .collect::<Vec<_>>();
    let actual = get_actual(square_transformed, false, [None; 2]);

    assert_close(actual, expected);
}

#[test]
fn square_viewport_produces_expected_gcode() {
    let square_viewport = include_str!("../tests/square_viewport.svg");
    let expected = ::g_code::parse::file_parser(include_str!("../tests/square_viewport.gcode"))
        .unwrap()
        .iter_emit_tokens()
        .collect::<Vec<_>>();
    let actual = get_actual(square_viewport, false, [None; 2]);

    assert_close(actual, expected);
}

#[test]
fn square_percentage_dimensions_are_relative_to_view_box() {
    let square = include_str!("../tests/square_dimensionless.svg");
    for (percentage, absolute) in [
        (r#"width="100%" height="100%""#, r#"width="10" height="10""#),
        (r#"width="100%""#, r#"width="10" height="10""#),
        (r#"width="50%" height="50%""#, r#"width="5" height="5""#),
        // The absolute dimension determines the other
        (r#"width="100%" height="20""#, r#"width="20" height="20""#),
    ] {
        let [percentage, absolute] = [percentage, absolute]
            .map(|dimensions| square.replacen("<svg", &format!("<svg {dimensions}"), 1));

        assert_close(
            get_actual(&percentage, false, [None; 2]),
            get_actual(&absolute, false, [None; 2]),
        );
    }
}

#[test]
fn circular_interpolation_produces_expected_gcode() {
    let circular_interpolation = include_str!("../tests/circular_interpolation.svg");
    let expected =
        ::g_code::parse::file_parser(include_str!("../tests/circular_interpolation.gcode"))
            .unwrap()
            .iter_emit_tokens()
            .collect::<Vec<_>>();
    let actual = get_actual(circular_interpolation, true, [None; 2]);

    assert_close(actual, expected);
}

#[test]
fn svg_with_smooth_curves_produces_expected_gcode() {
    let svg = include_str!("../tests/smooth_curves.svg");

    let expected = ::g_code::parse::file_parser(include_str!("../tests/smooth_curves.gcode"))
        .unwrap()
        .iter_emit_tokens()
        .collect::<Vec<_>>();

    let file = if cfg!(debug_assertions) {
        include_str!("../tests/smooth_curves_circular_interpolation.gcode")
    } else {
        include_str!("../tests/smooth_curves_circular_interpolation_release.gcode")
    };
    let expected_circular_interpolation = ::g_code::parse::file_parser(file)
        .unwrap()
        .iter_emit_tokens()
        .collect::<Vec<_>>();
    assert_close(get_actual(svg, false, [None; 2]), expected);

    assert_close(
        get_actual(svg, true, [None; 2]),
        expected_circular_interpolation,
    );
}

#[test]
fn shapes_produces_expected_gcode() {
    let shapes = include_str!("../tests/shapes.svg");
    let expected = ::g_code::parse::file_parser(include_str!("../tests/shapes.gcode"))
        .unwrap()
        .iter_emit_tokens()
        .collect::<Vec<_>>();
    let actual = get_actual(shapes, false, [None; 2]);

    assert_close(actual, expected);
}

#[test]
fn use_defs_produces_expected_gcode() {
    let svg = include_str!("../tests/use_defs.svg");
    let expected = ::g_code::parse::file_parser(include_str!("../tests/use_defs.gcode"))
        .unwrap()
        .iter_emit_tokens()
        .collect::<Vec<_>>();
    let actual = get_actual(svg, false, [None; 2]);

    assert_close(actual, expected);
}

#[test]
fn use_xlink_href_produces_expected_gcode() {
    let svg = include_str!("../tests/use_xlink_href.svg");
    let expected = ::g_code::parse::file_parser(include_str!("../tests/use_xlink_href.gcode"))
        .unwrap()
        .iter_emit_tokens()
        .collect::<Vec<_>>();
    let actual = get_actual(svg, false, [None; 2]);

    assert_close(actual, expected);
}

#[test]
fn use_symbol_produces_expected_gcode() {
    let svg = include_str!("../tests/use_symbol.svg");
    let expected = ::g_code::parse::file_parser(include_str!("../tests/use_symbol.gcode"))
        .unwrap()
        .iter_emit_tokens()
        .collect::<Vec<_>>();
    let actual = get_actual(svg, false, [None; 2]);

    assert_close(actual, expected);
}

/// `x` and `y` on a `<use>` are a translation inside of its `transform`
///
/// <https://www.w3.org/TR/SVG2/struct.html#UseLayout>
#[test]
fn use_position_is_applied_before_its_transform() {
    let with_position = get_actual(include_str!("../tests/use_transform.svg"), false, [None; 2]);
    let manual = get_actual(
        include_str!("../tests/use_transform_equivalent.svg"),
        false,
        [None; 2],
    );
    assert_close(with_position, manual);
}

#[test]
fn transform_origin_produces_expected_gcode() {
    let svg = include_str!("../tests/transform_origin.svg");
    let expected = ::g_code::parse::file_parser(include_str!("../tests/transform_origin.gcode"))
        .unwrap()
        .iter_emit_tokens()
        .collect::<Vec<_>>();
    let actual = get_actual(svg, false, [None; 2]);
    assert_close(actual, expected);
}

/// `transform-origin="5 5"` with `rotate(90)` should be identical to the
/// manual SVG equivalent `translate(5,5) rotate(90) translate(-5,-5)`
#[test]
fn transform_origin_matches_manual_equivalent() {
    let with_origin = get_actual(
        include_str!("../tests/transform_origin.svg"),
        false,
        [None; 2],
    );
    let manual = get_actual(
        include_str!("../tests/transform_origin_equivalent.svg"),
        false,
        [None; 2],
    );
    assert_close(with_origin, manual);
}

/// Regression test for <https://github.com/sameer/svg2gcode/issues/105>
#[test]
fn issue_105_optimize_path_order_does_not_shrink_output() {
    let svg = include_str!("../tests/square.svg");
    let document = roxmltree::Document::parse_with_options(
        svg,
        ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )
    .unwrap();
    let machine = Machine::new(
        SupportedFunctionality {
            circular_interpolation: false,
        },
        None,
        None,
        None,
        None,
    );
    let normal = svg_to_gcode(
        &document,
        &GCodeConfig::default(),
        ConversionOptions::default(),
        machine.clone(),
    );
    let optimized = svg_to_gcode(
        &document,
        &GCodeConfig {
            inner: ConversionConfig {
                optimize_path_order: true,
                ..Default::default()
            },
            ..Default::default()
        },
        ConversionOptions::default(),
        machine,
    );

    // Collect and sort all numeric coordinate values from each output.
    // Path reordering changes token order but not the set of coordinate values.
    // The bug caused optimized values to be ~0.265x smaller than normal.
    let mut normal_values: Vec<f64> = normal
        .iter()
        .filter_map(|t| {
            if let Token::Field(f) = t {
                f.value.as_f64()
            } else {
                None
            }
        })
        .collect();
    let mut optimized_values: Vec<f64> = optimized
        .iter()
        .filter_map(|t| {
            if let Token::Field(f) = t {
                f.value.as_f64()
            } else {
                None
            }
        })
        .collect();

    normal_values.sort_by(f64::total_cmp);
    optimized_values.sort_by(f64::total_cmp);
    assert_eq!(normal_values, optimized_values);
}

mod hegel_tests {
    use hegel::{TestCase, generators as gs};
    use rust_decimal::Decimal;
    use svg2star::{
        geom::{
            curves::{ArcFlags, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc},
            primitives::{Angle, Point, point, vector},
        },
        turtle::{
            Turtle,
            elements::{DrawCommand, Stroke},
        },
    };

    use super::*;

    fn draw_point(tc: &TestCase, near: Option<Point>, tol: f64) -> Point {
        if let Some(p) = near
            && tc.draw(gs::booleans())
        {
            let dx =
                f64::from(tc.draw(gs::integers::<i32>().min_value(-4).max_value(4))) * (tol * 0.1);
            let dy =
                f64::from(tc.draw(gs::integers::<i32>().min_value(-4).max_value(4))) * (tol * 0.1);
            return point(p.x + dx, p.y + dy);
        }
        let x = f64::from(tc.draw(gs::integers::<i32>().min_value(0).max_value(500))) * 0.1;
        let y = f64::from(tc.draw(gs::integers::<i32>().min_value(0).max_value(500))) * 0.1;
        point(x, y)
    }

    fn draw_stroke(tc: &TestCase, near: Option<Point>, tol: f64) -> (Stroke, Point) {
        let start = draw_point(tc, near, tol);
        let mut cur = start;
        let n = tc.draw(gs::integers::<usize>().min_value(1).max_value(5));
        let mut cmds = Vec::with_capacity(n);
        for _ in 0..n {
            let to = draw_point(tc, Some(cur), tol);
            let cmd = match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
                0 => DrawCommand::LineTo(LineSegment { from: cur, to }),
                1 => DrawCommand::QuadraticBezier(QuadraticBezierSegment {
                    from: cur,
                    ctrl: draw_point(tc, Some(cur), tol),
                    to,
                }),
                2 => DrawCommand::CubicBezier(CubicBezierSegment {
                    from: cur,
                    ctrl1: draw_point(tc, Some(cur), tol),
                    ctrl2: draw_point(tc, Some(to), tol),
                    to,
                }),
                _ => {
                    let arc = SvgArc {
                        from: cur,
                        to,
                        radii: vector(
                            f64::from(tc.draw(gs::integers::<u16>().min_value(1).max_value(200)))
                                * 0.05,
                            f64::from(tc.draw(gs::integers::<u16>().min_value(1).max_value(200)))
                                * 0.05,
                        ),
                        x_rotation: Angle::zero(),
                        flags: ArcFlags {
                            large_arc: tc.draw(gs::booleans()),
                            sweep: tc.draw(gs::booleans()),
                        },
                    };
                    if arc.is_straight_line() {
                        DrawCommand::LineTo(LineSegment { from: cur, to })
                    } else {
                        DrawCommand::Arc(arc)
                    }
                }
            };
            cmds.push(cmd);
            cur = to;
        }
        (Stroke::new(start, cmds, None), cur)
    }

    fn run_turtle(
        strokes: Vec<Stroke>,
        tolerance: f64,
        circular_interpolation: bool,
        tool_on: Option<&str>,
        tool_off: Option<&str>,
    ) -> String {
        let machine = Machine::new(
            SupportedFunctionality {
                circular_interpolation,
            },
            tool_on.map(|s| ::g_code::parse::snippet_parser(s).unwrap()),
            tool_off.map(|s| ::g_code::parse::snippet_parser(s).unwrap()),
            None,
            None,
        );
        let mut turtle = GCodeTurtle::new(
            machine,
            Decimal::from_f64(tolerance).unwrap().normalize(),
            Decimal::from(300),
        );
        turtle.begin();
        for stroke in strokes {
            turtle.stroke(stroke);
        }
        turtle.end();
        let mut out = String::new();
        ::g_code::emit::format_gcode_fmt(&turtle.program, FormatOptions::default(), &mut out)
            .unwrap();
        out
    }

    /// Any sequence of strokes with arbitrary curves, arcs, and tolerances must never
    /// emit consecutive `G0`/`G1`/`G2`/`G3` moves to the same rounded `(X, Y)` or a `G2`/`G3` with `R0`.
    #[hegel::test]
    fn no_consecutive_duplicate_xy_moves(tc: TestCase) {
        let tolerance = tc.draw(gs::sampled_from(vec![0.1, 0.01, 0.002, 0.0005]));
        let circular_interpolation = tc.draw(gs::booleans());
        let n_strokes = tc.draw(gs::integers::<usize>().min_value(1).max_value(4));

        let mut strokes = Vec::with_capacity(n_strokes);
        let mut last = None;
        for _ in 0..n_strokes {
            let (stroke, end) = draw_stroke(&tc, last, tolerance);
            strokes.push(stroke);
            last = Some(end);
        }

        let gcode = run_turtle(strokes, tolerance, circular_interpolation, None, None);

        let mut prev_xy = None;
        for line in gcode.lines() {
            let mut words = line.split_whitespace();
            let Some(cmd @ ("G0" | "G1" | "G2" | "G3")) = words.next() else {
                continue;
            };
            let rest: Vec<_> = words.collect();
            let x = rest.iter().find_map(|w| w.strip_prefix('X'));
            let y = rest.iter().find_map(|w| w.strip_prefix('Y'));
            if let (Some(x), Some(y)) = (x, y) {
                assert_ne!(prev_xy, Some((x, y)), "duplicate XY move:\n{gcode}");
                prev_xy = Some((x, y));
            }
            if matches!(cmd, "G2" | "G3") {
                let r: f64 = rest
                    .iter()
                    .find_map(|w| w.strip_prefix('R'))
                    .unwrap()
                    .parse()
                    .unwrap();
                assert!(r > 0.0, "zero-radius arc:\n{gcode}");
            }
        }
    }

    /// When `tool_off` is non-empty, we don't assume it left XY unchanged: every `tool_on`
    /// must still be immediately preceded by a `G0 X.. Y..` rapid move.
    #[hegel::test]
    fn non_empty_tool_off_preserves_rapid_move_before_tool_on(tc: TestCase) {
        let tolerance = tc.draw(gs::sampled_from(vec![0.1, 0.01, 0.002]));
        let (s1, end) = draw_stroke(&tc, None, tolerance);
        let (s2, _) = draw_stroke(&tc, Some(end), tolerance);

        let gcode = run_turtle(
            vec![s1, s2],
            tolerance,
            tc.draw(gs::booleans()),
            Some("M3"),
            Some("M5"),
        );

        let lines: Vec<_> = gcode.lines().collect();
        for (i, &line) in lines.iter().enumerate() {
            if line == "M3" {
                let prev = lines.get(i.saturating_sub(1)).copied().unwrap_or("");
                assert!(
                    prev.starts_with("G0 X"),
                    "expected G0 XY before M3 at line {i}:\n{gcode}"
                );
            }
        }
    }

    /// `F` is modal, so each stroke sets the feedrate on its first cutting move only.
    #[hegel::test]
    fn feedrate_is_set_once_per_stroke(tc: TestCase) {
        let tolerance = tc.draw(gs::sampled_from(vec![0.1, 0.01, 0.002]));
        let circular_interpolation = tc.draw(gs::booleans());
        let n_strokes = tc.draw(gs::integers::<usize>().min_value(1).max_value(4));

        let mut strokes = Vec::with_capacity(n_strokes);
        let mut last = None;
        for _ in 0..n_strokes {
            let (stroke, end) = draw_stroke(&tc, last, tolerance);
            strokes.push(stroke);
            last = Some(end);
        }

        let gcode = run_turtle(
            strokes,
            tolerance,
            circular_interpolation,
            Some("M3"),
            Some("M5"),
        );

        let mut tool_ons = 0;
        let mut cutting_moves_in_stroke = 0;
        for line in gcode.lines() {
            let mut words = line.split_whitespace();
            match words.next() {
                Some("M3") => {
                    tool_ons += 1;
                    cutting_moves_in_stroke = 0;
                }
                Some("G1" | "G2" | "G3") => {
                    let has_feedrate = words.any(|w| w.starts_with('F'));
                    assert!(
                        has_feedrate == (cutting_moves_in_stroke == 0),
                        "feedrate should only be on the first cutting move of a stroke:\n{gcode}"
                    );
                    cutting_moves_in_stroke += 1;
                }
                _ => {}
            }
        }
        assert!(
            tool_ons == n_strokes,
            "expected one M3 per stroke:\n{gcode}"
        );
    }
}
