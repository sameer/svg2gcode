use std::{
    f64::consts::{FRAC_PI_2, PI, TAU},
    ops::Range,
};

use crate::geom::{
    PAIR_ROUNDOFF_EPSILON, SQRT_EPSILON,
    primitives::{
        Angle, Box2D, DoubleDouble, Point, Transform, Vec2, Vector, diff_of_products, point,
        sum_of_products, vector,
    },
    traits::{BoundingBox, ParamCurve, Transformable},
};

/// Relative semi-axis equality threshold for circular arcs and Blinn 2×2 SVD circle snapping:
/// worst-case `|s1 - s2| / s1` (`<= 4·ε`) for a rotated/scaled circle under double-double SVD
/// with `f64` affine transform matrix inputs.
const CIRCLE_SNAP_REL_TOL: f64 = 4.0 * f64::EPSILON;

/// Center-parameterized elliptical arc representation in ~106-bit [`DoubleDouble`], retaining
/// full rotation sin/cos, center/radius, and angular precision prior to rounding to `f64` [`Arc`].
#[derive(Copy, Clone, Debug)]
pub(in crate::geom) struct DoubleDoubleArc {
    pub center: Vec2<DoubleDouble>,
    pub radii: Vec2<DoubleDouble>,
    pub sin_phi: DoubleDouble,
    pub cos_phi: DoubleDouble,
    pub start_angle: DoubleDouble,
    pub sweep_angle: DoubleDouble,
    pub x_rotation: Angle,
    /// Exact originating SVG endpoints (`t = 0` and `t = 1`), preserving exact world-space
    /// endpoint locations and `f64` input scale separately from F.6.6-scaled ellipse semi-axes.
    pub from: Point,
    pub to: Point,
}

impl DoubleDoubleArc {
    #[inline]
    pub(in crate::geom) fn to_arc(self) -> Arc {
        Arc {
            center: self.center.to_point(),
            radii: self.radii.to_vec(),
            start_angle: Angle::radians(self.start_angle.to_f64()),
            sweep_angle: Angle::radians(self.sweep_angle.to_f64()),
            x_rotation: self.x_rotation,
        }
    }

    /// Evaluates the arc position and parametric velocity `(P(t), dP/dt)` at `t ∈ [0, 1]` in
    /// ~106-bit [`DoubleDouble`], sharing a single `sin_cos` evaluation.
    #[inline]
    pub(in crate::geom) fn sample_and_derivative(
        &self,
        t: DoubleDouble,
    ) -> (Vec2<DoubleDouble>, Vec2<DoubleDouble>) {
        let angle = self.start_angle + self.sweep_angle * t;
        let (sin_a, cos_a) = angle.sin_cos();
        let rx_cos = self.radii.x * cos_a;
        let ry_sin = self.radii.y * sin_a;
        let pos = self.center
            + Vec2::new(
                self.cos_phi * rx_cos - self.sin_phi * ry_sin,
                self.sin_phi * rx_cos + self.cos_phi * ry_sin,
            );
        let dx = -self.radii.x * sin_a;
        let dy = self.radii.y * cos_a;
        let deriv = Vec2::new(
            self.cos_phi * dx - self.sin_phi * dy,
            self.sin_phi * dx + self.cos_phi * dy,
        )
        .scale(self.sweep_angle);
        (pos, deriv)
    }

    /// Evaluates the arc position at `t ∈ [0, 1]` in ~106-bit [`DoubleDouble`].
    #[inline]
    pub(in crate::geom) fn sample(&self, t: DoubleDouble) -> Vec2<DoubleDouble> {
        let angle = self.start_angle + self.sweep_angle * t;
        let (sin_a, cos_a) = angle.sin_cos();
        let rx_cos = self.radii.x * cos_a;
        let ry_sin = self.radii.y * sin_a;
        self.center
            + Vec2::new(
                self.cos_phi * rx_cos - self.sin_phi * ry_sin,
                self.sin_phi * rx_cos + self.cos_phi * ry_sin,
            )
    }

    /// Evaluates the parametric velocity `dP/dt` at `t ∈ [0, 1]` in ~106-bit [`DoubleDouble`].
    #[inline]
    pub(in crate::geom) fn derivative(&self, t: DoubleDouble) -> Vec2<DoubleDouble> {
        let angle = self.start_angle + self.sweep_angle * t;
        let (sin_a, cos_a) = angle.sin_cos();
        let dx = -self.radii.x * sin_a;
        let dy = self.radii.y * cos_a;
        Vec2::new(
            self.cos_phi * dx - self.sin_phi * dy,
            self.sin_phi * dx + self.cos_phi * dy,
        )
        .scale(self.sweep_angle)
    }
}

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
    #[inline]
    fn sample_at_angle(&self, angle: f64) -> Point {
        let (sin_a, cos_a) = angle.sin_cos();
        let rx_cos = self.radii.x * cos_a;
        let ry_sin = self.radii.y * sin_a;
        if self.x_rotation.radians == 0.0 {
            self.center + vector(rx_cos, ry_sin)
        } else {
            let (sin_phi, cos_phi) = self.x_rotation.sin_cos();
            self.center
                + vector(
                    diff_of_products(cos_phi, rx_cos, sin_phi, ry_sin),
                    sum_of_products(sin_phi, rx_cos, cos_phi, ry_sin),
                )
        }
    }

    /// Evaluates the tangent vector `dP/dθ` (along increasing angle) at parameter `t` in `[0, 1]`.
    #[inline]
    fn sample_tangent(&self, t: f64) -> Vector {
        let angle = self.start_angle.radians + self.sweep_angle.radians * t;
        let (sin_a, cos_a) = angle.sin_cos();
        let dx = -self.radii.x * sin_a;
        let dy = self.radii.y * cos_a;
        if self.x_rotation.radians == 0.0 {
            vector(dx, dy)
        } else {
            let (sin_phi, cos_phi) = self.x_rotation.sin_cos();
            vector(
                diff_of_products(cos_phi, dx, sin_phi, dy),
                sum_of_products(sin_phi, dx, cos_phi, dy),
            )
        }
    }

    /// Converts this center-parameterized arc back to SVG endpoint parameterization.
    #[must_use]
    pub fn to_svg_arc(&self) -> SvgArc {
        let from = self.start();
        let to = self.end();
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
        let max_r = if rx >= ry { rx } else { ry };
        (rx - ry).abs() <= CIRCLE_SNAP_REL_TOL * max_r
    }
}

