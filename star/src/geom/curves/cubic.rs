use std::ops::Range;

use smallvec::SmallVec;

use super::roots::solve_quadratic;
use crate::geom::{
    CROSS_ROUNDOFF_EPSILON, EPS_POW_2_3, PAIR_ROUNDOFF_EPSILON, SQRT_EPSILON,
    primitives::{Box2D, Point, Transform, Vector, diff_of_products, point},
    traits::{BoundingBox, ParamCurve, Transformable},
};

/// A 2D cubic Bézier curve segment
/// `B(t) = (1-t)³·from + 3t(1-t)²·ctrl1 + 3t²(1-t)·ctrl2 + t³·to`.
///
/// <https://en.wikipedia.org/wiki/B%C3%A9zier_curve>
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct CubicBezierSegment {
    pub from: Point,
    pub ctrl1: Point,
    pub ctrl2: Point,
    pub to: Point,
}

impl CubicBezierSegment {
    /// Conservative axis-aligned bounding box of the control polygon.
    pub const fn control_polygon_bounds(&self) -> Box2D {
        let min_x = self
            .from
            .x
            .min(self.ctrl1.x)
            .min(self.ctrl2.x)
            .min(self.to.x);
        let max_x = self
            .from
            .x
            .max(self.ctrl1.x)
            .max(self.ctrl2.x)
            .max(self.to.x);
        let min_y = self
            .from
            .y
            .min(self.ctrl1.y)
            .min(self.ctrl2.y)
            .min(self.to.y);
        let max_y = self
            .from
            .y
            .max(self.ctrl1.y)
            .max(self.ctrl2.y)
            .max(self.to.y);
        Box2D::new(point(min_x, min_y), point(max_x, max_y))
    }

    /// Scale-free Bernstein-basis edge cross products `(extent, Δ̂₀×Δ̂₁, Δ̂₀×Δ̂₂, Δ̂₁×Δ̂₂)`
    /// normalized by `extent = max(|Δ₀|, |Δ₁|, |Δ₂|)` so cross products never overflow/underflow
    /// across the full IEEE-754 exponent range, returning `None` for degenerate or collinear cubics
    /// whose cross products lie within `f64` input-quantization roundoff.
    #[inline]
    fn normalized_edge_cross_products(&self) -> Option<(f64, f64, f64, f64)> {
        let d0 = self.ctrl1 - self.from;
        let d1 = self.ctrl2 - self.ctrl1;
        let d2 = self.to - self.ctrl2;
        let extent = d0.length().max(d1.length()).max(d2.length());
        if extent == 0.0 || !extent.is_finite() {
            return None;
        }
        let inv_ext = 1.0 / extent;
        let (dn0, dn1, dn2) = if inv_ext.is_finite() {
            (d0 * inv_ext, d1 * inv_ext, d2 * inv_ext)
        } else {
            (d0 / extent, d1 / extent, d2 / extent)
        };
        let c0 = dn0.cross(dn1);
        let c1 = dn0.cross(dn2);
        let c2 = dn1.cross(dn2);
        let c_scale = c0.abs().max(c1.abs()).max(c2.abs());
        let coord_scale = self
            .from
            .max_abs()
            .max(self.ctrl1.max_abs())
            .max(self.ctrl2.max_abs())
            .max(self.to.max_abs());
        let rel_coord = (coord_scale / extent).max(1.0);
        if c_scale == 0.0 || !c_scale.is_finite() || c_scale <= CROSS_ROUNDOFF_EPSILON * rel_coord {
            return None;
        }
        Some((extent, c0, c1, c2))
    }

    /// Returns all inflection parameters `t` in `(0, 1)` in ascending order.
    ///
    /// <https://en.wikipedia.org/wiki/Inflection_point>
    #[must_use]
    pub fn inflections(&self) -> SmallVec<[f64; 2]> {
        // Symmetric Bernstein-form curvature numerator using normalized adjacent control edges:
        //   B'(t) × B''(t) ∝ (1-t)²·c0 + t(1-t)·c1 + t²·c2 = 0.
        // Substituting `u = t / (1 - t) ∈ (0, +∞)` yields `c2·u² + c1·u + c0 = 0` directly on
        // `(c2, c1, c0)` without power-basis expansion (`c0 + c2` would cancel when
        // `|c2| ≪ |c0|` near `t = 1`), preserving exact reversal symmetry `u ↔ 1/u`.
        let Some((_, c0, c1, c2)) = self.normalized_edge_cross_products() else {
            return SmallVec::new();
        };

        let mut roots: SmallVec<[f64; 2]> = solve_quadratic(c2, c1, c0)
            .into_iter()
            .filter(|&u| u > 0.0 && u.is_finite())
            .map(|u| {
                if u <= 1.0 {
                    u / (1.0 + u)
                } else {
                    1.0 - 1.0 / (1.0 + u)
                }
            })
            .filter(|&t| t > 0.0 && t < 1.0)
            .collect();
        if let [t0, t1] = roots.as_mut_slice()
            && *t0 > *t1
        {
            core::mem::swap(t0, t1);
        }
        roots.dedup();
        roots
    }

