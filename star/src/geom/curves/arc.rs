use std::{
    f64::consts::{PI, TAU},
    ops::Range,
};

use crate::geom::{
    primitives::{
        Angle, Box2D, Point, Transform, Vector, diff_of_products, point, sum_of_products, vector,
    },
    traits::{BoundingBox, ParamCurve, Transformable},
};

/// Relative semi-axis equality threshold for circular arcs and Blinn 2×2 SVD circle snapping:
/// worst-case `|s1 - s2| / s1` (`<= 14·ε`) for a rotated/scaled circle under 2-FMA matrix
/// assembly and `hypot`-based SVD.
const CIRCLE_SNAP_REL_TOL: f64 = 14.0 * f64::EPSILON;

/// Flags distinguishing the four possible elliptical arcs between two endpoints.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ArcFlags {
    /// If `true`, selects the arc spanning `≥ π` radians; otherwise `< π` radians.
    pub large_arc: bool,
    /// If `true`, sweeps in the positive-angle direction; otherwise negative-angle.
    pub sweep: bool,
}

/// Center-parameterized 2D elliptical arc.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Arc {
    /// Center of the supporting ellipse.
    pub center: Point,
    /// Semi-axis radii `(rx, ry)` along the rotated local axes.
    pub radii: Vector,
    /// Starting parametric angle on the unrotated ellipse.
    pub start_angle: Angle,
    /// Signed angular sweep from `start_angle` (positive for CCW, negative for CW).
    pub sweep_angle: Angle,
    /// Rotation of the ellipse's local X axis relative to the world X axis.
    pub x_rotation: Angle,
}

/// Endpoint-parameterized 2D elliptical arc following the SVG path specification.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SvgArc {
    /// Start endpoint (`t = 0`).
    pub from: Point,
    /// End endpoint (`t = 1`).
    pub to: Point,
    /// Semi-axis radii `(rx, ry)` (scaled up automatically if too small to span `from..to`).
    pub radii: Vector,
    /// Rotation of the ellipse's local X axis relative to the world X axis.
    pub x_rotation: Angle,
    /// Large-arc and sweep-direction flags selecting one of the four candidate arcs.
    pub flags: ArcFlags,
}

impl Arc {
    pub fn from(&self) -> Point {
        self.sample(0.0)
    }

    pub fn to(&self) -> Point {
        self.sample(1.0)
    }

    fn sample_at_angle(&self, angle: f64) -> Point {
        let (sin_a, cos_a) = angle.sin_cos();
        let (sin_phi, cos_phi) = self.x_rotation.sin_cos();
        let rx_cos = self.radii.x * cos_a;
        let ry_sin = self.radii.y * sin_a;
        self.center
            + vector(
                diff_of_products(cos_phi, rx_cos, sin_phi, ry_sin),
                sum_of_products(sin_phi, rx_cos, cos_phi, ry_sin),
            )
    }

    /// Evaluates the tangent vector `dP/dθ` (along increasing angle) at parameter `t` in `[0, 1]`.
    pub fn sample_tangent(&self, t: f64) -> Vector {
        let angle = self.start_angle.radians + self.sweep_angle.radians * t;
        let (sin_a, cos_a) = angle.sin_cos();
        let (sin_phi, cos_phi) = self.x_rotation.sin_cos();
        let dx = -self.radii.x * sin_a;
        let dy = self.radii.y * cos_a;
        vector(
            diff_of_products(cos_phi, dx, sin_phi, dy),
            sum_of_products(sin_phi, dx, cos_phi, dy),
        )
    }

    /// Converts this center-parameterized arc back to SVG endpoint parameterization.
    #[must_use]
    pub fn to_svg_arc(&self) -> SvgArc {
        let from = self.from();
        let to = self.to();
        // Opposite-sign radii reflect the ellipse, reversing the geometric sweep orientation
        // relative to `sweep_angle.radians`.
        let reflected = (self.radii.x < 0.0) != (self.radii.y < 0.0);
        let flags = ArcFlags {
            large_arc: self.sweep_angle.radians.abs() >= PI,
            sweep: (self.sweep_angle.radians >= 0.0) ^ reflected,
        };
        SvgArc {
            from,
            to,
            radii: self.radii,
            x_rotation: self.x_rotation,
            flags,
        }
    }

    /// Returns whether this arc has circular (equal) radii within floating-point roundoff.
    #[must_use]
    pub const fn is_circular(&self) -> bool {
        let rx = self.radii.x.abs();
        let ry = self.radii.y.abs();
        (rx - ry).abs() <= CIRCLE_SNAP_REL_TOL * rx
    }
}