impl ParamCurve for Arc {
    #[inline]
    fn start(&self) -> Point {
        self.sample_at_angle(self.start_angle.radians)
    }

    #[inline]
    fn end(&self) -> Point {
        self.sample_at_angle(self.start_angle.radians + self.sweep_angle.radians)
    }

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
        let start = self.start_angle.radians;
        let sweep = self.sweep_angle.radians;
        let axis_aligned = self.x_rotation.radians == 0.0;
        let (sin_phi, cos_phi) = if axis_aligned {
            (0.0, 1.0)
        } else {
            self.x_rotation.sin_cos()
        };
        let eval_angle = |angle: f64| {
            let (sin_a, cos_a) = angle.sin_cos();
            let rx_cos = self.radii.x * cos_a;
            let ry_sin = self.radii.y * sin_a;
            if axis_aligned {
                self.center + vector(rx_cos, ry_sin)
            } else {
                self.center
                    + vector(
                        diff_of_products(cos_phi, rx_cos, sin_phi, ry_sin),
                        sum_of_products(sin_phi, rx_cos, cos_phi, ry_sin),
                    )
            }
        };

        let p0 = eval_angle(start);
        let p1 = eval_angle(start + sweep);
        let mut min_x = p0.x.min(p1.x);
        let mut max_x = p0.x.max(p1.x);
        let mut min_y = p0.y.min(p1.y);
        let mut max_y = p0.y.max(p1.y);