    /// Returns the unique self-intersection parameter pair `(t1, t2)` with `0.0 <= t1 < t2 <= 1.0`
    /// where `self.sample(t1) == self.sample(t2)`, or `None` if the cubic does not self-intersect
    /// (excluding trivial endpoint closure `(0.0, 1.0)` of a simple closed teardrop loop).
    ///
    /// Uses the closed-form Loop & Blinn (2005) / Wang (1981) invariant quadratic from the
    /// symmetric edge cross products `(c0, c1, c2)`, followed by 2D Levenberg–Marquardt polishing.
    #[must_use]
    pub fn self_intersection(&self) -> Option<(f64, f64)> {
        let (extent, c0, c1, c2) = self.normalized_edge_cross_products()?;
        let c_scale = c0.abs().max(c1.abs()).max(c2.abs());
        let inv_c = 1.0 / c_scale;
        if !inv_c.is_finite() {
            return None;
        }
        let u0 = c0 * inv_c;
        let u1 = c1 * inv_c;
        let u2 = c2 * inv_c;
        let u_d = (u0 + u2) - u1;
        if u_d.abs() <= CROSS_ROUNDOFF_EPSILON {
            return None;
        }

        // Factoring `(t2 - t1)` out of `B(t2) - B(t1) = 0` yields:
        //   t1 + t2 = (2*u0 - u1) / u_d,  (t2 - t1)² = 3 * (4*u0*u2 - u1²) / u_d².
        // Strictly positive discriminant corresponds to a loop (vs. serpentine or cusp).
        let disc_num = diff_of_products(4.0 * u0, u2, u1, u1);
        if disc_num <= 0.0 || !disc_num.is_finite() {
            return None;
        }

        let mid = (2.0 * u0 - u1) / (2.0 * u_d);
        let half_diff = (3.0 * disc_num).sqrt() / (2.0 * u_d.abs());
        let t1 = mid - half_diff;
        let t2 = mid + half_diff;
        if !t1.is_finite() || !t2.is_finite() || t1 < -SQRT_EPSILON || t2 > 1.0 + SQRT_EPSILON {
            return None;
        }

        let t1 = t1.clamp(0.0, 1.0);
        let t2 = t2.clamp(0.0, 1.0);
        // Reject cusps (`t1 ≈ t2`) and simple closed teardrop endpoint closure `(0.0, 1.0)`.
        if t2 - t1 <= SQRT_EPSILON || (t1 <= SQRT_EPSILON && t2 >= 1.0 - SQRT_EPSILON) {
            return None;
        }

        // With Kahan 2-FMA `edge_cross_products` and `diff_of_products(4·u0, u2, u1, u1)` plus
        // the `[0, 1]²` algebraic bound `|u_d| >= 12/13`, the closed-form Loop–Blinn roots are
        // already within `PAIR_ROUNDOFF_EPSILON · local_scale`; verify against the local Bernstein
        // evaluation scale so a faraway control point cannot inflate tolerance near the origin.
        let eval_scale = |t: f64| -> f64 {
            let s = 1.0 - t;
            (s * s * s) * self.from.max_abs()
                + (3.0 * s * s * t) * self.ctrl1.max_abs()
                + (3.0 * s * t * t) * self.ctrl2.max_abs()
                + (t * t * t) * self.to.max_abs()
        };
        let local_scale = eval_scale(t1).max(eval_scale(t2));
        let param_quant =
            f64::EPSILON * (t1 * self.derivative(t1).length() + t2 * self.derivative(t2).length());
        let residual_tol = (EPS_POW_2_3 * extent)
            .max(PAIR_ROUNDOFF_EPSILON * local_scale)
            .max(param_quant);
        if (self.sample(t1) - self.sample(t2)).length() <= residual_tol {
            Some((t1, t2))
        } else {
            None
        }
    }
}

impl ParamCurve for CubicBezierSegment {
    #[inline]
    fn start(&self) -> Point {
        self.from
    }

    #[inline]
    fn end(&self) -> Point {
        self.to
    }

    fn sample(&self, t: f64) -> Point {
        // De Casteljau via P0811 monotonic `lerp`: guarantees exact endpoint interpolation
        // and convex-hull containment even far from the origin.
        let a0 = self.from.lerp(self.ctrl1, t);
        let a1 = self.ctrl1.lerp(self.ctrl2, t);
        let a2 = self.ctrl2.lerp(self.to, t);
        a0.lerp(a1, t).lerp(a1.lerp(a2, t), t)
    }

