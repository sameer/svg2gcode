//! Signed area under 2D curve primitives via Green's theorem.
//!
//! <https://en.wikipedia.org/wiki/Green%27s_theorem#Area_calculation>

use super::{Arc, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc};
use crate::geom::{
    primitives::{Point, Scalar, Vector},
    traits::ParamCurve,
};

/// Safe coordinate-magnitude band `[2^-470, 2^470]` within which quadratic cross-product area
/// terms (`O(10 · c²)`) neither overflow `f64::MAX` nor lose precision in subnormals.
const AREA_SAFE_MIN: f64 = f64::from_bits((1023 - 470) << 52);
const AREA_SAFE_MAX: f64 = f64::from_bits((1023 + 470) << 52);

/// Evaluates a degree-2 homogeneous signed-area formula with zero-ULP power-of-two coordinate
/// rescaling whenever `max_c` falls outside `[2^-470, 2^470]` (preventing intermediate `∞ - ∞`
/// `NaN` in `diff_of_products` near `f64::MAX` and subnormal precision loss near `2^-511`).
#[inline]
fn scaled_area(max_c: f64, compute: impl FnOnce(i32) -> f64) -> f64 {
    if max_c == 0.0 || !max_c.is_finite() || (AREA_SAFE_MIN..=AREA_SAFE_MAX).contains(&max_c) {
        compute(0)
    } else {
        let exp = max_c.pow2_exp();
        compute(-exp).scale_pow2(2 * exp)
    }
}

#[inline]
fn scale_vec_pow2(v: Vector, exp: i32) -> Vector {
    if exp == 0 {
        v
    } else {
        Vector::new(v.x.scale_pow2(exp), v.y.scale_pow2(exp))
    }
}

/// Computes the signed area contribution of a directed 2D curve segment under Green's theorem
/// (`½ ∫ (x dy − y dx)`), generalizing the shoelace formula to curved segments.
/// Summing over a closed counter-clockwise loop yields positive area; clockwise yields negative.
///
/// <https://en.wikipedia.org/wiki/Green%27s_theorem#Area_calculation>
/// <https://en.wikipedia.org/wiki/Shoelace_formula>
pub trait SignedArea {
    /// Returns `½ ∫ ((x − ox) dy − (y − oy) dx)` along this directed curve segment relative to
    /// `origin = (ox, oy)`. Shifting a closed loop by one of its vertices avoids catastrophic
    /// shoelace cancellation when the loop is far from `(0, 0)`.
    #[must_use]
    fn signed_area_relative_to(&self, origin: Point) -> f64;

    /// Returns `½ ∫ (x dy − y dx)` along this directed curve segment relative to `(0, 0)`.
    #[must_use]
    fn signed_area(&self) -> f64 {
        self.signed_area_relative_to(Point::zero())
    }
}

impl SignedArea for LineSegment {
    #[inline]
    fn signed_area_relative_to(&self, origin: Point) -> f64 {
        let a = self.from - origin;
        let b = self.to - origin;
        let max_c = a.max_abs().max(b.max_abs());
        scaled_area(max_c, |shift| {
            0.5 * scale_vec_pow2(a, shift).cross(scale_vec_pow2(b, shift))
        })
    }
}

/// Evaluates `θ − sin(θ)` accurately across the entire real line without small-angle
/// catastrophic cancellation (odd 9-term Horner Taylor polynomial on `|θ| ≤ 1`, max relative
/// error `< 1.4 ε`, bit-exact odd symmetry).
#[inline]
fn theta_minus_sin(theta: f64) -> f64 {
    if theta.abs() <= 1.0 {
        let t2 = theta * theta;
        let c = (1.0 / 121_645_100_408_832_000.0_f64)
            .mul_add(t2, -1.0 / 355_687_428_096_000.0)
            .mul_add(t2, 1.0 / 1_307_674_368_000.0)
            .mul_add(t2, -1.0 / 6_227_020_800.0)
            .mul_add(t2, 1.0 / 39_916_800.0)
            .mul_add(t2, -1.0 / 362_880.0)
            .mul_add(t2, 1.0 / 5_040.0)
            .mul_add(t2, -1.0 / 120.0)
            .mul_add(t2, 1.0 / 6.0);
        (theta * t2) * c
    } else {
        theta - theta.sin()
    }
}