impl ParamCurve for Arc {
    fn sample(&self, t: f64) -> Point {
        let angle = self.start_angle.radians + self.sweep_angle.radians * t;
        self.sample_at_angle(angle)
    }

    fn derivative(&self, t: f64) -> Vector {
        self.sample_tangent(t) * self.sweep_angle.radians
    }

    fn split(&self, t: f64) -> (Self, Self) {
        let sweep1 = self.sweep_angle * t;
        let sweep2 = self.sweep_angle - sweep1;
        (
            Self {
                center: self.center,
                radii: self.radii,
                start_angle: self.start_angle,
                sweep_angle: sweep1,
                x_rotation: self.x_rotation,
            },
            Self {
                center: self.center,
                radii: self.radii,
                start_angle: self.start_angle + sweep1,
                sweep_angle: sweep2,
                x_rotation: self.x_rotation,
            },
        )
    }

    fn split_range(&self, t_range: Range<f64>) -> Self {
        Self {
            center: self.center,
            radii: self.radii,
            start_angle: self.start_angle + self.sweep_angle * t_range.start,
            sweep_angle: self.sweep_angle * (t_range.end - t_range.start),
            x_rotation: self.x_rotation,
        }
    }

    fn reversed(&self) -> Self {
        Self {
            center: self.center,
            radii: self.radii,
            start_angle: self.start_angle + self.sweep_angle,
            sweep_angle: -self.sweep_angle,
            x_rotation: self.x_rotation,
        }
    }
}

impl BoundingBox for Arc {
    /// Exact axis-aligned bounding box of the elliptical arc.
    fn bounding_box(&self) -> Box2D {
        let p0 = self.from();
        let p1 = self.to();
        let mut min_x = p0.x.min(p1.x);
        let mut max_x = p0.x.max(p1.x);
        let mut min_y = p0.y.min(p1.y);
        let mut max_y = p0.y.max(p1.y);

        // Extrema of x(θ) = cx + rx cos(φ) cos(θ) - ry sin(φ) sin(θ):
        //   dx/dθ = -rx cos(φ) sin(θ) - ry sin(φ) cos(θ) = 0
        //   tan(θ) = -(ry sin(φ)) / (rx cos(φ))
        // Extrema of y(θ) = cy + rx sin(φ) cos(θ) + ry cos(φ) sin(θ):
        //   dy/dθ = -rx sin(φ) sin(θ) + ry cos(φ) cos(θ) = 0
        //   tan(θ) = (ry cos(φ)) / (rx sin(φ))
        let (sin_phi, cos_phi) = self.x_rotation.sin_cos();
        let tx = (-self.radii.y * sin_phi).atan2(self.radii.x * cos_phi);
        let ty = (self.radii.y * cos_phi).atan2(self.radii.x * sin_phi);

        let candidates = [tx, tx + PI, ty, ty + PI];
        let start = self.start_angle.radians;
        let sweep = self.sweep_angle.radians;

        for theta in candidates {
            if angle_in_sweep(theta, start, sweep) {
                let pt = self.sample_at_angle(theta);
                min_x = min_x.min(pt.x);
                max_x = max_x.max(pt.x);
                min_y = min_y.min(pt.y);
                max_y = max_y.max(pt.y);
            }
        }

        Box2D::new(point(min_x, min_y), point(max_x, max_y))
    }
}

/// Returns whether `theta` (modulo `2π`) lies within `[start, start + sweep]` (or `[start + sweep, start]`
/// when `sweep < 0`).
fn angle_in_sweep(theta: f64, start: f64, sweep: f64) -> bool {
    if sweep == 0.0 {
        return false;
    }
    if sweep.abs() >= TAU {
        return true;
    }
    let delta = (theta - start).rem_euclid(TAU);
    if sweep > 0.0 {
        delta <= sweep
    } else {
        // Equivalent to checking if (start - theta) mod 2π <= -sweep
        let neg_delta = (start - theta).rem_euclid(TAU);
        neg_delta <= -sweep
    }
}

impl SvgArc {
    /// Returns `true` if this arc degenerates to a straight line (either radius is zero, or endpoints coincide).
    #[must_use]
    #[allow(clippy::float_cmp)]
    pub const fn is_straight_line(&self) -> bool {
        self.radii.x == 0.0
            || self.radii.y == 0.0
            || (self.from.x == self.to.x && self.from.y == self.to.y)
    }

