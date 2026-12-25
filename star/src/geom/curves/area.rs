//! Signed area under 2D curve primitives via Green's theorem.
//!
//! <https://en.wikipedia.org/wiki/Green%27s_theorem#Area_calculation>

use super::{Arc, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc};
use crate::geom::primitives::Point;

/// Computes the signed area contribution of a directed 2D curve segment under Green's theorem
/// (`½ ∫ (x dy − y dx)`), generalizing the shoelace formula to curved segments.
/// Summing over a closed counter-clockwise loop yields positive area; clockwise yields negative.
///
/// <https://en.wikipedia.org/wiki/Green%27s_theorem#Area_calculation>
/// <https://en.wikipedia.org/wiki/Shoelace_formula>
pub trait SignedArea {
    /// Returns `½ ∫ (x dy − y dx)` along this directed curve segment.
    #[must_use]
    fn signed_area(&self) -> f64;
}

#[inline]
fn point_cross(a: Point, b: Point) -> f64 {
    a.to_vector().cross(b.to_vector())
}

impl SignedArea for LineSegment {
    #[inline]
    fn signed_area(&self) -> f64 {
        0.5 * point_cross(self.from, self.to)
    }
}

impl SignedArea for QuadraticBezierSegment {
    fn signed_area(&self) -> f64 {
        0.5 * ((2.0 / 3.0) * point_cross(self.from, self.ctrl)
            + (1.0 / 3.0) * point_cross(self.from, self.to)
            + (2.0 / 3.0) * point_cross(self.ctrl, self.to))
    }
}

impl SignedArea for CubicBezierSegment {
    fn signed_area(&self) -> f64 {
        0.5 * (6.0 * point_cross(self.from, self.ctrl1)
            + 3.0 * point_cross(self.from, self.ctrl2)
            + point_cross(self.from, self.to)
            + 3.0 * point_cross(self.ctrl1, self.ctrl2)
            + 3.0 * point_cross(self.ctrl1, self.to)
            + 6.0 * point_cross(self.ctrl2, self.to))
            / 10.0
    }
}

impl SignedArea for Arc {
    fn signed_area(&self) -> f64 {
        f64::midpoint(
            self.radii.x * self.radii.y * self.sweep_angle.radians,
            self.center.to_vector().cross(self.to() - self.from()),
        )
    }
}