impl SignedArea for QuadraticBezierSegment {
    fn signed_area_relative_to(&self, origin: Point) -> f64 {
        // Decompose into chord triangle `½ (P0 − O) × (P2 − O)` plus translation-invariant
        // quadratic bulge `(1/3) (P1 − P0) × (P2 − P1)` to avoid cancellation when far from `origin`.
        let p0 = self.from - origin;
        let p2 = self.to - origin;
        let d0 = self.ctrl - self.from;
        let d1 = self.to - self.ctrl;
        let max_c = p0
            .max_abs()
            .max(p2.max_abs())
            .max(d0.max_abs())
            .max(d1.max_abs());
        scaled_area(max_c, |shift| {
            let chord = 0.5 * scale_vec_pow2(p0, shift).cross(scale_vec_pow2(p2, shift));
            let bulge = scale_vec_pow2(d0, shift).cross(scale_vec_pow2(d1, shift)) / 3.0;
            chord + bulge
        })
    }
}

impl SignedArea for CubicBezierSegment {
    fn signed_area_relative_to(&self, origin: Point) -> f64 {
        // Decompose into chord triangle `½ (P0 − O) × (P3 − O)` plus translation-invariant
        // cubic bulge `(3/20)(2(d0 × d1 + d1 × d2) + 3(d0 × d2))` (antisymmetric under reversal).
        let p0 = self.from - origin;
        let p3 = self.to - origin;
        let d0 = self.ctrl1 - self.from;
        let d1 = self.ctrl2 - self.ctrl1;
        let d2 = self.to - self.ctrl2;
        let max_c = p0
            .max_abs()
            .max(p3.max_abs())
            .max(d0.max_abs())
            .max(d1.max_abs())
            .max(d2.max_abs());
        scaled_area(max_c, |shift| {
            let chord = 0.5 * scale_vec_pow2(p0, shift).cross(scale_vec_pow2(p3, shift));
            let d0 = scale_vec_pow2(d0, shift);
            let d1 = scale_vec_pow2(d1, shift);
            let d2 = scale_vec_pow2(d2, shift);
            chord + (3.0 / 20.0) * (2.0 * (d0.cross(d1) + d1.cross(d2)) + 3.0 * d0.cross(d2))
        })
    }
}

impl SignedArea for Arc {
    fn signed_area_relative_to(&self, origin: Point) -> f64 {
        // Exact chord triangle + translation-invariant elliptical cap `½ rx ry (Δθ − sin Δθ)`,
        // avoiding catastrophic cancellation between sector and center triangles on small sweeps.
        let a = self.start() - origin;
        let b = self.end() - origin;
        let max_c = a.max_abs().max(b.max_abs()).max(self.radii.max_abs());
        let cap_factor = theta_minus_sin(self.sweep_angle.radians);
        scaled_area(max_c, |shift| {
            let chord = 0.5 * scale_vec_pow2(a, shift).cross(scale_vec_pow2(b, shift));
            let rx = self.radii.x.scale_pow2(shift);
            let ry = self.radii.y.scale_pow2(shift);
            chord + 0.5 * rx * ry * cap_factor
        })
    }
}