    /// Converts this SVG endpoint-parameterized arc to a center-parameterized [`Arc`]
    /// following W3C SVG 1.1 Appendix F.6.5–F.6.6.
    ///
    /// Note: callers should check [`Self::is_straight_line`] first, since a center-parameterized
    /// [`Arc`] cannot represent a non-zero-length straight line (zero-radius inputs return a
    /// zero-sweep fallback centered at the midpoint).
    #[must_use]
    pub fn to_arc(&self) -> Arc {
        let mut rx = self.radii.x.abs();
        let mut ry = self.radii.y.abs();

        let (sin_phi, cos_phi) = self.x_rotation.sin_cos();

        // Step 1: Compute (x1', y1') via Kahan 2-FMA rotation to avoid axis-aligned cancellation.
        let half_diff = (self.from - self.to) * 0.5;
        let x1p = sum_of_products(cos_phi, half_diff.x, sin_phi, half_diff.y);
        let y1p = diff_of_products(cos_phi, half_diff.y, sin_phi, half_diff.x);

        if rx == 0.0 || ry == 0.0 {
            return Arc {
                center: self.from.lerp(self.to, 0.5),
                radii: vector(rx, ry),
                start_angle: Angle::zero(),
                sweep_angle: Angle::zero(),
                x_rotation: self.x_rotation,
            };
        }

        // F.6.6.3: Ensure radii are large enough, using `hypot` on normalized coordinates
        // (ux, uy) to avoid premature O(r^4) and O(u^2) overflow/underflow.
        let ux = x1p / rx;
        let uy = y1p / ry;
        let scale = ux.hypot(uy);
        if scale == 0.0 || !scale.is_finite() {
            return Arc {
                center: self.from.lerp(self.to, 0.5),
                radii: vector(0.0, 0.0),
                start_angle: Angle::zero(),
                sweep_angle: Angle::zero(),
                x_rotation: self.x_rotation,
            };
        }
        let (cxp, cyp) = if scale >= 1.0 {
            if scale > 1.0 {
                let new_rx = rx * scale;
                let new_ry = ry * scale;
                if !new_rx.is_finite() || !new_ry.is_finite() {
                    return Arc {
                        center: self.from.lerp(self.to, 0.5),
                        radii: vector(0.0, 0.0),
                        start_angle: Angle::zero(),
                        sweep_angle: Angle::zero(),
                        x_rotation: self.x_rotation,
                    };
                }
                rx = new_rx;
                ry = new_ry;
            }
            (0.0, 0.0)
        } else {
            let sign = if self.flags.large_arc == self.flags.sweep {
                -1.0
            } else {
                1.0
            };
            // Factored `(1 - scale)(1 + scale)` avoids squaring `scale` before subtracting from 1.0
            // near semicircles and avoids `scale^2` underflow on tiny `scale`.
            let factor = sign * ((1.0 - scale) * (1.0 + scale)).sqrt() / scale;
            (factor * rx * uy, -factor * ry * ux)
        };

        // Step 3: Compute (cx, cy) from (cx', cy') via 2-FMA rotation before adding `mid`.
        let mid = point(
            f64::midpoint(self.from.x, self.to.x),
            f64::midpoint(self.from.y, self.to.y),
        );
        let center = mid
            + vector(
                diff_of_products(cos_phi, cxp, sin_phi, cyp),
                sum_of_products(sin_phi, cxp, cos_phi, cyp),
            );

        // Step 4: Compute start_angle and sweep_angle
        let start_vec = vector((x1p - cxp) / rx, (y1p - cyp) / ry);
        let end_vec = vector((-x1p - cxp) / rx, (-y1p - cyp) / ry);

        let start_rad = start_vec.y.atan2(start_vec.x);
        let end_rad = end_vec.y.atan2(end_vec.x);

        let mut sweep_rad = (end_rad - start_rad) % TAU;
        if self.flags.sweep && sweep_rad < 0.0 {
            sweep_rad += TAU;
        } else if !self.flags.sweep && sweep_rad > 0.0 {
            sweep_rad -= TAU;
        }
        // Keep 1-ULP roundoff near ±π (or near-full arcs where `end_rad == start_rad`)
        // consistent with `large_arc` and `sweep`.
        if self.flags.large_arc && sweep_rad == 0.0 {
            sweep_rad = if self.flags.sweep { TAU } else { -TAU };
        } else if (!self.flags.large_arc && sweep_rad.abs() > PI)
            || (self.flags.large_arc && sweep_rad.abs() < PI)
        {
            sweep_rad = PI.copysign(sweep_rad);
        }

        Arc {
            center,
            radii: vector(rx, ry),
            start_angle: Angle::radians(start_rad),
            sweep_angle: Angle::radians(sweep_rad),
            x_rotation: self.x_rotation,
        }
    }