impl SignedArea for SvgArc {
    fn signed_area(&self) -> f64 {
        let arc = self.to_arc();
        f64::midpoint(
            arc.radii.x * arc.radii.y * arc.sweep_angle.radians,
            arc.center.to_vector().cross(self.to - self.from),
        )
    }
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};

    use super::{CubicBezierSegment, LineSegment, QuadraticBezierSegment, SignedArea, SvgArc};
    use crate::geom::{
        curves::ArcFlags,
        primitives::{Angle, Box2D, Point, Transform, vector},
        test_generators::{affine_transform, coord, point_in},
        traits::{ParamCurve, Transformable},
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-50.0, -50.0), Point::new(50.0, 50.0));

    #[derive(Clone, Copy, Debug)]
    enum LoopSeg {
        Line(LineSegment),
        Quad(QuadraticBezierSegment),
        Cubic(CubicBezierSegment),
        Arc(SvgArc),
    }

    impl LoopSeg {
        fn area(&self) -> f64 {
            match self {
                Self::Line(s) => s.signed_area(),
                Self::Quad(s) => s.signed_area(),
                Self::Cubic(s) => s.signed_area(),
                Self::Arc(s) => s.signed_area(),
            }
        }

        fn transformed(&self, t: &Transform) -> Self {
            match self {
                Self::Line(s) => Self::Line(s.transformed(t)),
                Self::Quad(s) => Self::Quad(s.transformed(t)),
                Self::Cubic(s) => Self::Cubic(s.transformed(t)),
                Self::Arc(s) => Self::Arc(s.transformed(t)),
            }
        }

        fn reversed(&self) -> Self {
            match self {
                Self::Line(s) => Self::Line(s.reversed()),
                Self::Quad(s) => Self::Quad(s.reversed()),
                Self::Cubic(s) => Self::Cubic(s.reversed()),
                Self::Arc(s) => Self::Arc(s.reversed()),
            }
        }

        fn sample(&self, t: f64) -> Point {
            match self {
                Self::Line(s) => s.sample(t),
                Self::Quad(s) => s.sample(t),
                Self::Cubic(s) => s.sample(t),
                Self::Arc(s) => s.to_arc().sample(t),
            }
        }
    }

    #[hegel::test]
    fn signed_area_affine_covariance_reversal_and_shoelace(tc: TestCase) {
        let count = tc.draw(gs::integers::<usize>().min_value(2).max_value(5));
        let mut vertices = Vec::with_capacity(count);
        for _ in 0..count {
            vertices.push(tc.draw(point_in(BOUNDS)));
        }

        let mut segs = Vec::with_capacity(count);
        for (&from, &to) in vertices.iter().zip(vertices.iter().cycle().skip(1)) {
            let chord = (to - from).length();
            let kind = if chord < 1e-2 {
                0
            } else {
                tc.draw(gs::integers::<u8>().min_value(0).max_value(3))
            };
            let seg = match kind {
                0 => LoopSeg::Line(LineSegment { from, to }),
                1 => LoopSeg::Quad(QuadraticBezierSegment {
                    from,
                    ctrl: tc.draw(point_in(BOUNDS)),
                    to,
                }),
                2 => LoopSeg::Cubic(CubicBezierSegment {
                    from,
                    ctrl1: tc.draw(point_in(BOUNDS)),
                    ctrl2: tc.draw(point_in(BOUNDS)),
                    to,
                }),
                _ => LoopSeg::Arc(SvgArc {
                    from,
                    to,
                    radii: vector(
                        tc.draw(coord(chord * 0.6, chord * 2.0 + 10.0)),
                        tc.draw(coord(chord * 0.6, chord * 2.0 + 10.0)),
                    ),
                    x_rotation: Angle::radians(tc.draw(coord(0.0, core::f64::consts::TAU))),
                    flags: ArcFlags {
                        large_arc: tc.draw(gs::booleans()),
                        sweep: tc.draw(gs::booleans()),
                    },
                }),
            };
            segs.push(seg);
        }

        let area: f64 = segs.iter().map(LoopSeg::area).sum();

        // 1. Reversal negates signed area.
        let rev_area: f64 = segs.iter().rev().map(|s| s.reversed().area()).sum();
        let scale = area.abs().max(1.0);
        assert!(
            (area + rev_area).abs() <= 1e-8 * scale,
            "reversal mismatch: area={area}, rev_area={rev_area}"
        );

        // 2. General affine covariance (including translation, shear, mirror): area(T(loop)) == det(T) * area(loop).
        let t = tc.draw(affine_transform(3.0, 100.0));
        let transformed_area: f64 = segs.iter().map(|s| s.transformed(&t).area()).sum();
        let expected_area = t.determinant() * area;
        let t_scale = expected_area.abs().max(area.abs()).max(1.0);
        assert!(
            (transformed_area - expected_area).abs() <= 1e-6 * t_scale,
            "affine covariance mismatch: got={transformed_area}, expected={expected_area}, det={}",
            t.determinant()
        );

        // 3. Convergence to dense polygon shoelace area.
        const SAMPLES_PER_SEG: usize = 256;
        let mut poly_area = 0.0;
        let mut bbox_min = segs.first().map_or(Point::zero(), |s| s.sample(0.0));
        let mut bbox_max = bbox_min;
        for seg in &segs {
            let mut prev = seg.sample(0.0);
            for k in 1..=SAMPLES_PER_SEG {
                let next = seg.sample(k as f64 / SAMPLES_PER_SEG as f64);
                poly_area += 0.5 * prev.to_vector().cross(next.to_vector());
                bbox_min = bbox_min.min(next);
                bbox_max = bbox_max.max(next);
                prev = next;
            }
        }
        let bbox_area = (bbox_max.x - bbox_min.x) * (bbox_max.y - bbox_min.y);
        let shoelace_tol = 1e-3 * bbox_area.max(scale) + 1e-2;
        assert!(
            (area - poly_area).abs() <= shoelace_tol,
            "shoelace mismatch: exact={area}, poly={poly_area}, tol={shoelace_tol}"
        );
    }

    #[hegel::test]
    fn signed_area_is_additive_under_split(tc: TestCase) {
        use crate::geom::{
            flatten::Flatten,
            test_generators::{cubic_bezier, line_segment, quadratic_bezier, svg_arc},
        };

        let s = tc.draw(coord(0.05, 0.95));

        fn check_split(curve: &(impl ParamCurve + SignedArea), s: f64) {
            let (left, right) = curve.split(s);
            let total = curve.signed_area();
            let sum = left.signed_area() + right.signed_area();
            let scale = total
                .abs()
                .max(left.signed_area().abs())
                .max(right.signed_area().abs())
                .max(1.0);
            assert!(
                (total - sum).abs() <= 1e-8 * scale,
                "split area not additive at s={s}: total={total}, sum={sum}"
            );
        }

        // Cross-oracle: closing any curved segment with its chord and flattening it within `tol`
        // must match Green's theorem `signed_area` within the exact swept-area bound `perimeter * tol`.
        fn check_flatten_shoelace(curve: &(impl ParamCurve + SignedArea + Flatten)) {
            let tol = 1e-3;
            let start = curve.sample(0.0);
            let end = curve.sample(1.0);
            let closing = LineSegment {
                from: end,
                to: start,
            };
            let exact = curve.signed_area() + closing.signed_area();

            let pts = curve.flattened(tol);
            let mut prev = start;
            let mut poly_area = 0.0;
            let mut perimeter = 0.0;
            for next in pts {
                poly_area += 0.5 * (prev.x * next.y - next.x * prev.y);
                perimeter += (next - prev).length();
                prev = next;
            }
            poly_area += 0.5 * (prev.x * start.y - start.x * prev.y);

            let bound = perimeter * tol + 1e-6 * exact.abs().max(1.0);
            assert!(
                (exact - poly_area).abs() <= bound,
                "curved signed_area {exact} disagreed with flattened shoelace {poly_area} (bound={bound})"
            );
        }

        let line = tc.draw(line_segment(BOUNDS));
        let quad = tc.draw(quadratic_bezier(BOUNDS));
        let cubic = tc.draw(cubic_bezier(BOUNDS));
        let arc = tc.draw(svg_arc(BOUNDS)).to_arc();

        check_split(&line, s);
        check_split(&quad, s);
        check_split(&cubic, s);
        check_split(&arc, s);

        check_flatten_shoelace(&quad);
        check_flatten_shoelace(&cubic);
        check_flatten_shoelace(&arc);
    }
}