        if axis_aligned {
            // Exact analytic extrema of `(cx + rx cos θ, cy + ry sin θ)` at `k · π/2`.
            for (theta, offset) in [
                (0.0, vector(self.radii.x, 0.0)),
                (PI, vector(-self.radii.x, 0.0)),
                (FRAC_PI_2, vector(0.0, self.radii.y)),
                (-FRAC_PI_2, vector(0.0, -self.radii.y)),
            ] {
                if angle_in_sweep(theta, start, sweep) {
                    let pt = self.center + offset;
                    min_x = min_x.min(pt.x);
                    max_x = max_x.max(pt.x);
                    min_y = min_y.min(pt.y);
                    max_y = max_y.max(pt.y);
                }
            }
        } else {
            // Extrema of x(θ) = cx + ax cos(θ) + bx sin(θ) have exact amplitude `hx = hypot(ax, bx)`
            // at `tx = atan2(bx, ax)` (and `-hx` at `tx + π`), avoiding an `atan2 → sin_cos` roundtrip.
            let ax = self.radii.x * cos_phi;
            let bx = -self.radii.y * sin_phi;
            let hx = ax.hypot(bx);
            if hx > 0.0 {
                let tx = bx.atan2(ax);
                if angle_in_sweep(tx, start, sweep) {
                    max_x = max_x.max(self.center.x + hx);
                }
                if angle_in_sweep(tx + PI, start, sweep) {
                    min_x = min_x.min(self.center.x - hx);
                }
            }
            // Extrema of y(θ) = cy + ay cos(θ) + by sin(θ) have exact amplitude `hy = hypot(ay, by)`
            // at `ty = atan2(by, ay)` (and `-hy` at `ty + π`).
            let ay = self.radii.x * sin_phi;
            let by = self.radii.y * cos_phi;
            let hy = ay.hypot(by);
            if hy > 0.0 {
                let ty = by.atan2(ay);
                if angle_in_sweep(ty, start, sweep) {
                    max_y = max_y.max(self.center.y + hy);
                }
                if angle_in_sweep(ty + PI, start, sweep) {
                    min_y = min_y.min(self.center.y - hy);
                }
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

/// Intermediate ~106-bit [`DoubleDouble`] SVG F.6.5–F.6.6 center/radii/unit-endpoint frame
/// shared by [`SvgArc::to_double_double_arc`], [`SvgArc::bounding_box`], and arc intersection
/// solvers, allowing exact bounding-box and canonical hull pruning before computing `atan2`.
#[derive(Copy, Clone)]
pub(in crate::geom) struct DoubleDoubleArcFrame {
    pub center: Vec2<DoubleDouble>,
    pub radii: Vec2<DoubleDouble>,
    pub sin_phi: DoubleDouble,
    pub cos_phi: DoubleDouble,
    pub start_unit: Vec2<DoubleDouble>,
    pub end_unit: Vec2<DoubleDouble>,
    /// Unit vector pointing to the exact angular midpoint of the arc on the canonical unit circle.
    pub arc_mid: Vector,
    /// `cos(half_minor_sweep) = sqrt(1 - scale²)` (`0.0` when `scale >= 1`, i.e., semicircle).
    pub cos_half_minor: f64,
    pub scale: DoubleDouble,
}

impl DoubleDoubleArcFrame {
    /// Returns `true` when this arc is a minor zero-sagitta chord (`|sweep| < √ε`, where
    /// `1 - cos(sweep/2) < ε/8`) without computing `atan2`.
    #[inline]
    pub(in crate::geom) fn is_zero_sagitta_chord(&self, large_arc: bool) -> bool {
        !large_arc
            && self.scale < DoubleDouble::ONE
            && self.start_unit.dot(self.end_unit) > DoubleDouble::ZERO
            && self.start_unit.cross(self.end_unit).abs().to_f64() < SQRT_EPSILON
    }

    /// Completes SVG 1.1 F.6.5 Step 4 (`start_angle` and `sweep_angle`) in ~106-bit
    /// [`DoubleDouble`] from this precomputed frame.
    pub(in crate::geom) fn into_double_double_arc(self, arc: SvgArc) -> DoubleDoubleArc {
        let start_rad = self.start_unit.y.atan2(self.start_unit.x);
        let end_rad = self.end_unit.y.atan2(self.end_unit.x);

        let mut sweep_rad = end_rad - start_rad;
        if sweep_rad >= DoubleDouble::TAU {
            sweep_rad = sweep_rad - DoubleDouble::TAU;
        } else if sweep_rad <= -DoubleDouble::TAU {
            sweep_rad = sweep_rad + DoubleDouble::TAU;
        }
        if arc.flags.sweep && sweep_rad < DoubleDouble::ZERO {
            sweep_rad = sweep_rad + DoubleDouble::TAU;
        } else if !arc.flags.sweep && sweep_rad > DoubleDouble::ZERO {
            sweep_rad = sweep_rad - DoubleDouble::TAU;
        }
        // Keep 1-ULP roundoff near ±π (or near-full arcs where `end_rad == start_rad`)
        // consistent with `large_arc` and `sweep`.
        if arc.flags.large_arc && sweep_rad == DoubleDouble::ZERO {
            sweep_rad = if arc.flags.sweep {
                DoubleDouble::TAU
            } else {
                -DoubleDouble::TAU
            };
        } else if (!arc.flags.large_arc && sweep_rad.abs() > DoubleDouble::PI)
            || (arc.flags.large_arc && sweep_rad.abs() < DoubleDouble::PI)
        {
            sweep_rad = if sweep_rad.to_f64().is_sign_negative() {
                -DoubleDouble::PI
            } else {
                DoubleDouble::PI
            };
        }

        DoubleDoubleArc {
            center: self.center,
            radii: self.radii,
            sin_phi: self.sin_phi,
            cos_phi: self.cos_phi,
            start_angle: start_rad,
            sweep_angle: sweep_rad,
            x_rotation: arc.x_rotation,
            from: arc.from,
            to: arc.to,
        }
    }

    /// Exact axis-aligned bounding box of `arc` computed directly from this precomputed frame
    /// via trig-free squared-chord checks against the 4 analytic axis-extremum unit vectors.
    pub(in crate::geom) fn bounding_box(&self, arc: SvgArc) -> Box2D {
        let center = self.center.to_point();
        let mut min_x = arc.from.x.min(arc.to.x);
        let mut max_x = arc.from.x.max(arc.to.x);
        let mut min_y = arc.from.y.min(arc.to.y);
        let mut max_y = arc.from.y.max(arc.to.y);

        let rx = self.radii.x.to_f64();
        let ry = self.radii.y.to_f64();
        let arc_mid = self.arc_mid;
        // Cancellation-free squared-chord arc inclusion test on the canonical unit circle:
        // for any arc of half-sweep `α`, `s = min(scale, 1) = sin(α_minor)` and
        // `c = cos(α_minor) = sqrt(1 - s²)`, giving exact squared chord threshold
        // `d2_thresh = 4 sin²(α_minor / 2) = 2 s² / (1 + c)` across `[0, 2π]` with zero
        // discontinuity across `scale == 1` (semicircle) and zero cancellation near `0` or `2π`.
        let is_major = arc.flags.large_arc && self.scale < DoubleDouble::ONE;
        let s = self.scale.to_f64().min(1.0);
        let d2_thresh = if self.scale >= DoubleDouble::ONE {
            2.0
        } else {
            2.0 * s * s / (1.0 + self.cos_half_minor)
        };
        // Worst-case `f64` chord-squared inclusion error (`<= 28.3·ε·s + 12.5·ε²`, dominated by
        // `32·ε·s + 16·ε²`): `q` and `arc_mid` are `O(1)` unit vectors whose `O(ε)` coordinate
        // rounding induces an `O(ε·s + ε²)` perturbation in `|q ± arc_mid|²`.
        let d2_eps =
            (4.0 * PAIR_ROUNDOFF_EPSILON) * s + (2.0 * PAIR_ROUNDOFF_EPSILON) * f64::EPSILON;

        let unit_in_arc = |q: Vector| -> bool {
            if is_major {
                (q + arc_mid).square_length() >= d2_thresh - d2_eps
            } else {
                (q - arc_mid).square_length() <= d2_thresh + d2_eps
            }
        };

        let mut include = |q: Vector, offset: Vector| {
            if unit_in_arc(q) {
                let pt = center + offset;
                min_x = min_x.min(pt.x);
                max_x = max_x.max(pt.x);
                min_y = min_y.min(pt.y);
                max_y = max_y.max(pt.y);
            }
        };

        if arc.x_rotation.radians == 0.0 {
            include(vector(1.0, 0.0), vector(rx, 0.0));
            include(vector(-1.0, 0.0), vector(-rx, 0.0));
            include(vector(0.0, 1.0), vector(0.0, ry));
            include(vector(0.0, -1.0), vector(0.0, -ry));
        } else {
            let sin_phi = self.sin_phi.to_f64();
            let cos_phi = self.cos_phi.to_f64();
            // x(θ) = cx + rx cos(φ) cos(θ) - ry sin(φ) sin(θ):
            // extrema at unit vectors `±(rx cos φ, -ry sin φ) / hx`.
            let ax = rx * cos_phi;
            let bx = -ry * sin_phi;
            let hx = ax.hypot(bx);
            if hx > 0.0 && hx.is_finite() {
                let qx = vector(ax / hx, bx / hx);
                let dy = sum_of_products(sin_phi, rx * qx.x, cos_phi, ry * qx.y);
                include(qx, vector(hx, dy));
                include(-qx, vector(-hx, -dy));
            }
            // y(θ) = cy + rx sin(φ) cos(θ) + ry cos(φ) sin(θ):
            // extrema at unit vectors `±(rx sin φ, ry cos φ) / hy`.
            let ay = rx * sin_phi;
            let by = ry * cos_phi;
            let hy = ay.hypot(by);
            if hy > 0.0 && hy.is_finite() {
                let qy = vector(ay / hy, by / hy);
                let dx = diff_of_products(cos_phi, rx * qy.x, sin_phi, ry * qy.y);
                include(qy, vector(dx, hy));
                include(-qy, vector(-dx, -hy));
            }
        }

        Box2D::new(point(min_x, min_y), point(max_x, max_y))
    }
}

impl SvgArc {
    /// Returns `true` if this arc degenerates to a straight line (either radius is zero, or endpoints coincide).
    #[must_use]
    #[expect(
        clippy::float_cmp,
        reason = "SVG 1.1 F.6.2 defines exact coincident endpoints (from == to) as a degenerate straight-line arc"
    )]
    pub const fn is_straight_line(&self) -> bool {
        self.radii.x == 0.0
            || self.radii.y == 0.0
            || (self.from.x == self.to.x && self.from.y == self.to.y)
    }

    /// Computes W3C SVG 1.1 Appendix F.6.5–F.6.6 Steps 1–3 (`center`, scaled `radii`, rotation
    /// `sin_phi`/`cos_phi`, and canonical unit-circle endpoints) in ~106-bit [`DoubleDouble`],
    /// returning `None` if radii are zero or non-finite.
    pub(in crate::geom) fn to_double_double_frame(self) -> Option<DoubleDoubleArcFrame> {
        let mut rx = DoubleDouble::from_f64(self.radii.x.abs());
        let mut ry = DoubleDouble::from_f64(self.radii.y.abs());
        if rx == DoubleDouble::ZERO || ry == DoubleDouble::ZERO {
            return None;
        }
        let axis_aligned = self.x_rotation.radians == 0.0;
        let (sin_phi, cos_phi) = if axis_aligned {
            (DoubleDouble::ZERO, DoubleDouble::ONE)
        } else {
            DoubleDouble::from_f64(self.x_rotation.radians).sin_cos()
        };

        let from = Vec2::<DoubleDouble>::from_point(self.from);
        let to = Vec2::<DoubleDouble>::from_point(self.to);
        let mid = from.midpoint(to);

        // Step 1: Compute (x1', y1').
        let half_diff = (from - to).mul_pow2(0.5);
        let (x1p, y1p) = if axis_aligned {
            (half_diff.x, half_diff.y)
        } else {
            (
                cos_phi * half_diff.x + sin_phi * half_diff.y,
                cos_phi * half_diff.y - sin_phi * half_diff.x,
            )
        };

        // F.6.6.3: Ensure radii are large enough, using overflow/underflow-safe `hypot`.
        let ux = x1p / rx;
        let uy = y1p / ry;
        let scale = ux.hypot(uy);
        if scale == DoubleDouble::ZERO || !scale.is_finite() {
            return None;
        }
        // Unit chord direction `(nx, ny) = (ux, uy) / scale` avoids `1 / scale` overflow on
        // subnormal `scale` and directly yields both center offsets and unit-circle endpoints.
        let nx = ux / scale;
        let ny = uy / scale;

        let (cxp, cyp, start_unit, end_unit, cos_half_minor) = if scale >= DoubleDouble::ONE {
            if scale > DoubleDouble::ONE {
                let new_rx = rx * scale;
                let new_ry = ry * scale;
                if !new_rx.is_finite() || !new_ry.is_finite() {
                    return None;
                }
                rx = new_rx;
                ry = new_ry;
            }
            (
                DoubleDouble::ZERO,
                DoubleDouble::ZERO,
                Vec2::new(nx, ny),
                Vec2::new(-nx, -ny),
                0.0,
            )
        } else {
            let sign = if self.flags.large_arc == self.flags.sweep {
                -DoubleDouble::ONE
            } else {
                DoubleDouble::ONE
            };
            let cos_half = ((-scale).add_f64(1.0) * scale.add_f64(1.0)).sqrt();
            let signed_cos_half = sign * cos_half;
            let cx_unit = signed_cos_half * ny;
            let cy_unit = -signed_cos_half * nx;
            (
                rx * cx_unit,
                ry * cy_unit,
                Vec2::new(ux - cx_unit, uy - cy_unit),
                Vec2::new(-ux - cx_unit, -uy - cy_unit),
                cos_half.to_f64(),
            )
        };

        // Step 3: Compute (cx, cy) from (cx', cy') before adding `mid`.
        let center = if axis_aligned {
            mid + Vec2::new(cxp, cyp)
        } else {
            mid + Vec2::new(cos_phi * cxp - sin_phi * cyp, sin_phi * cxp + cos_phi * cyp)
        };
        if !center.x.is_finite() || !center.y.is_finite() {
            return None;
        }

        let sweep_sign = if self.flags.sweep { 1.0 } else { -1.0 };
        let arc_mid = vector(-sweep_sign * ny.to_f64(), sweep_sign * nx.to_f64());

        Some(DoubleDoubleArcFrame {
            center,
            radii: Vec2::new(rx, ry),
            sin_phi,
            cos_phi,
            start_unit,
            end_unit,
            arc_mid,
            cos_half_minor,
            scale,
        })
    }

    /// Converts this SVG endpoint-parameterized arc to [`DoubleDoubleArc`] following W3C SVG 1.1
    /// Appendix F.6.5–F.6.6 in ~106-bit [`DoubleDouble`] to avoid near-semicircle (`1 - scale²`)
    /// and rotated-endpoint cancellation.
    pub(in crate::geom) fn to_double_double_arc(self) -> DoubleDoubleArc {
        let Some(frame) = self.to_double_double_frame() else {
            let rx = DoubleDouble::from_f64(self.radii.x.abs());
            let ry = DoubleDouble::from_f64(self.radii.y.abs());
            let (sin_phi, cos_phi) = if self.x_rotation.radians == 0.0 {
                (DoubleDouble::ZERO, DoubleDouble::ONE)
            } else {
                DoubleDouble::from_f64(self.x_rotation.radians).sin_cos()
            };
            let mid = Vec2::<DoubleDouble>::from_point(self.from)
                .midpoint(Vec2::<DoubleDouble>::from_point(self.to));
            let radii = if rx == DoubleDouble::ZERO || ry == DoubleDouble::ZERO {
                Vec2::new(rx, ry)
            } else {
                Vec2::default()
            };
            return DoubleDoubleArc {
                center: mid,
                radii,
                sin_phi,
                cos_phi,
                start_angle: DoubleDouble::ZERO,
                sweep_angle: DoubleDouble::ZERO,
                x_rotation: self.x_rotation,
                from: self.from,
                to: self.to,
            };
        };

        frame.into_double_double_arc(self)
    }

    /// Fast-path SVG F.6.5 center & radius reconstruction for a minor (`|sweep| < π`),
    /// axis-aligned circular arc (`x_rotation == 0`, `rx == ry`, `!flags.large_arc`),
    /// matching [`Self::to_double_double_arc`] bit-for-bit without computing `atan2` angles.
    #[expect(
        clippy::float_cmp,
        reason = "precondition asserts caller constructed an exact circular arc with radii.x == radii.y"
    )]
    pub(in crate::geom) fn minor_circular_center(self) -> Option<(Point, f64)> {
        debug_assert!(self.x_rotation.radians == 0.0 && self.radii.x == self.radii.y);
        if self.flags.large_arc {
            return None;
        }
        let r = DoubleDouble::from_f64(self.radii.x.abs());
        if r == DoubleDouble::ZERO || !r.is_finite() {
            return None;
        }
        let from = Vec2::<DoubleDouble>::from_point(self.from);
        let to = Vec2::<DoubleDouble>::from_point(self.to);
        let mid = from.midpoint(to);
        let half_diff = (from - to).mul_pow2(0.5);
        let ux = half_diff.x / r;
        let uy = half_diff.y / r;
        let scale = ux.hypot(uy);
        // `scale >= 1` yields a `±π` semicircle (`|sweep| >= π`); `scale == 0` is degenerate.
        if scale == DoubleDouble::ZERO || !scale.is_finite() || scale >= DoubleDouble::ONE {
            return None;
        }
        let sign = if self.flags.sweep {
            DoubleDouble::ONE
        } else {
            -DoubleDouble::ONE
        };
        let nx = ux / scale;
        let ny = uy / scale;
        let signed_cos_half = sign * ((-scale).add_f64(1.0) * scale.add_f64(1.0)).sqrt();
        let cxp = r * (signed_cos_half * ny);
        let cyp = -r * (signed_cos_half * nx);
        let center = (mid + Vec2::new(cxp, cyp)).to_point();
        if !center.x.is_finite() || !center.y.is_finite() {
            return None;
        }
        Some((center, r.to_f64()))
    }

    /// Converts this SVG endpoint-parameterized arc to a center-parameterized [`Arc`]
    /// following W3C SVG 1.1 Appendix F.6.5–F.6.6 in ~106-bit [`DoubleDouble`].
    ///
    /// Note: callers should check [`Self::is_straight_line`] first, since a center-parameterized
    /// [`Arc`] cannot represent a non-zero-length straight line (zero-radius inputs return a
    /// zero-sweep fallback centered at the midpoint).
    #[must_use]
    pub fn to_arc(&self) -> Arc {
        self.to_double_double_arc().to_arc()
    }

    /// Resolves this SVG arc to a [`DoubleDoubleArc`] when it has non-negligible curvature
    /// (`|sweep| >= √ε`, where sagitta is distinguishable from the chord in `f64`), or `None`
    /// if it is a straight line or zero-sagitta chord.
    pub(in crate::geom) fn to_curved_double_double_arc(self) -> Option<DoubleDoubleArc> {
        if self.is_straight_line() {
            return None;
        }
        let frame = self.to_double_double_frame()?;
        if frame.is_zero_sagitta_chord(self.flags.large_arc) {
            return None;
        }
        let exact = frame.into_double_double_arc(self);
        let sweep = exact.sweep_angle.to_f64();
        if sweep.is_finite() && sweep.abs() >= SQRT_EPSILON {
            Some(exact)
        } else {
            None
        }
    }
}