impl SignedArea for SvgArc {
    fn signed_area_relative_to(&self, origin: Point) -> f64 {
        if let Some(exact) = self.to_curved_double_double_arc() {
            let a = self.from - origin;
            let b = self.to - origin;
            let rx = exact.radii.x.to_f64();
            let ry = exact.radii.y.to_f64();
            let sweep = exact.sweep_angle.to_f64();
            let max_c = a.max_abs().max(b.max_abs()).max(rx.abs()).max(ry.abs());
            let cap_factor = theta_minus_sin(sweep);
            scaled_area(max_c, |shift| {
                let chord = 0.5 * scale_vec_pow2(a, shift).cross(scale_vec_pow2(b, shift));
                chord + 0.5 * rx.scale_pow2(shift) * ry.scale_pow2(shift) * cap_factor
            })
        } else {
            self.baseline().signed_area_relative_to(origin)
        }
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
        fn area_relative_to(&self, origin: Point) -> f64 {
            match self {
                Self::Line(s) => s.signed_area_relative_to(origin),
                Self::Quad(s) => s.signed_area_relative_to(origin),
                Self::Cubic(s) => s.signed_area_relative_to(origin),
                Self::Arc(s) => s.signed_area_relative_to(origin),
            }
        }

        fn area(&self) -> f64 {
            self.area_relative_to(Point::zero())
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
                Self::Arc(s) => s.sample(t),
            }
        }
    }

    #[hegel::test]
    fn signed_area_affine_covariance_reversal_and_shoelace(tc: TestCase) {
        let count = tc.draw(gs::integers::<usize>().min_value(2).max_value(5));
        let vertices: Vec<Point> = (0..count).map(|_| tc.draw(point_in(BOUNDS))).collect();

        let segs: Vec<LoopSeg> = vertices
            .iter()
            .zip(vertices.iter().cycle().skip(1))
            .map(|(&from, &to)| {
                let chord = (to - from).length();
                let kind = if chord < 1e-2 {
                    0
                } else {
                    tc.draw(gs::integers::<u8>().min_value(0).max_value(3))
                };
                match kind {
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
                }
            })
            .collect();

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
        const SAMPLES_PER_SEG: u32 = 256;
        let mut poly_area = 0.0;
        let mut bbox_min = segs.first().expect("closed loop is non-empty").sample(0.0);
        let mut bbox_max = bbox_min;
        for seg in &segs {
            let mut prev = seg.sample(0.0);
            for k in 1..=SAMPLES_PER_SEG {
                let next = seg.sample(f64::from(k) / f64::from(SAMPLES_PER_SEG));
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

        // 4. Origin-shifted signed area avoids catastrophic shoelace cancellation far from (0, 0).
        let big_shift = crate::geom::primitives::Transform::translation(1e7, -1e7);
        let shifted_segs: Vec<LoopSeg> = segs.iter().map(|s| s.transformed(&big_shift)).collect();
        let shifted_origin = shifted_segs
            .first()
            .expect("closed loop is non-empty")
            .sample(0.0);
        let shifted_area: f64 = shifted_segs
            .iter()
            .map(|s| s.area_relative_to(shifted_origin))
            .sum();
        assert!(
            (shifted_area - area).abs() <= 1e-4 * bbox_area.max(scale),
            "far-origin relative signed area mismatch: shifted={shifted_area}, orig={area}"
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

        // Full-turn `±2π` ellipse exact area: `±π · rx · ry` (independent of center & rotation).
        let sign = if tc.draw(gs::booleans()) { 1.0 } else { -1.0 };
        let full = crate::geom::curves::Arc {
            sweep_angle: Angle::radians(sign * core::f64::consts::TAU),
            ..arc
        };
        let expected_full = sign * core::f64::consts::PI * full.radii.x * full.radii.y;
        let full_area = full.signed_area();
        assert!(
            (full_area - expected_full).abs() <= 1e-10 * expected_full.abs().max(1.0),
            "full-turn Arc signed_area mismatch: got={full_area}, expected={expected_full}"
        );

        // Straight-line `SvgArc` signed area equals its baseline segment's signed area.
        let straight = tc.draw(crate::geom::test_generators::straight_line_svg_arc(BOUNDS));
        let origin = tc.draw(point_in(BOUNDS));
        assert!(
            (straight.signed_area_relative_to(origin)
                - straight.baseline().signed_area_relative_to(origin))
            .abs()
                <= 1e-12
        );

        // Large-radius small-sweep arc cap accuracy: closing an arc with its chord must retain
        // full relative accuracy (`½ rx ry (θ − sin θ) ≈ (1/12) rx ry θ³`) without sector/chord
        // cancellation even when `|sweep| ∈ [1e-7, 1e-3]` and `R ∈ [1e3, 1e6]`.
        let big_r = 10.0_f64.powf(tc.draw(coord(3.0, 6.0)));
        let small_sweep = sign * 10.0_f64.powf(tc.draw(coord(-7.0, -3.0)));
        let flat_arc = crate::geom::curves::Arc {
            center: tc.draw(point_in(BOUNDS)),
            radii: vector(big_r, big_r * tc.draw(coord(0.5, 2.0))),
            start_angle: Angle::radians(tc.draw(coord(0.0, core::f64::consts::TAU))),
            sweep_angle: Angle::radians(small_sweep),
            x_rotation: Angle::radians(tc.draw(coord(0.0, core::f64::consts::TAU))),
        };
        let cap_origin = flat_arc.start();
        let cap_area = flat_arc.signed_area_relative_to(cap_origin);
        let expected_cap = 0.5
            * flat_arc.radii.x
            * flat_arc.radii.y
            * (small_sweep.powi(3) / 6.0)
            * (1.0 - small_sweep * small_sweep / 20.0);
        assert!(
            (cap_area - expected_cap).abs() <= 1e-11 * expected_cap.abs(),
            "small-sweep cap cancellation (R={big_r:e}, sweep={small_sweep:e}): got={cap_area:e}, expected={expected_cap:e}"
        );
    }
}