    /// Returns this SVG arc with `from` and `to` swapped and `sweep` flipped.
    #[inline]
    #[must_use]
    pub const fn reversed(&self) -> Self {
        Self {
            from: self.to,
            to: self.from,
            radii: self.radii,
            x_rotation: self.x_rotation,
            flags: ArcFlags {
                large_arc: self.flags.large_arc,
                sweep: !self.flags.sweep,
            },
        }
    }
}

impl BoundingBox for SvgArc {
    fn bounding_box(&self) -> Box2D {
        if self.is_straight_line() {
            Box2D::new(self.from.min(self.to), self.from.max(self.to))
        } else {
            self.to_arc().bounding_box()
        }
    }
}

impl Transformable for SvgArc {
    /// Applies an affine transformation to this SVG arc using Blinn's direct 2×2 SVD
    /// (avoiding `M * M^T` exponent squaring and condition-number squaring).
    fn transformed(&self, transform: &Transform) -> Self {
        let from = transform.transform_point(self.from);
        let to = transform.transform_point(self.to);

        // Translation does not affect rotation, radii, or flags.
        let [a, b, c, d, _tx, _ty] = transform.to_array();
        #[allow(clippy::float_cmp)]
        if a == 1.0 && b == 0.0 && c == 0.0 && d == 1.0 {
            return Self {
                from,
                to,
                radii: self.radii,
                x_rotation: self.x_rotation,
                flags: self.flags,
            };
        }
        let (x_rotation, radii) = {
            let (sin, cos) = self.x_rotation.sin_cos();

            // Linear map `M = [[m00, m01], [m10, m11]]` sending unit-circle `(cos θ, sin θ)`
            // to transformed world offset (using 2-FMA dot products to avoid cancellation).
            let m00 = self.radii.x * sum_of_products(a, cos, c, sin);
            let m10 = self.radii.x * sum_of_products(b, cos, d, sin);
            let m01 = self.radii.y * diff_of_products(c, cos, a, sin);
            let m11 = self.radii.y * diff_of_products(d, cos, b, sin);

            // Blinn's 2×2 SVD: decompose M into rotation (`rot_norm`) + reflection (`refl_norm`),
            // giving `σ1 = rot_norm + refl_norm` and `σ2 = |det(M)| / σ1` (scaled by `1/σ1`
            // before multiplying so it never overflows).
            let sym_diag = f64::midpoint(m00, m11);
            let anti_diag = f64::midpoint(m00, -m11);
            let sym_off = f64::midpoint(m10, m01);
            let anti_off = f64::midpoint(m10, -m01);

            let rot_norm = sym_diag.hypot(anti_off);
            let refl_norm = anti_diag.hypot(sym_off);
            let s1 = rot_norm + refl_norm;

            if s1 == 0.0 || !s1.is_finite() {
                (Angle::zero(), Vector::zero())
            } else {
                let inv_s1 = 1.0 / s1;
                let s2 = if self.radii.x == 0.0 || self.radii.y == 0.0 {
                    0.0
                } else if inv_s1.is_finite() {
                    diff_of_products(m00 * inv_s1, m11, m10 * inv_s1, m01).abs()
                } else {
                    // Subnormal `s1` makes `1 / s1` overflow; fall back to `|rot_norm - refl_norm|`.
                    (rot_norm - refl_norm).abs()
                };
                // Check if the image is (almost) a circle, matching `Arc::is_circular()`.
                if (s1 - s2).abs() <= CIRCLE_SNAP_REL_TOL * s1 {
                    (Angle::zero(), Vector::splat(rot_norm.hypot(refl_norm)))
                } else {
                    let ax = Angle::radians(f64::midpoint(
                        sym_off.atan2(anti_diag),
                        anti_off.atan2(sym_diag),
                    ));
                    (ax, vector(s1, s2))
                }
            }
        };

        // A mirror transform flips the sweep flag.
        let invert_sweep = transform.determinant() < 0.0;
        let flags = ArcFlags {
            sweep: if invert_sweep {
                !self.flags.sweep
            } else {
                self.flags.sweep
            },
            large_arc: self.flags.large_arc,
        };
        Self {
            from,
            to,
            radii,
            x_rotation,
            flags,
        }
    }
}