impl ParamCurve for SvgArc {
    #[inline]
    fn start(&self) -> Point {
        self.from
    }

    #[inline]
    fn end(&self) -> Point {
        self.to
    }

    #[expect(
        clippy::float_cmp,
        reason = "exact boundary check for t == 1.0 guarantees sample(1.0) returns self.to bit-identically"
    )]
    fn sample(&self, t: f64) -> Point {
        if t == 0.0 {
            return self.from;
        }
        if t == 1.0 {
            return self.to;
        }
        if let Some(exact) = self.to_curved_double_double_arc() {
            exact.sample(DoubleDouble::from_f64(t)).to_point()
        } else {
            self.baseline().sample(t)
        }
    }

    fn derivative(&self, t: f64) -> Vector {
        if let Some(exact) = self.to_curved_double_double_arc() {
            exact.derivative(DoubleDouble::from_f64(t)).to_vec()
        } else {
            self.baseline().derivative(t)
        }
    }

    #[expect(
        clippy::float_cmp,
        reason = "exact boundary check for t == 1.0 preserves exact self.to join point without trig roundoff"
    )]
    fn split(&self, t: f64) -> (Self, Self) {
        if let Some(exact) = self.to_curved_double_double_arc() {
            let t_dd = DoubleDouble::from_f64(t);
            let sweep1 = exact.sweep_angle * t_dd;
            let sweep2 = exact.sweep_angle - sweep1;
            let join = if t == 0.0 {
                self.from
            } else if t == 1.0 {
                self.to
            } else {
                exact.sample(t_dd).to_point()
            };
            let radii = exact.radii.to_vec();
            let left = Self {
                from: self.from,
                to: join,
                radii,
                x_rotation: self.x_rotation,
                flags: ArcFlags {
                    large_arc: sweep1.abs() >= DoubleDouble::PI,
                    sweep: sweep1 >= DoubleDouble::ZERO,
                },
            };
            let right = Self {
                from: join,
                to: self.to,
                radii,
                x_rotation: self.x_rotation,
                flags: ArcFlags {
                    large_arc: sweep2.abs() >= DoubleDouble::PI,
                    sweep: sweep2 >= DoubleDouble::ZERO,
                },
            };
            (left, right)
        } else {
            let (l, r) = self.baseline().split(t);
            let radii = if self.is_straight_line() {
                Vector::zero()
            } else {
                self.radii
            };
            (
                Self {
                    from: l.from,
                    to: l.to,
                    radii,
                    ..*self
                },
                Self {
                    from: r.from,
                    to: r.to,
                    radii,
                    ..*self
                },
            )
        }
    }

    #[expect(
        clippy::float_cmp,
        reason = "exact boundary check for t_range.end == 1.0 preserves exact self.to without trig roundoff"
    )]
    fn split_range(&self, t_range: Range<f64>) -> Self {
        if let Some(exact) = self.to_curved_double_double_arc() {
            let t0 = DoubleDouble::from_f64(t_range.start);
            let t1 = DoubleDouble::from_f64(t_range.end);
            let sub_sweep = exact.sweep_angle * (t1 - t0);
            let from = if t_range.start == 0.0 {
                self.from
            } else {
                exact.sample(t0).to_point()
            };
            let to = if t_range.end == 1.0 {
                self.to
            } else {
                exact.sample(t1).to_point()
            };
            Self {
                from,
                to,
                radii: exact.radii.to_vec(),
                x_rotation: self.x_rotation,
                flags: ArcFlags {
                    large_arc: sub_sweep.abs() >= DoubleDouble::PI,
                    sweep: sub_sweep >= DoubleDouble::ZERO,
                },
            }
        } else {
            let sub = self.baseline().split_range(t_range);
            Self {
                from: sub.from,
                to: sub.to,
                radii: if self.is_straight_line() {
                    Vector::zero()
                } else {
                    self.radii
                },
                ..*self
            }
        }
    }

    #[inline]
    fn reversed(&self) -> Self {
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
    /// Exact axis-aligned bounding box of the SVG arc using ~106-bit [`DoubleDouble`] F.6.5–F.6.6
    /// center/radii reconstruction and trig-free squared-chord sector checks against the 4 analytic
    /// axis-extremum unit vectors (avoiding `DoubleDouble::atan2` and per-extremum `sin_cos`).
    fn bounding_box(&self) -> Box2D {
        if self.is_straight_line() {
            return self.baseline().bounding_box();
        }
        let Some(frame) = self.to_double_double_frame() else {
            return self.baseline().bounding_box();
        };
        if frame.is_zero_sagitta_chord(self.flags.large_arc) {
            return self.baseline().bounding_box();
        }
        frame.bounding_box(*self)
    }

    /// Fast conservative axis-aligned enclosure via Thales' theorem and the ellipse operator
    /// norm (zero trig, zero `DoubleDouble`):
    /// - For any minor arc (`!large_arc`, including `scale >= 1` semicircles), every point `q` on
    ///   the canonical unit-circle arc satisfies `|q - m_u| ≤ min(scale, 1)` (Thales' theorem),
    ///   so mapping back via `M⁻¹` (operator norm `max(1, scale) · r_max`) gives
    ///   `|P - mid| ≤ scale · r_max ≤ half_chord · (r_max / r_min)`.
    /// - For a major arc (`large_arc`), `|P - mid| ≤ max(2 · r_max, half_chord · (r_max / r_min))`.
    fn fast_bounding_box(&self) -> Box2D {
        if self.is_straight_line() {
            return self.baseline().bounding_box();
        }
        let rx = self.radii.x.abs();
        let ry = self.radii.y.abs();
        if !self.from.x.is_finite()
            || !self.from.y.is_finite()
            || !self.to.x.is_finite()
            || !self.to.y.is_finite()
            || !rx.is_finite()
            || !ry.is_finite()
            || !self.x_rotation.radians.is_finite()
        {
            return self.bounding_box();
        }
        let half_chord = 0.5 * (self.to - self.from).length();
        let (r_min, r_max) = if rx <= ry { (rx, ry) } else { (ry, rx) };
        #[expect(
            clippy::float_cmp,
            reason = "exact r_min == r_max skips unnecessary ratio division on circular arcs; unequal values fall through safely"
        )]
        let scaled_est = if r_min == r_max {
            half_chord
        } else {
            let ratio = half_chord / r_min;
            if ratio.is_finite() {
                ratio * r_max
            } else {
                half_chord * (r_max / r_min)
            }
        };
        let raw_bound = if self.flags.large_arc {
            (2.0 * r_max).max(scaled_est)
        } else {
            scaled_est
        };
        let coord_scale = self.from.max_abs().max(self.to.max_abs());
        // Absorb `<= 3.6·ε` relative scaling error plus `<= 0.5·ε·coord_scale` midpoint rounding
        // and final `mid ± bound` rounding (`PAIR_ROUNDOFF_EPSILON = 8·ε`).
        let bound = raw_bound * (1.0 + PAIR_ROUNDOFF_EPSILON) + PAIR_ROUNDOFF_EPSILON * coord_scale;
        let mid = self.from.lerp(self.to, 0.5);
        let min_pt = point(mid.x - bound, mid.y - bound)
            .min(self.from)
            .min(self.to);
        let max_pt = point(mid.x + bound, mid.y + bound)
            .max(self.from)
            .max(self.to);
        if min_pt.x.is_finite()
            && min_pt.y.is_finite()
            && max_pt.x.is_finite()
            && max_pt.y.is_finite()
        {
            Box2D::new(min_pt, max_pt)
        } else {
            self.bounding_box()
        }
    }
}