    fn derivative(&self, t: f64) -> Vector {
        let d0 = self.ctrl1 - self.from;
        let d1 = self.ctrl2 - self.ctrl1;
        let d2 = self.to - self.ctrl2;
        d0.lerp(d1, t).lerp(d1.lerp(d2, t), t) * 3.0
    }

    /// Splits the curve at parameter `t` using de Casteljau's algorithm.
    ///
    /// <https://en.wikipedia.org/wiki/De_Casteljau%27s_algorithm>
    fn split(&self, t: f64) -> (Self, Self) {
        let ctrl1a = self.from.lerp(self.ctrl1, t);
        let ctrl2a = self.ctrl1.lerp(self.ctrl2, t);
        let ctrl1aa = ctrl1a.lerp(ctrl2a, t);
        let ctrl3a = self.ctrl2.lerp(self.to, t);
        let ctrl2aa = ctrl2a.lerp(ctrl3a, t);
        let mid = ctrl1aa.lerp(ctrl2aa, t);

        (
            Self {
                from: self.from,
                ctrl1: ctrl1a,
                ctrl2: ctrl1aa,
                to: mid,
            },
            Self {
                from: mid,
                ctrl1: ctrl2aa,
                ctrl2: ctrl3a,
                to: self.to,
            },
        )
    }

    fn split_range(&self, t_range: Range<f64>) -> Self {
        // Exact cubic blossom evaluation `b(t0,t0,t0), b(t0,t0,t1), b(t0,t1,t1), b(t1,t1,t1)`:
        // pure convex combinations (no division, preserves convex-hull containment on tiny spans).
        let t0 = t_range.start;
        let t1 = t_range.end;

        let a0 = self.from.lerp(self.ctrl1, t0);
        let a1 = self.ctrl1.lerp(self.ctrl2, t0);
        let a2 = self.ctrl2.lerp(self.to, t0);
        let b0 = a0.lerp(a1, t0);
        let b1 = a1.lerp(a2, t0);

        let c0 = self.from.lerp(self.ctrl1, t1);
        let c1 = self.ctrl1.lerp(self.ctrl2, t1);
        let c2 = self.ctrl2.lerp(self.to, t1);
        let d0 = c0.lerp(c1, t1);
        let d1 = c1.lerp(c2, t1);

        Self {
            from: b0.lerp(b1, t0),
            ctrl1: b0.lerp(b1, t1),
            ctrl2: d0.lerp(d1, t0),
            to: d0.lerp(d1, t1),
        }
    }

    #[inline]
    fn reversed(&self) -> Self {
        Self {
            from: self.to,
            ctrl1: self.ctrl2,
            ctrl2: self.ctrl1,
            to: self.from,
        }
    }
}

impl BoundingBox for CubicBezierSegment {
    /// Exact axis-aligned bounding box of the cubic Bézier curve.
    fn bounding_box(&self) -> Box2D {
        let mut min_x = self.from.x.min(self.to.x);
        let mut max_x = self.from.x.max(self.to.x);
        let mut min_y = self.from.y.min(self.to.y);
        let mut max_y = self.from.y.max(self.to.y);

        // Derivative in one coordinate (divided by 3), written in adjacent differences
        // so large common translation offsets cancel before multiplying:
        //   d0 = p1 - p0, d1 = p2 - p1, d2 = p3 - p2
        //   ((d2 - d1) - (d1 - d0))·t² + 2(d1 - d0)·t + d0 = 0
        let d0x = self.ctrl1.x - self.from.x;
        let d1x = self.ctrl2.x - self.ctrl1.x;
        let d2x = self.to.x - self.ctrl2.x;
        let ax = (d2x - d1x) - (d1x - d0x);
        let bx = 2.0 * (d1x - d0x);
        for t in solve_quadratic(ax, bx, d0x) {
            if t > 0.0 && t < 1.0 {
                let x = self.sample(t).x;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
            }
        }

        let d0y = self.ctrl1.y - self.from.y;
        let d1y = self.ctrl2.y - self.ctrl1.y;
        let d2y = self.to.y - self.ctrl2.y;
        let ay = (d2y - d1y) - (d1y - d0y);
        let by = 2.0 * (d1y - d0y);
        for t in solve_quadratic(ay, by, d0y) {
            if t > 0.0 && t < 1.0 {
                let y = self.sample(t).y;
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }

        Box2D::new(point(min_x, min_y), point(max_x, max_y))
    }

    #[inline]
    fn fast_bounding_box(&self) -> Box2D {
        self.control_polygon_bounds()
    }
}

impl Transformable for CubicBezierSegment {
    fn transformed(&self, transform: &Transform) -> Self {
        Self {
            from: transform.transform_point(self.from),
            ctrl1: transform.transform_point(self.ctrl1),
            ctrl2: transform.transform_point(self.ctrl2),
            to: transform.transform_point(self.to),
        }
    }
}
