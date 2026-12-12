use std::{
    f64::consts::{FRAC_PI_2, PI, TAU},
    ops::Range,
};

use smallvec::SmallVec;

use super::CubicBezierSegment;
use crate::geom::{
    primitives::{Angle, Box2D, Point, Transform, Vector, point, vector},
    traits::{BoundingBox, ParamCurve, Transformable},
};

/// Flags distinguishing the four possible elliptical arcs between two endpoints.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ArcFlags {
    pub large_arc: bool,
    pub sweep: bool,
}

/// Center-parameterized 2D elliptical arc.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Arc {
    pub center: Point,
    pub radii: Vector,
    pub start_angle: Angle,
    pub sweep_angle: Angle,
    pub x_rotation: Angle,
}

/// Endpoint-parameterized 2D elliptical arc following the SVG path specification.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SvgArc {
    pub from: Point,
    pub to: Point,
    pub radii: Vector,
    pub x_rotation: Angle,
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
        point(
            self.center.x + cos_phi * rx_cos - sin_phi * ry_sin,
            self.center.y + sin_phi * rx_cos + cos_phi * ry_sin,
        )
    }

    /// Evaluates the tangent vector `dP/dθ` (along increasing angle) at parameter `t` in `[0, 1]`.
    pub fn sample_tangent(&self, t: f64) -> Vector {
        let angle = self.start_angle.radians + self.sweep_angle.radians * t;
        let (sin_a, cos_a) = angle.sin_cos();
        let (sin_phi, cos_phi) = self.x_rotation.sin_cos();
        let dx = -self.radii.x * sin_a;
        let dy = self.radii.y * cos_a;
        vector(cos_phi * dx - sin_phi * dy, sin_phi * dx + cos_phi * dy)
    }

    /// Converts this center-parameterized arc back to SVG endpoint parameterization.
    #[must_use]
    pub fn to_svg_arc(&self) -> SvgArc {
        let from = self.from();
        let to = self.to();
        let flags = ArcFlags {
            large_arc: self.sweep_angle.radians.abs() >= PI,
            sweep: self.sweep_angle.radians >= 0.0,
        };
        SvgArc {
            from,
            to,
            radii: self.radii,
            x_rotation: self.x_rotation,
            flags,
        }
    }

    /// Approximates the arc as a sequence of cubic Bézier segments (at most `π/2` sweep each).
    #[must_use]
    pub fn to_cubic_beziers(&self) -> SmallVec<[CubicBezierSegment; 4]> {
        let mut segments = SmallVec::new();
        let sweep = self.sweep_angle.radians;
        if sweep == 0.0 {
            return segments;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let num_segs = ((sweep.abs() / FRAC_PI_2).ceil() as usize).max(1);
        #[allow(clippy::cast_precision_loss)]
        let delta = sweep / (num_segs as f64);
        // Standard cubic Bézier approximation of a circular arc of angle `delta`:
        // alpha = (4/3) * tan(delta / 4)
        let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

        let (sin_phi, cos_phi) = self.x_rotation.sin_cos();
        let rx = self.radii.x;
        let ry = self.radii.y;

        let eval_pt_and_deriv = |theta: f64| -> (Point, Vector) {
            let (sin_t, cos_t) = theta.sin_cos();
            let px = rx * cos_t;
            let py = ry * sin_t;
            let dx = -rx * sin_t;
            let dy = ry * cos_t;
            (
                point(
                    self.center.x + cos_phi * px - sin_phi * py,
                    self.center.y + sin_phi * px + cos_phi * py,
                ),
                vector(cos_phi * dx - sin_phi * dy, sin_phi * dx + cos_phi * dy),
            )
        };

        let mut theta0 = self.start_angle.radians;
        let (mut p0, mut d0) = eval_pt_and_deriv(theta0);
        for i in 1..=num_segs {
            #[allow(clippy::cast_precision_loss)]
            let theta1 = if i == num_segs {
                self.start_angle.radians + sweep
            } else {
                theta0 + delta
            };
            let (p1, d1) = eval_pt_and_deriv(theta1);
            segments.push(CubicBezierSegment {
                from: p0,
                ctrl1: p0 + d0 * alpha,
                ctrl2: p1 - d1 * alpha,
                to: p1,
            });
            theta0 = theta1;
            p0 = p1;
            d0 = d1;
        }
        segments
    }

    /// Returns whether this arc has circular (equal) radii within floating-point roundoff.
    #[must_use]
    pub const fn is_circular(&self) -> bool {
        let rx = self.radii.x.abs();
        let ry = self.radii.y.abs();
        (rx - ry).abs() <= 16.0 * f64::EPSILON * rx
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
        self.radii.x.abs() <= f64::EPSILON
            || self.radii.y.abs() <= f64::EPSILON
            || (self.from.x == self.to.x && self.from.y == self.to.y)
    }

    /// Converts this SVG endpoint-parameterized arc to a center-parameterized [`Arc`]
    /// following W3C SVG 1.1 Appendix F.6.5–F.6.6.
    #[must_use]
    pub fn to_arc(&self) -> Arc {
        let mut rx = self.radii.x.abs();
        let mut ry = self.radii.y.abs();

        let (sin_phi, cos_phi) = self.x_rotation.sin_cos();

        // Step 1: Compute (x1', y1')
        let half_diff = (self.from - self.to) * 0.5;
        let x1p = cos_phi * half_diff.x + sin_phi * half_diff.y;
        let y1p = -sin_phi * half_diff.x + cos_phi * half_diff.y;

        if rx == 0.0 || ry == 0.0 {
            return Arc {
                center: self.from.lerp(self.to, 0.5),
                radii: vector(rx, ry),
                start_angle: Angle::zero(),
                sweep_angle: Angle::zero(),
                x_rotation: self.x_rotation,
            };
        }

        // F.6.6.3: Ensure radii are large enough
        let rx_sq = rx * rx;
        let ry_sq = ry * ry;
        let x1p_sq = x1p * x1p;
        let y1p_sq = y1p * y1p;

        let lambda = x1p_sq / rx_sq + y1p_sq / ry_sq;
        if lambda > 1.0 {
            let scale = lambda.sqrt();
            rx *= scale;
            ry *= scale;
        }

        // Step 2: Compute (cx', cy')
        let rx_sq = rx * rx;
        let ry_sq = ry * ry;
        let num = (rx_sq * ry_sq - rx_sq * y1p_sq - ry_sq * x1p_sq).max(0.0);
        let denom = rx_sq * y1p_sq + ry_sq * x1p_sq;
        let factor = if denom > 0.0 {
            let sign = if self.flags.large_arc == self.flags.sweep {
                -1.0
            } else {
                1.0
            };
            sign * (num / denom).sqrt()
        } else {
            0.0
        };

        let cxp = factor * (rx * y1p / ry);
        let cyp = factor * (-ry * x1p / rx);

        // Step 3: Compute (cx, cy) from (cx', cy')
        let mid = self.from.lerp(self.to, 0.5);
        let center = point(
            cos_phi * cxp - sin_phi * cyp + mid.x,
            sin_phi * cxp + cos_phi * cyp + mid.y,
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
    /// Applies an affine transformation to this SVG arc.
    ///
    /// Adapted from Vitaly Puzrin's `svgpath` ellipse eigen-decomposition.
    #[allow(non_snake_case)]
    fn transformed(&self, transform: &Transform) -> Self {
        let from = transform.transform_point(self.from);
        let to = transform.transform_point(self.to);

        // Translation does not affect rotation, radii, or flags.
        let [a, b, c, d, _tx, _ty] = transform.to_array();
        let (x_rotation, radii) = {
            let (sin, cos) = self.x_rotation.sin_cos();

            // Radii are axis-aligned -- rotate & transform.
            let ma0 = self.radii.x * (a * cos + c * sin);
            let ma1 = self.radii.x * (b * cos + d * sin);
            let ma2 = self.radii.y * (-a * sin + c * cos);
            let ma3 = self.radii.y * (-b * sin + d * cos);

            // ma * transpose(ma) = [ J L ]
            //                      [ L K ]
            let J = ma0 * ma0 + ma2 * ma2;
            let K = ma1 * ma1 + ma3 * ma3;

            // Discriminant of the characteristic polynomial of ma * transpose(ma)
            let D = ((ma0 - ma3).powi(2) + (ma2 + ma1).powi(2))
                * ((ma0 + ma3).powi(2) + (ma2 - ma1).powi(2));

            let JK = f64::midpoint(J, K);

            // Check if the image is (almost) a circle.
            if D < 1e-12 * JK {
                (Angle::zero(), Vector::splat(JK.sqrt()))
            } else {
                let L = ma0 * ma1 + ma2 * ma3;
                let D = D.sqrt();

                let l1 = JK + D * 0.5;
                let l2 = (JK - D * 0.5).max(0.0);
                let ax = if L.abs() < 1e-12 && (l1 - K).abs() < 1e-12 {
                    Angle::frac_pi_2()
                } else {
                    Angle::radians(
                        (if L.abs() > (l1 - K).abs() {
                            (l1 - J) / L
                        } else {
                            L / (l1 - K)
                        })
                        .atan(),
                    )
                };
                (ax, vector(l1.sqrt(), l2.sqrt()))
            }
        };

        // A mirror transform flips the sweep flag.
        let invert_sweep = (a * d) - (b * c) < 0.0;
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