impl Transformable for Arc {
    /// Applies an affine transformation to this center-parameterized arc using Blinn's direct
    /// 2×2 SVD (preserving full `2π` ellipses, negative radii, reflections, and shears).
    fn transformed(&self, transform: &Transform) -> Self {
        let center = transform.transform_point(self.center);
        let [a, b, c, d, _tx, _ty] = transform.to_array();
        #[expect(
            clippy::float_cmp,
            reason = "pure-translation fast path requires exact identity linear matrix; any perturbed matrix falls through to Blinn SVD"
        )]
        if a == 1.0 && b == 0.0 && c == 0.0 && d == 1.0 {
            return Self {
                center,
                radii: self.radii,
                start_angle: self.start_angle,
                sweep_angle: self.sweep_angle,
                x_rotation: self.x_rotation,
            };
        }
        let svd = blinn_svd(self.radii, self.x_rotation, a, b, c, d);
        let (start_angle, sweep_angle) = if svd.reflect {
            (svd.angle_offset - self.start_angle, -self.sweep_angle)
        } else {
            (self.start_angle + svd.angle_offset, self.sweep_angle)
        };
        Self {
            center,
            radii: svd.radii,
            start_angle,
            sweep_angle,
            x_rotation: svd.x_rotation,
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
        #[expect(
            clippy::float_cmp,
            reason = "pure-translation fast path requires exact identity linear matrix; any perturbed matrix falls through to Blinn SVD"
        )]
        if a == 1.0 && b == 0.0 && c == 0.0 && d == 1.0 {
            return Self {
                from,
                to,
                radii: self.radii,
                x_rotation: self.x_rotation,
                flags: self.flags,
            };
        }
        let svd = blinn_svd(self.radii, self.x_rotation, a, b, c, d);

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
            radii: svd.radii,
            x_rotation: svd.x_rotation,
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