impl From<Arc> for SvgArc {
    #[inline]
    fn from(arc: Arc) -> Self {
        arc.to_svg_arc()
    }
}

impl From<SvgArc> for Arc {
    #[inline]
    fn from(svg_arc: SvgArc) -> Self {
        svg_arc.to_arc()
    }
}

#[cfg(test)]
mod tests {
    use hegel::TestCase;

    use crate::geom::{
        primitives::{Box2D, Point},
        test_generators::{coord, svg_arc},
        traits::{BoundingBox, ParamCurve},
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-50.0, -50.0), Point::new(50.0, 50.0));

    #[hegel::test]
    fn svg_arc_reversed_is_involution_and_reverses_samples(tc: TestCase) {
        let arc_svg = tc.draw(svg_arc(BOUNDS));
        let t = tc.draw(coord(0.0, 1.0));

        assert_eq!(arc_svg.reversed().reversed(), arc_svg);
        assert_eq!(<super::Arc as From<_>>::from(arc_svg), arc_svg.to_arc());
        assert_eq!(
            super::SvgArc::from(arc_svg.to_arc()),
            arc_svg.to_arc().to_svg_arc()
        );

        let scale = arc_svg.bounding_box().size().length().max(1.0);
        let p_rev = arc_svg.reversed().to_arc().sample(t);
        let p_orig = arc_svg.to_arc().sample(1.0 - t);
        assert!(
            (p_rev - p_orig).length() <= 1e-8 * scale,
            "SvgArc::reversed sample mismatch at t={t}: p_rev={p_rev:?}, p_orig={p_orig:?}"
        );
    }

    #[test]
    fn svg_arc_degenerate_contracts() {
        use crate::geom::primitives::{Angle, point, vector};

        let zero_r = super::SvgArc {
            from: point(1.0, 2.0),
            to: point(5.0, 6.0),
            radii: vector(0.0, 3.0),
            x_rotation: Angle::zero(),
            flags: super::ArcFlags::default(),
        };
        assert!(zero_r.is_straight_line());
        assert_eq!(
            zero_r.bounding_box(),
            Box2D::new(point(1.0, 2.0), point(5.0, 6.0))
        );

        let zero_ry = super::SvgArc {
            radii: vector(3.0, 0.0),
            ..zero_r
        };
        assert!(zero_ry.is_straight_line());

        let same_ends = super::SvgArc {
            to: point(1.0, 2.0),
            radii: vector(3.0, 3.0),
            flags: super::ArcFlags {
                large_arc: true,
                sweep: true,
            },
            ..zero_r
        };
        assert!(same_ends.is_straight_line());
        assert_eq!(same_ends.to_arc().sweep_angle, Angle::zero());
        assert_eq!(
            crate::geom::curves::SignedArea::signed_area(&same_ends),
            0.0
        );

        let same_x_only = super::SvgArc {
            to: point(1.0, 6.0),
            radii: vector(3.0, 3.0),
            ..zero_r
        };
        assert!(!same_x_only.is_straight_line());
        assert!(same_x_only.to_arc().is_circular());

        let elliptical = super::SvgArc {
            to: point(1.0, 6.0),
            radii: vector(3.0, 5.0),
            ..zero_r
        };
        assert!(!elliptical.to_arc().is_circular());

        // SVG F.6.6.3 radius upscaling when radii are too small to span `from..to` (lambda > 1).
        let undersized = super::SvgArc {
            from: point(0.0, 0.0),
            to: point(10.0, 0.0),
            radii: vector(1.0, 2.0),
            x_rotation: Angle::zero(),
            flags: super::ArcFlags::default(),
        };
        let upscaled = undersized.to_arc();
        assert!((upscaled.radii.x - 5.0).abs() <= 1e-12);
        assert!((upscaled.radii.y - 10.0).abs() <= 1e-12);
        assert!((upscaled.center - point(5.0, 0.0)).length() <= 1e-12);
        assert!((upscaled.from() - undersized.from).length() <= 1e-12);
        assert!((upscaled.to() - undersized.to).length() <= 1e-12);
        let arc = zero_r.to_arc();
        assert_eq!(arc.center, point(3.0, 4.0));
        assert_eq!(arc.sweep_angle, Angle::zero());
    }
}