/// Result of Blinn's direct 2×2 SVD on `M = T · R(φ) · diag(rx, ry)`:
/// satisfies `M · [cos θ, sin θ]^T = R(x_rotation) · diag(radii) · [cos θ', sin θ']^T`
/// where `θ' = angle_offset - θ` when `reflect` is `true`, and `θ' = θ + angle_offset` otherwise.
struct BlinnSvd {
    x_rotation: Angle,
    radii: Vector,
    angle_offset: Angle,
    reflect: bool,
}

/// Blinn's direct 2×2 SVD for affine-transformed ellipse axes and phase angle in ~106-bit
/// [`DoubleDouble`].
fn blinn_svd(radii: Vector, x_rotation: Angle, a: f64, b: f64, c: f64, d: f64) -> BlinnSvd {
    let (sin, cos) = DoubleDouble::unit_sin_cos(x_rotation.radians);
    let (a, b, c, d) = (
        DoubleDouble::from_f64(a),
        DoubleDouble::from_f64(b),
        DoubleDouble::from_f64(c),
        DoubleDouble::from_f64(d),
    );
    let rx = DoubleDouble::from_f64(radii.x);
    let ry = DoubleDouble::from_f64(radii.y);

    // Linear map `M = [[m00, m01], [m10, m11]]`.
    let m00 = rx * (a * cos + c * sin);
    let m10 = rx * (b * cos + d * sin);
    let m01 = ry * (c * cos - a * sin);
    let m11 = ry * (d * cos - b * sin);

    // Blinn's 2×2 SVD.
    let sym_diag = m00.midpoint(m11);
    let anti_diag = m00.midpoint(-m11);
    let sym_off = m10.midpoint(m01);
    let anti_off = m10.midpoint(-m01);

    let rot_norm = sym_diag.hypot(anti_off);
    let refl_norm = anti_diag.hypot(sym_off);
    let s1 = rot_norm + refl_norm;

    if !s1.is_finite() || s1 == DoubleDouble::ZERO {
        return BlinnSvd {
            x_rotation: Angle::zero(),
            radii: Vector::zero(),
            angle_offset: Angle::zero(),
            reflect: false,
        };
    }

    // Exact singular-value product identity: `s1 * s2 = |det(M)| = |det(T)| · |rx| · |ry|`
    // since `det(R(φ)) == 1` identically, avoiding trig cancellation in `m00*m11 - m10*m01`
    // and subnormal `1 / s1` fallback to cancelling `rot_norm - refl_norm`.
    let t_scale = a.abs().max(b.abs()).max(c.abs()).max(d.abs());
    let det_t_scaled = if t_scale == DoubleDouble::ZERO || !t_scale.is_finite() {
        DoubleDouble::ZERO
    } else {
        (a / t_scale) * (d / t_scale) - (b / t_scale) * (c / t_scale)
    };
    let reflect = (det_t_scaled < DoubleDouble::ZERO) ^ ((radii.x < 0.0) != (radii.y < 0.0));
    let s2 = if radii.x == 0.0 || radii.y == 0.0 || det_t_scaled == DoubleDouble::ZERO {
        DoubleDouble::ZERO
    } else {
        let det_n = det_t_scaled.abs();
        let rx_abs = rx.abs();
        let ry_abs = ry.abs();
        let (r_big, r_small) = if rx_abs >= ry_abs {
            (rx_abs, ry_abs)
        } else {
            (ry_abs, rx_abs)
        };
        let cand = (((r_big / s1) * t_scale) * (r_small * t_scale)) * det_n;
        if cand.is_finite() {
            cand
        } else {
            (rot_norm - refl_norm).abs()
        }
    };

    let theta_rot = anti_off.to_f64().atan2(sym_diag.to_f64());
    let theta_refl = sym_off.to_f64().atan2(anti_diag.to_f64());

    // Check if the image is (almost) a circle, matching `Arc::is_circular()`.
    if (s1 - s2).abs() <= DoubleDouble::from_f64(CIRCLE_SNAP_REL_TOL) * s1 {
        let angle_offset = if reflect {
            Angle::radians(theta_refl)
        } else {
            Angle::radians(theta_rot)
        };
        BlinnSvd {
            x_rotation: Angle::zero(),
            radii: Vector::splat(rot_norm.hypot(refl_norm).to_f64()),
            angle_offset,
            reflect,
        }
    } else {
        let ax = f64::midpoint(theta_refl, theta_rot);
        let in_ang = 0.5 * (theta_refl - theta_rot);
        BlinnSvd {
            x_rotation: Angle::radians(ax),
            radii: vector(s1.to_f64(), s2.to_f64()),
            angle_offset: Angle::radians(if reflect { in_ang } else { -in_ang }),
            reflect,
        }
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
        let p_rev = arc_svg.reversed().sample(t);
        let p_orig = arc_svg.sample(1.0 - t);
        assert!(
            (p_rev - p_orig).length() <= 1e-8 * scale,
            "SvgArc::reversed sample mismatch at t={t}: p_rev={p_rev:?}, p_orig={p_orig:?}"
        );

        // `Arc::is_circular()` must be symmetric under swapping `rx` and `ry`.
        let arc = arc_svg.to_arc();
        let swapped = super::Arc {
            radii: crate::geom::primitives::vector(arc.radii.y, arc.radii.x),
            ..arc
        };
        assert_eq!(arc.is_circular(), swapped.is_circular());

        // Nearly-full `large_arc = true` arc whose endpoints collide to identical `atan2` angles
        // in `f64` (`chord ~ 10^[-17..-15] * r`) must preserve full `±TAU` sweep and reversal.
        let r_full = tc.draw(coord(1.0, 1e3));
        let chord_eps = r_full * 10.0_f64.powf(tc.draw(coord(-17.5, -15.0)));
        let sweep_flag = tc.draw(hegel::generators::booleans());
        let nearly_full = super::SvgArc {
            from: Point::new(r_full, 0.0),
            to: Point::new(r_full, chord_eps.max(r_full * f64::EPSILON)),
            radii: crate::geom::primitives::vector(r_full, r_full),
            x_rotation: crate::geom::primitives::Angle::zero(),
            flags: super::ArcFlags {
                large_arc: true,
                sweep: sweep_flag,
            },
        };
        let full_arc = nearly_full.to_arc();
        assert!(
            (full_arc.sweep_angle.radians.abs() - core::f64::consts::TAU).abs() <= 1e-12,
            "nearly-full large_arc sweep drifted: {full_arc:?}"
        );
        assert_eq!(full_arc.sweep_angle.radians.is_sign_positive(), sweep_flag);
        assert_eq!(nearly_full.reversed().reversed(), nearly_full);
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
        assert!((upscaled.start() - undersized.from).length() <= 1e-12);
        assert!((upscaled.end() - undersized.to).length() <= 1e-12);
        let arc = zero_r.to_arc();
        assert_eq!(arc.center, point(3.0, 4.0));
        assert_eq!(arc.sweep_angle, Angle::zero());
    }
}
