//! Exact Bézier–Bézier intersections via Bézout resultant implicitization and Bernstein-basis
//! root isolation (Sederberg, Anderson & Goldman 1984; Farouki & Rajan 1987–1988).
//!
//! - `Quad × Quad` → 2×2 Bézout resultant → degree-4 Bernstein polynomial on `[0, 1]`
//! - `Quad × Cubic` → 2×2 Bézout resultant → degree-6 Bernstein polynomial on `[0, 1]`
//! - `Cubic × Cubic` → 3×3 Bézout resultant → degree-9 Bernstein polynomial on `[0, 1]`
//!
//! All curve pairs are normalized into `[-1, 1]²` prior to implicitization, eliminating
//! coordinate-magnitude ULP loss, 2D subdivision, and recursion-budget heuristics.
//!
//! Further reading:
//! - <https://en.wikipedia.org/wiki/B%C3%A9zout_matrix>
//! - <https://en.wikipedia.org/wiki/Resultant>
//! - <https://en.wikipedia.org/wiki/Implicitization>

use smallvec::{SmallVec, smallvec};

use super::{Intersections, clean_intersections, cmp_points};
use crate::geom::{
    EPS_POW_1_4, EPS_POW_2_3, EPS_POW_3_4, PAIR_ROUNDOFF_EPSILON, SQRT_EPSILON,
    curves::{
        CubicBezierSegment, LineSegment, QuadraticBezierSegment, polish_curve_pair,
        polish_curve_pair_with_deriv,
        roots::{
            bernstein_add, bernstein_elevate, bernstein_mul, bernstein_scale, bernstein_sub,
            solve_bernstein_non_crossing_extrema, solve_bernstein_on_unit_interval, solve_cubic_on,
            solve_quadratic,
        },
    },
    primitives::{Box2D, DoubleDouble, Point, Scalar, Vec2, Vector},
    traits::{BoundingBox, ParamCurve, Transformable},
};

/// Parameter margin around `[0, 1]` for candidate roots before Levenberg–Marquardt polishing (`ε^(1/4)`).
const CANDIDATE_PARAM_MARGIN: f64 = EPS_POW_1_4;

/// Relative threshold for detecting degenerate (collinear or coincident) Bézout determinants
/// in normalized `[-1, 1]²` coordinates (`ε^(3/4) ≈ 1.8e-12`).
const BEZOUT_DEGENERATE_TOL: f64 = EPS_POW_3_4;

/// Worst-case ~106-bit Bernstein Bézout resultant cancellation noise floor (`256·ε_dd`).
const BEZOUT_RESULTANT_ROUNDOFF: DoubleDouble = DoubleDouble::EPSILON.mul_pow2(256.0);

/// Classifies a normalized Bézier segment as either collinear (with its dominant direction
/// vector for direct line-curve intersection) or curved (with its cross-product conditioning
/// scale for choosing which curve to implicitize).
#[derive(Copy, Clone)]
pub(super) enum CurveShape {
    Collinear(Vector),
    Curved(f64),
}

/// Returns `true` when `rhs` should be the implicitized/collinear curve instead of `lhs`:
/// collinear curves always take the exact line-curve fast path; otherwise the better-conditioned
/// (more strongly curved) segment is implicitized, breaking exact conditioning ties canonically
/// by control points so `a ∩ b == swap(b ∩ a)` holds identically.
fn prefer_rhs_for_implicitization<C1: BezierCurve, C2: BezierCurve>(
    lhs: CurveShape,
    rhs: CurveShape,
    raw1: &C1,
    raw2: &C2,
) -> bool {
    match (lhs, rhs) {
        (CurveShape::Collinear(d1), CurveShape::Collinear(d2)) => {
            match d2.square_length().total_cmp(&d1.square_length()) {
                core::cmp::Ordering::Greater => true,
                core::cmp::Ordering::Less => false,
                core::cmp::Ordering::Equal => {
                    cmp_points(&raw1.control_points(), &raw2.control_points()).is_lt()
                }
            }
        }
        (CurveShape::Collinear(_), _) => false,
        (_, CurveShape::Collinear(_)) => true,
        (CurveShape::Curved(k1), CurveShape::Curved(k2)) => match k2.total_cmp(&k1) {
            core::cmp::Ordering::Greater => true,
            core::cmp::Ordering::Less => false,
            core::cmp::Ordering::Equal => {
                cmp_points(&raw1.control_points(), &raw2.control_points()).is_lt()
            }
        },
    }
}

/// Power-basis representation `∑_{k=0}^{N-1} c_k · t^k` of a degree-`(N - 1)` Bézier curve
/// (`N = 3` for quadratic, `N = 4` for cubic) generic over [`Scalar`] (`f64` or [`DoubleDouble`]).
#[derive(Copy, Clone)]
struct MonomialCurve<S, const N: usize>([Vec2<S>; N]);

impl<S: Scalar, const N: usize> MonomialCurve<S, N> {
    #[inline]
    fn eval(&self, t: S) -> Vec2<S> {
        let mut acc = Vec2::<S>::default();
        for &c in self.0.iter().rev() {
            acc = Vec2::new(acc.x.mul_add(t, c.x), acc.y.mul_add(t, c.y));
        }
        acc
    }

    fn params_at_point(&self, target: Vec2<S>) -> SmallVec<[f64; 6]> {
        let Some((&c0_pt, higher)) = self.0.split_first() else {
            return SmallVec::new();
        };
        let c0 = c0_pt - target;
        let x_norm = higher.iter().map(|c| c.x.abs()).fold(S::ZERO, S::max);
        let y_norm = higher.iter().map(|c| c.y.abs()).fold(S::ZERO, S::max);
        let max_norm = x_norm.max(y_norm);
        if max_norm == S::ZERO {
            return SmallVec::new();
        }
        let thresh = S::from_f64(f64::DEGENERATE_COEFF_TOL) * max_norm;
        let lo = S::from_f64(-CANDIDATE_PARAM_MARGIN);
        let hi = S::from_f64(1.0 + CANDIDATE_PARAM_MARGIN);
        let mut raw = SmallVec::<[S; 6]>::new();
        let mut solve_axis = |extract: fn(Vec2<S>) -> S| match higher {
            [c1, c2] => {
                let a = extract(*c2);
                let b = extract(*c1);
                let c = extract(c0);
                raw.extend(solve_quadratic(a, b, c));
                // Also include the parabola vertex when it nearly hits zero so a 1-ULP
                // perturbation pushing `disc < 0` on a double-root apex never drops the seed.
                if a.abs() > thresh {
                    let v = -b / a.mul_pow2(2.0);
                    if v >= lo && v <= hi {
                        let val = a.mul_add(v, b).mul_add(v, c).abs();
                        if val <= S::from_f64(CANDIDATE_PARAM_MARGIN) * max_norm {
                            raw.push(v);
                        }
                    }
                }
            }
            [c1, c2, c3] => {
                let a = extract(*c3);
                let b = extract(*c2);
                let c = extract(*c1);
                let d = extract(c0);
                raw.extend(solve_cubic_on(a, b, c, d, lo, hi));
                // Also include near-zero coordinate extrema so `f64`-perturbed cusps or
                // tangential extrema never drop seeds due to negative local discriminants.
                for ext in solve_quadratic(a.mul_f64(3.0), b.mul_pow2(2.0), c) {
                    if ext >= lo && ext <= hi {
                        let val = a.mul_add(ext, b).mul_add(ext, c).mul_add(ext, d).abs();
                        if val <= S::from_f64(CANDIDATE_PARAM_MARGIN) * max_norm {
                            raw.push(ext);
                        }
                    }
                }
            }
            _ => {}
        };
        if x_norm > thresh {
            solve_axis(|v| v.x);
        }
        if y_norm > thresh {
            solve_axis(|v| v.y);
        }
        filter_and_dedup_params(|t| self.eval(t), target, raw)
    }
}

impl<const N: usize> MonomialCurve<f64, N> {
    /// Classifies a normalized `[-1, 1]²` curve as collinear (with its dominant tangent/chord
    /// direction) or curved (with its largest cross-product conditioning scale).
    fn shape(&self) -> CurveShape {
        let &[_, ref higher @ ..] = self.0.as_slice() else {
            return CurveShape::Collinear(Vector::zero());
        };
        let &[first, ref rest @ ..] = higher else {
            return CurveShape::Collinear(Vector::zero());
        };
        let mut max_cross = 0.0_f64;
        for (i, &ci) in higher.iter().enumerate() {
            for &cj in higher.iter().skip(i + 1) {
                max_cross = max_cross.max(cj.cross(ci).abs());
            }
        }
        let poly_scale = higher.iter().map(|c| c.length()).fold(0.0_f64, f64::max);
        if max_cross <= BEZOUT_DEGENERATE_TOL * poly_scale * poly_scale.max(BEZOUT_DEGENERATE_TOL) {
            let dir = rest
                .iter()
                .copied()
                .fold(first, |best, v| {
                    if v.square_length().total_cmp(&best.square_length()).is_lt() {
                        best
                    } else {
                        v
                    }
                })
                .to_vec();
            CurveShape::Collinear(dir)
        } else {
            CurveShape::Curved(max_cross)
        }
    }
}

impl<S: Scalar> MonomialCurve<S, 3> {
    fn from_ctrl(&[p0, p1, p2]: &[Vec2<S>; 3]) -> Self {
        Self([p0, (p1 - p0).mul_pow2(2.0), (p0 - p1) + (p2 - p1)])
    }

    #[inline]
    fn from_qbs(q: &QuadraticBezierSegment) -> Self {
        let p0 = Vec2::from_point(q.from);
        let p1 = Vec2::from_point(q.ctrl);
        let p2 = Vec2::from_point(q.to);
        Self([p0, (p1 - p0).mul_pow2(2.0), (p0 - p1) + (p2 - p1)])
    }
}

impl<S: Scalar> MonomialCurve<S, 4> {
    fn from_ctrl(&[p0, p1, p2, p3]: &[Vec2<S>; 4]) -> Self {
        Self([
            p0,
            (p1 - p0).mul_f64(3.0),
            ((p0 - p1) + (p2 - p1)).mul_f64(3.0),
            (p3 - p0) + (p1 - p2).mul_f64(3.0),
        ])
    }

    #[inline]
    fn from_cbs(c: &CubicBezierSegment) -> Self {
        let p0 = Vec2::from_point(c.from);
        let p1 = Vec2::from_point(c.ctrl1);
        let p2 = Vec2::from_point(c.ctrl2);
        let p3 = Vec2::from_point(c.to);
        Self([
            p0,
            (p1 - p0).mul_f64(3.0),
            ((p0 - p1) + (p2 - p1)).mul_f64(3.0),
            (p3 - p0) + (p1 - p2).mul_f64(3.0),
        ])
    }

    #[inline]
    fn truncate_to_quadratic(self) -> MonomialCurve<S, 3> {
        let [c0, c1, c2, _] = self.0;
        MonomialCurve([c0, c1, c2])
    }
}

/// Internal abstraction unifying quadratic (degree 2) and cubic (degree 3) Bézier segments
/// across line, arc, and Bézier–Bézier intersection routines.
pub(super) trait BezierCurve:
    ParamCurve + Transformable + BoundingBox + Intersections<LineSegment> + Copy
{
    /// Polynomial degree (`2` for quadratic, `3` for cubic).
    const DEGREE: usize;

    /// Control polygon points in Bernstein order (`len == DEGREE + 1`).
    fn control_points(&self) -> SmallVec<[Point; 4]>;

    /// Maps control points into a typed ~106-bit [`DoubleDouble`] control polygon.
    fn map_dd_ctrl(&self, f: impl Fn(Point) -> Vec2<DoubleDouble>) -> DdBezierCtrl;

    /// Applies `f` to every control point (preserving exact subtraction-before-scale order).
    fn map_points(&self, f: impl Fn(Point) -> Point) -> Self;

    /// Solves the scalar signed-distance polynomial `(self(t) - origin) · normal = 0`.
    fn solve_signed_distance(&self, origin: Point, normal: Vector) -> SmallVec<[f64; 3]>;

    /// Solves for all parameters `t` where `self(t) == target` (in normalized coordinates).
    fn params_at_point(&self, target: Point) -> SmallVec<[f64; 6]>;

    /// Classifies a normalized curve as collinear (with its line direction) or curved.
    fn shape(&self) -> CurveShape;
}

impl BezierCurve for QuadraticBezierSegment {
    const DEGREE: usize = 2;

    fn control_points(&self) -> SmallVec<[Point; 4]> {
        smallvec![self.from, self.ctrl, self.to]
    }

    fn map_dd_ctrl(&self, f: impl Fn(Point) -> Vec2<DoubleDouble>) -> DdBezierCtrl {
        DdBezierCtrl::Quad([f(self.from), f(self.ctrl), f(self.to)])
    }

    fn map_points(&self, f: impl Fn(Point) -> Point) -> Self {
        Self {
            from: f(self.from),
            ctrl: f(self.ctrl),
            to: f(self.to),
        }
    }

    fn solve_signed_distance(&self, origin: Point, normal: Vector) -> SmallVec<[f64; 3]> {
        let d0 = (self.from - origin).dot(normal);
        let d1 = (self.ctrl - origin).dot(normal);
        let d2 = (self.to - origin).dot(normal);
        // d(t) = ((d2 - d1) - (d1 - d0))*t^2 + 2*(d1 - d0)*t + d0
        let dd0 = d1 - d0;
        let dd1 = d2 - d1;
        let a = dd1 - dd0;
        let mut roots: SmallVec<[f64; 3]> = solve_quadratic(a, 2.0 * dd0, d0).into_iter().collect();
        // When `disc < 0` due to O(ULP · coord_scale) input quantization at a near-tangency
        // far from the origin (`coord_scale >> extent`), `solve_quadratic` returns no roots;
        // seed the parabola vertex `t_v = -b / (2a) = -dd0 / a` so `filter_line_segment_roots`
        // tests its true Euclidean distance against `residual_tol`.
        if roots.is_empty() && a != 0.0 {
            let t_v = -dd0 / a;
            if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_v) {
                roots.push(t_v);
            }
        }
        roots
    }

    fn params_at_point(&self, target: Point) -> SmallVec<[f64; 6]> {
        MonomialCurve::<f64, 3>::from_qbs(self).params_at_point(Vec2::from_point(target))
    }

    fn shape(&self) -> CurveShape {
        MonomialCurve::<f64, 3>::from_qbs(self).shape()
    }
}

impl BezierCurve for CubicBezierSegment {
    const DEGREE: usize = 3;

    fn control_points(&self) -> SmallVec<[Point; 4]> {
        smallvec![self.from, self.ctrl1, self.ctrl2, self.to]
    }

    fn map_dd_ctrl(&self, f: impl Fn(Point) -> Vec2<DoubleDouble>) -> DdBezierCtrl {
        DdBezierCtrl::Cubic([f(self.from), f(self.ctrl1), f(self.ctrl2), f(self.to)])
    }

    fn map_points(&self, f: impl Fn(Point) -> Point) -> Self {
        Self {
            from: f(self.from),
            ctrl1: f(self.ctrl1),
            ctrl2: f(self.ctrl2),
            to: f(self.to),
        }
    }

    fn solve_signed_distance(&self, origin: Point, normal: Vector) -> SmallVec<[f64; 3]> {
        let d0 = (self.from - origin).dot(normal);
        let d1 = (self.ctrl1 - origin).dot(normal);
        let d2 = (self.ctrl2 - origin).dot(normal);
        let d3 = (self.to - origin).dot(normal);
        let dd0 = d1 - d0;
        let dd1 = d2 - d1;
        let dd2 = d3 - d2;
        let a = (dd2 - dd1) - (dd1 - dd0);
        let b = 3.0 * (dd1 - dd0);
        let c = 3.0 * dd0;
        let roots = solve_cubic_on(
            a,
            b,
            c,
            d0,
            -CANDIDATE_PARAM_MARGIN,
            1.0 + CANDIDATE_PARAM_MARGIN,
        );
        // Include non-crossing local extrema (`d(t)` and `d''(t)` sharing sign, where `d(t)`
        // approaches the line and turns back without crossing) so a near-tangency pushed off
        // zero by O(ULP · coord_scale) input quantization at `coord_scale >> extent` is still
        // verified against `residual_tol` by `filter_line_segment_roots`.
        let non_crossing_extrema =
            solve_quadratic(3.0 * a, 2.0 * b, c)
                .into_iter()
                .filter(|&t_ext| {
                    if !(-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_ext) {
                        return false;
                    }
                    let d_val = a.mul_add(t_ext, b).mul_add(t_ext, c).mul_add(t_ext, d0);
                    let d_dd = (6.0 * a).mul_add(t_ext, 2.0 * b);
                    (d_val > 0.0 && d_dd > 0.0) || (d_val < 0.0 && d_dd < 0.0)
                });
        roots.into_iter().chain(non_crossing_extrema).collect()
    }

    fn params_at_point(&self, target: Point) -> SmallVec<[f64; 6]> {
        MonomialCurve::<f64, 4>::from_cbs(self).params_at_point(Vec2::from_point(target))
    }

    fn shape(&self) -> CurveShape {
        MonomialCurve::<f64, 4>::from_cbs(self).shape()
    }
}

/// Typed ~106-bit [`DoubleDouble`] control polygon of a quadratic (`3` points) or cubic (`4`
/// points) Bézier curve, making short or empty control polygons unrepresentable.
#[derive(Clone, Copy)]
pub(super) enum DdBezierCtrl {
    Quad([Vec2<DoubleDouble>; 3]),
    Cubic([Vec2<DoubleDouble>; 4]),
}

impl DdBezierCtrl {
    #[inline]
    pub(super) fn as_slice(&self) -> &[Vec2<DoubleDouble>] {
        match self {
            Self::Quad(pts) => pts,
            Self::Cubic(pts) => pts,
        }
    }

    #[inline]
    pub(super) fn start(&self) -> Vec2<DoubleDouble> {
        match *self {
            Self::Quad([p0, ..]) | Self::Cubic([p0, ..]) => p0,
        }
    }

    #[inline]
    pub(super) fn end(&self) -> Vec2<DoubleDouble> {
        match *self {
            Self::Quad([.., pn]) | Self::Cubic([.., pn]) => pn,
        }
    }

    #[inline]
    fn degree_u32(&self) -> u32 {
        match self {
            Self::Quad(_) => 2,
            Self::Cubic(_) => 3,
        }
    }

    /// Evaluates this Bézier curve at `t` in ~106-bit [`DoubleDouble`] via de Casteljau,
    /// hoisting `1 - t` once across all interpolation levels.
    pub(super) fn eval(&self, t: DoubleDouble) -> Vec2<DoubleDouble> {
        if t == DoubleDouble::ZERO {
            return self.start();
        }
        if t == DoubleDouble::ONE {
            return self.end();
        }
        let one_minus_t = DoubleDouble::ONE - t;
        match *self {
            Self::Quad([p0, p1, p2]) => {
                let a = p0.lerp_with_complement(p1, t, one_minus_t);
                let b = p1.lerp_with_complement(p2, t, one_minus_t);
                a.lerp_with_complement(b, t, one_minus_t)
            }
            Self::Cubic([p0, p1, p2, p3]) => {
                let a0 = p0.lerp_with_complement(p1, t, one_minus_t);
                let a1 = p1.lerp_with_complement(p2, t, one_minus_t);
                let a2 = p2.lerp_with_complement(p3, t, one_minus_t);
                let b0 = a0.lerp_with_complement(a1, t, one_minus_t);
                let b1 = a1.lerp_with_complement(a2, t, one_minus_t);
                b0.lerp_with_complement(b1, t, one_minus_t)
            }
        }
    }

    /// Evaluates both position `B(t)` and parametric derivative `B'(t)` of this Bézier curve
    /// in ~106-bit [`DoubleDouble`] in a single de Casteljau triangle.
    pub(super) fn eval_and_deriv(
        &self,
        t: DoubleDouble,
    ) -> (Vec2<DoubleDouble>, Vec2<DoubleDouble>) {
        let one_minus_t = DoubleDouble::ONE - t;
        match *self {
            Self::Quad([p0, p1, p2]) => {
                if t == DoubleDouble::ZERO {
                    return (p0, (p1 - p0).mul_pow2(2.0));
                }
                if t == DoubleDouble::ONE {
                    return (p2, (p2 - p1).mul_pow2(2.0));
                }
                let a = p0.lerp_with_complement(p1, t, one_minus_t);
                let b = p1.lerp_with_complement(p2, t, one_minus_t);
                (
                    a.lerp_with_complement(b, t, one_minus_t),
                    (b - a).mul_pow2(2.0),
                )
            }
            Self::Cubic([p0, p1, p2, p3]) => {
                if t == DoubleDouble::ZERO {
                    return (p0, (p1 - p0).mul_f64(3.0));
                }
                if t == DoubleDouble::ONE {
                    return (p3, (p3 - p2).mul_f64(3.0));
                }
                let a0 = p0.lerp_with_complement(p1, t, one_minus_t);
                let a1 = p1.lerp_with_complement(p2, t, one_minus_t);
                let a2 = p2.lerp_with_complement(p3, t, one_minus_t);
                let b0 = a0.lerp_with_complement(a1, t, one_minus_t);
                let b1 = a1.lerp_with_complement(a2, t, one_minus_t);
                (
                    b0.lerp_with_complement(b1, t, one_minus_t),
                    (b1 - b0).mul_f64(3.0),
                )
            }
        }
    }

    /// Exact de Casteljau halving of this control polygon at `t = 0.5`.
    pub(super) fn split_half(&self) -> (Self, Self) {
        match *self {
            Self::Quad([p0, p1, p2]) => {
                let m01 = p0.midpoint(p1);
                let m12 = p1.midpoint(p2);
                let m012 = m01.midpoint(m12);
                (Self::Quad([p0, m01, m012]), Self::Quad([m012, m12, p2]))
            }
            Self::Cubic([p0, p1, p2, p3]) => {
                let m01 = p0.midpoint(p1);
                let m12 = p1.midpoint(p2);
                let m23 = p2.midpoint(p3);
                let m012 = m01.midpoint(m12);
                let m123 = m12.midpoint(m23);
                let m0123 = m012.midpoint(m123);
                (
                    Self::Cubic([p0, m01, m012, m0123]),
                    Self::Cubic([m0123, m123, m23, p3]),
                )
            }
        }
    }

    fn params_at_point(&self, target: Vec2<DoubleDouble>) -> SmallVec<[f64; 6]> {
        match self {
            Self::Quad(pts) => {
                MonomialCurve::<DoubleDouble, 3>::from_ctrl(pts).params_at_point(target)
            }
            Self::Cubic(pts) => {
                MonomialCurve::<DoubleDouble, 4>::from_ctrl(pts).params_at_point(target)
            }
        }
    }

    /// Returns the two real parameters `(s1, s2) ∈ ℝ²` of the unique crunode (double point) of
    /// a planar rational cubic via Loop & Blinn (2005), or `None` if this is a quadratic or has
    /// no real self-intersection (serpentine, cusp, or degenerate).
    fn cubic_crunode_params(&self) -> Option<(f64, f64)> {
        let Self::Cubic([p0, p1, p2, p3]) = *self else {
            return None;
        };
        let d0 = p1 - p0;
        let d1 = p2 - p1;
        let d2 = p3 - p2;
        let c0 = d0.cross(d1);
        let c1 = d0.cross(d2);
        let c2 = d1.cross(d2);
        let c_scale = c0.abs().max(c1.abs()).max(c2.abs());
        if c_scale == DoubleDouble::ZERO || !c_scale.is_finite() {
            return None;
        }
        let inv_c = DoubleDouble::ONE / c_scale;
        let (u0, u1, u2) = if inv_c.is_finite() {
            (c0 * inv_c, c1 * inv_c, c2 * inv_c)
        } else {
            (c0 / c_scale, c1 / c_scale, c2 / c_scale)
        };
        let u_d = (u0 + u2) - u1;
        if u_d.abs() <= <DoubleDouble as Scalar>::DEGENERATE_COEFF_TOL {
            return None;
        }
        let disc_num = u0.mul_pow2(4.0) * u2 - u1 * u1;
        if disc_num <= DoubleDouble::ZERO || !disc_num.is_finite() {
            return None;
        }
        let mid = (u0.mul_pow2(2.0) - u1) / u_d.mul_pow2(2.0);
        let half_diff = (DoubleDouble::from_f64(3.0) * disc_num).sqrt() / u_d.abs().mul_pow2(2.0);
        let s1 = (mid - half_diff).to_f64();
        let s2 = (mid + half_diff).to_f64();
        (s1.is_finite() && s2.is_finite()).then_some((s1, s2))
    }
}

/// Filters out spurious other-branch roots whose 2D distance to `target` exceeds the pre-polish
/// displacement scale (`CANDIDATE_PARAM_MARGIN` on normalized `[-1, 1]²` curves with `O(1)` speed),
/// and deduplicates remaining candidates from both coordinate axes within `S::UNIT_DEDUP_TOL`.
fn filter_and_dedup_params<S: Scalar>(
    eval: impl Fn(S) -> Vec2<S>,
    target: Vec2<S>,
    raw: SmallVec<[S; 6]>,
) -> SmallVec<[f64; 6]> {
    let max_err_sq = S::from_f64(CANDIDATE_PARAM_MARGIN * CANDIDATE_PARAM_MARGIN);
    let dedup = S::UNIT_DEDUP_TOL;
    let mut out = SmallVec::<[S; 6]>::new();
    for t in raw {
        if !t.is_finite() {
            continue;
        }
        let err_sq = (eval(t) - target).square_length();
        if err_sq > max_err_sq {
            continue;
        }
        if let Some(existing) = out.iter_mut().find(|&&mut e| (e - t).abs() <= dedup) {
            let existing_err_sq = (eval(*existing) - target).square_length();
            if err_sq < existing_err_sq {
                *existing = t;
            }
        } else {
            out.push(t);
        }
    }
    out.into_iter().map(S::to_f64).collect()
}

#[inline]
fn point_in_box_with_margin(b: Box2D, p: Point, margin: f64) -> bool {
    p.x >= b.min.x - margin
        && p.x <= b.max.x + margin
        && p.y >= b.min.y - margin
        && p.y <= b.max.y + margin
}

/// Affine normalization mapping a pair of curves into `[-1, 1]²` (preserving parameter values),
/// supporting `f64` curve mapping and exact ~106-bit [`DoubleDouble`] control-polygon mapping.
struct UnitBoxFrame {
    union_min: Point,
    union_max: Point,
    origin: Point,
    extent: f64,
    inv_scale: f64,
    /// World-space `8ε · coord_scale` roundoff mapped into normalized `[-1, 1]²` space.
    norm_roundoff: f64,
}

impl UnitBoxFrame {
    fn from_boxes(b1: Box2D, b2: Box2D, world_roundoff: f64) -> Option<Self> {
        if !b1.intersects_with_margin(&b2, world_roundoff) {
            return None;
        }
        let union = b1.union(&b2);
        let extent = (union.max.x - union.min.x).max(union.max.y - union.min.y);
        if extent == 0.0 || !extent.is_finite() {
            return None;
        }
        let inv_scale = 2.0 / extent;
        let norm_roundoff = if inv_scale.is_finite() {
            world_roundoff * inv_scale
        } else {
            2.0 * (world_roundoff / extent)
        }
        .min(SQRT_EPSILON);
        let origin = Point::new(
            f64::midpoint(union.min.x, union.max.x),
            f64::midpoint(union.min.y, union.max.y),
        );
        Some(Self {
            union_min: union.min,
            union_max: union.max,
            origin,
            extent,
            inv_scale,
            norm_roundoff,
        })
    }

    fn map_point(&self, p: Point) -> Point {
        let d = p - self.origin;
        if self.inv_scale.is_finite() {
            Point::zero() + d * self.inv_scale
        } else {
            Point::zero() + (d / self.extent) * 2.0
        }
    }

    fn map_curve<C: BezierCurve>(&self, curve: &C) -> C {
        curve.map_points(|p| self.map_point(p))
    }

    fn dd_map_point(&self) -> impl Fn(Point) -> Vec2<DoubleDouble> {
        let u_min = Vec2::<DoubleDouble>::from_point(self.union_min);
        let u_max = Vec2::<DoubleDouble>::from_point(self.union_max);
        let origin = u_min.midpoint(u_max);
        let extent = (u_max.x - u_min.x).max(u_max.y - u_min.y);
        let inv_scale = DoubleDouble::TWO / extent;
        move |p| {
            let d = Vec2::<DoubleDouble>::from_point(p) - origin;
            if inv_scale.is_finite() {
                d.scale(inv_scale)
            } else {
                Vec2::new((d.x / extent).mul_pow2(2.0), (d.y / extent).mul_pow2(2.0))
            }
        }
    }

    fn map_ctrl<C: BezierCurve>(&self, curve: &C) -> DdBezierCtrl {
        curve.map_dd_ctrl(self.dd_map_point())
    }

    fn map_qbs_ctrl(&self, q: &QuadraticBezierSegment) -> [Vec2<DoubleDouble>; 3] {
        let map = self.dd_map_point();
        [map(q.from), map(q.ctrl), map(q.to)]
    }

    fn map_cbs_ctrl(&self, c: &CubicBezierSegment) -> [Vec2<DoubleDouble>; 4] {
        let map = self.dd_map_point();
        [map(c.from), map(c.ctrl1), map(c.ctrl2), map(c.to)]
    }
}

/// Refines a candidate intersection `(t1, t2)` on `(c1, c2)` in normalized `[-1, 1]²` space
/// using scale-invariant Levenberg–Marquardt polishing.
fn refine_curve_pair<C1: ParamCurve, C2: ParamCurve>(
    c1: &C1,
    c2: &C2,
    t1: f64,
    t2: f64,
) -> (f64, f64) {
    polish_curve_pair(c1, c2, t1, t2, PAIR_ROUNDOFF_EPSILON)
}

/// Refines a candidate intersection `(t_seed, u_seed)` in `f64`, progressively escalating to
/// ~106-bit [`DoubleDouble`] polishing whenever the Jacobian is near-singular (tangency or
/// zero-velocity endpoint) so `f64` residual underflow (`O(Δ^2)` or `O(Δ^3) < ULP`) cannot freeze
/// seeds into unmerged ghosts away from the true contact.
fn refine_and_escalate_pair<C1: ParamCurve, C2: ParamCurve>(
    c1: &C1,
    c2: &C2,
    ctrl1: &DdBezierCtrl,
    ctrl2: &DdBezierCtrl,
    t_seed: f64,
    u_seed: f64,
    eps_sq: f64,
) -> Option<(f64, f64)> {
    let (mut t, mut u) = refine_curve_pair(c1, c2, t_seed, u_seed);
    if (c1.sample(t) - c2.sample(u)).square_length() > eps_sq {
        return None;
    }
    let d1 = c1.derivative(t);
    let d2 = c2.derivative(u);
    let l1 = d1.length();
    let l2 = d2.length();
    if l1 <= SQRT_EPSILON || l2 <= SQRT_EPSILON || d1.cross(d2).abs() <= SQRT_EPSILON * l1 * l2 {
        let (t_dd, u_dd, _, _) = polish_curve_pair_with_deriv(
            |s| ctrl1.eval_and_deriv(s),
            |s| ctrl2.eval_and_deriv(s),
            DoubleDouble::from_f64(t),
            DoubleDouble::from_f64(u),
            DoubleDouble::EPSILON.mul_pow2(8.0),
        );
        t = t_dd.to_f64();
        u = u_dd.to_f64();
    }
    ((c1.sample(t) - c2.sample(u)).square_length() <= eps_sq).then_some((t, u))
}

/// Enforces Bézout's degree bound (`4` for `Quad×Quad`/`Arc×Quad`, `6` for `Quad×Cubic`/`Arc×Cubic`,
/// `9` for `Cubic×Cubic`): if roundoff duplicates inside a high-order tangent cluster push the count
/// above `max_roots`, iteratively merges the closest pair in `(t, u)` parameter space (keeping the
/// one with smaller 2D residual) so distinct branches at a self-intersection/foldback are preserved.
pub(super) fn enforce_bezout_bound<C1: ParamCurve, C2: ParamCurve>(
    c1: &C1,
    c2: &C2,
    mut out: SmallVec<[(f64, f64); 3]>,
    max_roots: usize,
) -> SmallVec<[(f64, f64); 3]> {
    if out.len() <= max_roots {
        return out;
    }
    let is_closed =
        |s: Point, m: Point, e: Point| (s - e).length() <= SQRT_EPSILON * (m - s).length();
    let wrap_t = is_closed(c1.start(), c1.sample(0.5), c1.end());
    let wrap_u = is_closed(c2.start(), c2.sample(0.5), c2.end());
    let param_diff = |a: f64, b: f64, wrap: bool| {
        let d = (a - b).abs();
        if wrap { d.min(1.0 - d) } else { d }
    };
    struct ClosestPair {
        i: usize,
        j: usize,
        a: (f64, f64),
        b: (f64, f64),
        dist_sq: f64,
    }
    while out.len() > max_roots {
        let mut best: Option<ClosestPair> = None;
        for (i, &(ti, ui)) in out.iter().enumerate() {
            for (offset, &(tj, uj)) in out.iter().skip(i + 1).enumerate() {
                let dt = param_diff(ti, tj, wrap_t);
                let du = param_diff(ui, uj, wrap_u);
                let dist_sq = dt * dt + du * du;
                if best.as_ref().is_none_or(|prev| dist_sq < prev.dist_sq) {
                    best = Some(ClosestPair {
                        i,
                        j: i + 1 + offset,
                        a: (ti, ui),
                        b: (tj, uj),
                        dist_sq,
                    });
                }
            }
        }
        let Some(ClosestPair {
            i,
            j,
            a: (ti, ui),
            b: (tj, uj),
            ..
        }) = best
        else {
            break;
        };
        let res_i = (c1.sample(ti) - c2.sample(ui)).length();
        let res_j = (c1.sample(tj) - c2.sample(uj)).length();
        let drop_idx = if res_j < res_i { i } else { j };
        out.remove(drop_idx);
    }
    out
}

/// Outcome of intersecting two normalized Bézier curves, distinguishing isolated/disjoint hits
/// from a positive-length coincident overlap so zoom halving never leaks a split-boundary contact
/// from an adjacent non-overlapping subcurve when another subcurve overlaps coincidentally.
enum PairSolveResult {
    Isolated(SmallVec<[(f64, f64); 3]>),
    Coincident,
}

impl PairSolveResult {
    fn swap(self) -> Self {
        match self {
            Self::Isolated(hits) => Self::Isolated(hits.into_iter().map(|(u, t)| (t, u)).collect()),
            Self::Coincident => Self::Coincident,
        }
    }

    fn into_isolated(self) -> SmallVec<[(f64, f64); 3]> {
        match self {
            Self::Isolated(hits) => hits,
            Self::Coincident => smallvec![],
        }
    }
}

/// Returns strictly interior turning-point parameters `t ∈ (0, 1)` where a collinear Bézier's
/// projection along `dir` reverses direction (`C'(t) · dir = 0`).
fn collinear_foldback_params(pts: &[Point], dir: Vector) -> SmallVec<[f64; 2]> {
    let roots = match pts {
        [p0, p1, p2] => {
            let d0 = (*p1 - *p0).dot(dir);
            let d1 = (*p2 - *p1).dot(dir);
            solve_quadratic(0.0, d1 - d0, d0)
        }
        [p0, p1, p2, p3] => {
            let d0 = (*p1 - *p0).dot(dir);
            let d1 = (*p2 - *p1).dot(dir);
            let d2 = (*p3 - *p2).dot(dir);
            let dd0 = d1 - d0;
            let dd1 = d2 - d1;
            solve_quadratic(dd1 - dd0, 2.0 * dd0, d0)
        }
        _ => SmallVec::new(),
    };
    roots.into_iter().filter(|&t| t > 0.0 && t < 1.0).collect()
}

/// Intersects a normalized collinear Bézier curve `norm1` (lying on the line through `origin`
/// with direction `dir`) with a second normalized Bézier curve `norm2`.
fn intersect_collinear_with_curve<C1: BezierCurve, C2: BezierCurve>(
    norm1: &C1,
    norm2: &C2,
    ctrl1: &DdBezierCtrl,
    ctrl2: &DdBezierCtrl,
    (line_origin, line_dir): (Point, Vector),
    norm_roundoff: f64,
) -> PairSolveResult {
    let d_len = line_dir.length();
    if d_len == 0.0 {
        return PairSolveResult::Isolated(smallvec![]);
    }
    let pts2 = norm2.control_points();
    if let Some(&first) = pts2.first()
        && pts2.iter().all(|&p| p == first)
    {
        return PairSolveResult::Isolated(smallvec![]);
    }
    let normal = line_dir.perp() / d_len;
    let max_dist = pts2
        .iter()
        .map(|&p| (p - line_origin).dot(normal).abs())
        .fold(0.0_f64, f64::max);
    let eps = EPS_POW_2_3.max(norm_roundoff);
    // When both curves lie on the same line (`max_dist <= eps`), or when a gently curved
    // `norm2` stays within `√ε` of a zoomed collinear subcurve `norm1`, check for a
    // positive-length coincident overlap (10 interior samples > 3×3 Bézout bound) so
    // `intersect_beziers_with_zoom` propagates coincidence across dyadic split boundaries.
    // Distinct collinear lines with `max_dist > eps` are genuinely transverse and must not be
    // treated as coincident even if their tiny crossing wedge falls within `eps`.
    if max_dist <= eps
        || (max_dist <= SQRT_EPSILON && !matches!(norm2.shape(), CurveShape::Collinear(_)))
    {
        let pts1 = norm1.control_points();
        let folds2 = collinear_foldback_params(&pts2, line_dir);
        let folds1 = collinear_foldback_params(&pts1, line_dir);
        if is_coincident_overlap::<f64>(
            |t| Vec2::from_point(norm2.sample(t)),
            |u| Vec2::from_point(norm1.sample(u)),
            eps,
            |pt| norm2.params_at_point(pt.to_point()),
            |pt| norm1.params_at_point(pt.to_point()),
            &folds2,
            &folds1,
        ) {
            return PairSolveResult::Coincident;
        }
    }

    let eps_sq = eps * eps;
    let mut results = SmallVec::<[(f64, f64); 3]>::new();
    if max_dist > eps {
        let u_roots = norm2.solve_signed_distance(line_origin, normal);
        for u_cand in u_roots {
            if !(-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&u_cand) {
                continue;
            }
            let u_clamped = u_cand.clamp(0.0, 1.0);
            let pt2 = norm2.sample(u_clamped);
            for t_cand in norm1.params_at_point(pt2) {
                if !(-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_cand) {
                    continue;
                }
                if let Some(hit) =
                    refine_and_escalate_pair(norm1, norm2, ctrl1, ctrl2, t_cand, u_clamped, eps_sq)
                {
                    results.push(hit);
                }
            }
        }
    }
    // Check both curves' endpoints directly in ~106-bit `DoubleDouble` without 2D polishing so
    // slow/zero-velocity endpoints (`ctrl == to`) and grazing contacts at `{0, 1}` are resolved
    // accurately without `f64` double-root splitting or sliding. Gate on each curve's convex-hull
    // AABB first so distant endpoints never invoke `DoubleDouble` polynomial inversion.
    let ep_margin = eps + PAIR_ROUNDOFF_EPSILON;
    let b1_hull = norm1.fast_bounding_box();
    let b2_hull = norm2.fast_bounding_box();
    for (u_end, pt2_coords) in [(0.0, ctrl2.start()), (1.0, ctrl2.end())] {
        let pt2 = pt2_coords.to_point();
        if !point_in_box_with_margin(b1_hull, pt2, ep_margin) {
            continue;
        }
        for t_cand in ctrl1.params_at_point(pt2_coords) {
            if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_cand) {
                let t = t_cand.clamp(0.0, 1.0);
                if (norm1.sample(t) - pt2).square_length() <= eps_sq {
                    results.push((t, u_end));
                }
            }
        }
    }
    for (t_end, pt1_coords) in [(0.0, ctrl1.start()), (1.0, ctrl1.end())] {
        let pt1 = pt1_coords.to_point();
        if !point_in_box_with_margin(b2_hull, pt1, ep_margin) {
            continue;
        }
        for u_cand in ctrl2.params_at_point(pt1_coords) {
            if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&u_cand) {
                let u = u_cand.clamp(0.0, 1.0);
                if (pt1 - norm2.sample(u)).square_length() <= eps_sq {
                    results.push((t_end, u));
                }
            }
        }
    }
    PairSolveResult::Isolated(enforce_bezout_bound(
        norm1,
        norm2,
        clean_intersections(results),
        C1::DEGREE * C2::DEGREE,
    ))
}

/// Checks whether two normalized curves share a positive-length overlapping coincident
/// sub-interval inside `[0, 1] × [0, 1]` (covering full coincidence, proper subcurves, and
/// partial overlaps such as those created by `intersect_beziers_with_zoom`), while preserving
/// single-endpoint contacts and rejecting distinct curves via 10 interior samples (> the 3×3 = 9
/// Bézout bound). Parameterized by `S` so both evaluation and inversion stay in the same scalar
/// precision (`f64` for collinear curves, `DoubleDouble` for Bézout resultants).
fn is_coincident_overlap<S: Scalar>(
    eval1: impl Fn(S) -> Vec2<S>,
    eval2: impl Fn(S) -> Vec2<S>,
    eps: f64,
    invert_c1: impl Fn(Vec2<S>) -> SmallVec<[f64; 6]>,
    invert_c2: impl Fn(Vec2<S>) -> SmallVec<[f64; 6]>,
    extra_bounds1: &[f64],
    extra_bounds2: &[f64],
) -> bool {
    let eps_sq = S::from_f64(eps * eps);
    let point_on_c1 = |p: Vec2<S>| {
        invert_c1(p).into_iter().any(|t| {
            (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t)
                && (eval1(S::from_f64(t.clamp(0.0, 1.0))) - p).square_length() <= eps_sq
        })
    };

    // Collect all matched image-boundary parameters on curve 2 (from curve 2's own endpoints
    // and interior foldback turning points, plus curve 1's endpoints and interior foldback
    // turning points projected onto curve 2). Sorting the matched parameters and checking each
    // consecutive interval `[u_i, u_{i+1}]` handles folded hairpins where the non-overlapping
    // branch or a foldback apex sticks past the other curve.
    let eval2_ref = &eval2;
    let mut bounds: SmallVec<[f64; 24]> = [0.0, 1.0]
        .into_iter()
        .chain(extra_bounds2.iter().copied())
        .filter(|&u_end| point_on_c1(eval2_ref(S::from_f64(u_end))))
        .chain(
            [0.0, 1.0]
                .into_iter()
                .chain(extra_bounds1.iter().copied())
                .flat_map(|t_end| {
                    let p = eval1(S::from_f64(t_end));
                    invert_c2(p).into_iter().filter_map(move |u| {
                        let uc = (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN)
                            .contains(&u)
                            .then(|| u.clamp(0.0, 1.0))?;
                        ((eval2_ref(S::from_f64(uc)) - p).square_length() <= eps_sq).then_some(uc)
                    })
                }),
        )
        .collect();

    if bounds.len() < 2 {
        return false;
    }
    bounds.sort_by(f64::total_cmp);

    // Verify 10 strictly interior samples across any consecutive interval `[u_lo, u_hi]` of
    // length > `SQRT_EPSILON` (strictly exceeding the 3×3 = 9 Bézout bound so two distinct
    // curves can never pass) AND non-trivial Euclidean span (`> 4·eps` from `eval2(u_lo)`),
    // preventing a single slow/zero-velocity cusp contact from collapsing all 10 samples into
    // one `eps`-ball and falsely triggering coincidence.
    let min_span_sq = S::from_f64((4.0 * eps) * (4.0 * eps));
    bounds.array_windows::<2>().any(|&[u_lo, u_hi]| {
        if u_hi - u_lo <= SQRT_EPSILON {
            return false;
        }
        let p_lo = eval2(S::from_f64(u_lo));
        let mut has_span = false;
        for k in 1..=10 {
            let u = u_lo + (f64::from(k) / 11.0) * (u_hi - u_lo);
            let p = eval2(S::from_f64(u));
            if !point_on_c1(p) {
                return false;
            }
            if (p - p_lo).square_length() > min_span_sq {
                has_span = true;
            }
        }
        has_span
    })
}

/// Bernstein-basis Bézout resultant determinant in ~106-bit [`DoubleDouble`], paired with its
/// forward cancellation and coincidence noise bounds.
struct BezoutResultant {
    coeffs: SmallVec<[DoubleDouble; 10]>,
    term_scale: DoubleDouble,
    coincident_floor: DoubleDouble,
}

impl BezoutResultant {
    /// Builds the 2×2 Bézout resultant determinant `det(M_2(C_2(u)))` in Bernstein basis in
    /// ~106-bit [`DoubleDouble`] for a normalized QBS `p` against `ctrl2` (degree 2 or 3).
    /// Keeping `c2` explicitly factored in Row 0 avoids `O(1 / |c2|)` cancellation on
    /// nearly-straight quadratics.
    fn from_qbs(
        p: &MonomialCurve<DoubleDouble, 3>,
        ctrl2: &DdBezierCtrl,
        norm_roundoff: f64,
    ) -> Self {
        let [c0, c1, c2] = p.0;
        let l21 = c2.cross(c1);
        let qbs_scale = c2.length().max(c1.length());
        let b_l20: SmallVec<[DoubleDouble; 4]> = ctrl2
            .as_slice()
            .iter()
            .map(|&pt| c2.cross(c0 - pt))
            .collect();
        let b_l10: SmallVec<[DoubleDouble; 4]> = ctrl2
            .as_slice()
            .iter()
            .map(|&pt| c1.cross(c0 - pt))
            .collect();
        let term1 = bernstein_scale(&bernstein_elevate(&b_l10, 2 * ctrl2.degree_u32()), l21);
        let term2 = bernstein_mul(&b_l20, &b_l20);
        let coeffs = bernstein_sub(&term1, &term2);

        let term_scale = term1
            .iter()
            .chain(&term2)
            .map(|v| v.abs())
            .fold(DoubleDouble::ZERO, DoubleDouble::max);
        let eps = DoubleDouble::from_f64(EPS_POW_3_4.max(norm_roundoff));
        // Exact perturbation bound on `det(M_2(p + Δp))` for `|Δp| <= eps`:
        // `|Δ(l21 * l10)| <= eps * |l21| * qbs_scale`, `|Δ(l20^2)| <= eps^2 * qbs_scale^2`.
        let coincident_floor = (eps * l21.abs() * qbs_scale).max(eps * eps * qbs_scale * qbs_scale);
        Self {
            coeffs,
            term_scale,
            coincident_floor,
        }
    }

    /// Shared Bézout-resultant solve pipeline for `QBS×QBS`, `QBS×CBS`, and `CBS×CBS` in ~106-bit
    /// [`DoubleDouble`].
    fn solve<C1: BezierCurve, C2: BezierCurve>(
        mut self,
        c1: &C1,
        c2: &C2,
        ctrl1: &DdBezierCtrl,
        ctrl2: &DdBezierCtrl,
        norm_roundoff: f64,
        params_c1: impl Fn(Vec2<DoubleDouble>) -> SmallVec<[f64; 6]>,
    ) -> PairSolveResult {
        let cancel_floor = BEZOUT_RESULTANT_ROUNDOFF * self.term_scale;
        let eps = EPS_POW_3_4.max(norm_roundoff);
        let eps_s = DoubleDouble::from_f64(eps);

        for c in &mut self.coeffs {
            if c.abs() <= cancel_floor {
                *c = DoubleDouble::ZERO;
            }
        }
        let det_max = self
            .coeffs
            .iter()
            .map(|v| v.abs())
            .fold(DoubleDouble::ZERO, DoubleDouble::max);
        let params_c2 = |pt: Vec2<DoubleDouble>| ctrl2.params_at_point(pt);

        let coincident_tol = (eps_s * self.term_scale).max(self.coincident_floor);
        let eps_sq = eps * eps;
        let mut results = SmallVec::<[(f64, f64); 3]>::new();
        if det_max <= coincident_tol {
            if is_coincident_overlap::<DoubleDouble>(
                |t| ctrl1.eval(t),
                |u| ctrl2.eval(u),
                eps,
                &params_c1,
                &params_c2,
                &[],
                &[],
            ) {
                return PairSolveResult::Coincident;
            }
            // Non-overlapping subcurves of the same algebraic curve have identically vanishing
            // Bézout resultant. By the degree-genus formula, a smooth conic (deg 2) has no double
            // points (only endpoint contacts, checked below), while a rational cubic (deg 3) has
            // at most one real crunode — recovered in closed form via Loop–Blinn on each cubic.
            if let (Some((t_a, t_b)), Some((u_a, u_b))) =
                (ctrl1.cubic_crunode_params(), ctrl2.cubic_crunode_params())
            {
                for t_seed in [t_a, t_b] {
                    if !(-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_seed) {
                        continue;
                    }
                    for u_seed in [u_a, u_b] {
                        if !(-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN)
                            .contains(&u_seed)
                        {
                            continue;
                        }
                        let (t, u) = refine_curve_pair(c1, c2, t_seed, u_seed);
                        if (c1.sample(t) - c2.sample(u)).square_length() <= eps_sq {
                            results.push((t, u));
                        }
                    }
                }
            }
        }

        // Still solve `self.coeffs` whenever non-zero: in ~106-bit `DoubleDouble`, flat or
        // near-quadratic pairs can have `cancel_floor < det_max <= coincident_tol` while still
        // preserving full resultant roots. Also seed non-crossing local extrema within
        // `coincident_tol` so `f64`-quantized grazing contacts pushed off zero at
        // `coord_scale >> extent` are still refined and checked against `eps`.
        let u_seeds = solve_bernstein_on_unit_interval(&self.coeffs)
            .into_iter()
            .chain(solve_bernstein_non_crossing_extrema(
                &self.coeffs,
                coincident_tol,
            ));
        for u_seed in u_seeds {
            let pt2_coords = ctrl2.eval(u_seed);
            let u_seed_f64 = u_seed.to_f64();
            for t_seed in params_c1(pt2_coords) {
                if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_seed)
                    && let Some(hit) =
                        refine_and_escalate_pair(c1, c2, ctrl1, ctrl2, t_seed, u_seed_f64, eps_sq)
                {
                    results.push(hit);
                }
            }
        }
        // Check both curves' endpoints directly in `DoubleDouble` without running 2D polishing
        // (which could slide a parameter off the endpoint into the interior along a near-coincident
        // curve), gated on the opposite curve's convex-hull AABB so distant endpoints skip
        // `DoubleDouble` polynomial inversion.
        let ep_margin = eps + PAIR_ROUNDOFF_EPSILON;
        let b1_hull = c1.fast_bounding_box();
        let b2_hull = c2.fast_bounding_box();
        for (u_end, pt2_coords) in [(0.0, ctrl2.start()), (1.0, ctrl2.end())] {
            let pt2 = pt2_coords.to_point();
            if !point_in_box_with_margin(b1_hull, pt2, ep_margin) {
                continue;
            }
            for t_seed in params_c1(pt2_coords) {
                if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&t_seed) {
                    let t = t_seed.clamp(0.0, 1.0);
                    if (c1.sample(t) - pt2).square_length() <= eps_sq {
                        results.push((t, u_end));
                    }
                }
            }
        }
        for (t_end, pt1_coords) in [(0.0, ctrl1.start()), (1.0, ctrl1.end())] {
            let pt1 = pt1_coords.to_point();
            if !point_in_box_with_margin(b2_hull, pt1, ep_margin) {
                continue;
            }
            for u_seed in params_c2(pt1_coords) {
                if (-CANDIDATE_PARAM_MARGIN..=1.0 + CANDIDATE_PARAM_MARGIN).contains(&u_seed) {
                    let u = u_seed.clamp(0.0, 1.0);
                    if (pt1 - c2.sample(u)).square_length() <= eps_sq {
                        results.push((t_end, u));
                    }
                }
            }
        }
        PairSolveResult::Isolated(enforce_bezout_bound(
            c1,
            c2,
            clean_intersections(results),
            C1::DEGREE * C2::DEGREE,
        ))
    }
}

/// Implicitizes a normalized QBS `qbs` via its 2×2 Bézout resultant matrix in ~106-bit
/// [`DoubleDouble`] and intersects it with a normalized Bézier curve `norm2` (degree 2 or 3).
fn implicit_qbs_intersections<C2: BezierCurve>(
    qbs: &QuadraticBezierSegment,
    norm2: &C2,
    ctrl1: &[Vec2<DoubleDouble>; 3],
    ctrl2: &DdBezierCtrl,
    norm_roundoff: f64,
) -> PairSolveResult {
    let ctrl1_dd = DdBezierCtrl::Quad(*ctrl1);
    if let CurveShape::Collinear(dir) = qbs.shape() {
        return intersect_collinear_with_curve(
            qbs,
            norm2,
            &ctrl1_dd,
            ctrl2,
            (qbs.from, dir),
            norm_roundoff,
        );
    }
    let p = MonomialCurve::<DoubleDouble, 3>::from_ctrl(ctrl1);
    BezoutResultant::from_qbs(&p, ctrl2, norm_roundoff).solve(
        qbs,
        norm2,
        &ctrl1_dd,
        ctrl2,
        norm_roundoff,
        |pt| p.params_at_point(pt),
    )
}

/// Per-control-point coordinate quantization error (`1 ULP` per control point, propagated
/// through de Casteljau halving so zooming into a small endpoint of a huge curve shrinks the
/// roundoff bound accurately while preserving interior cancellation and large-offset roundoff).
pub(super) fn initial_ctrl_errors<C: BezierCurve>(curve: &C) -> SmallVec<[f64; 4]> {
    curve
        .control_points()
        .into_iter()
        .map(|p| f64::EPSILON * p.max_abs())
        .collect()
}

pub(super) fn split_ctrl_errors<C: BezierCurve>(
    parent: &C,
    left: &C,
    right: &C,
    err: &[f64],
) -> (SmallVec<[f64; 4]>, SmallVec<[f64; 4]>) {
    let mag = Point::max_abs;
    let pl = left.control_points();
    let pr = right.control_points();
    match (err, pl.as_slice(), pr.as_slice()) {
        (&[e0, e1, e2], &[_, l1, l2], &[_, r1, _]) => {
            let m01 = f64::midpoint(e0, e1) + f64::EPSILON * mag(l1);
            let m12 = f64::midpoint(e1, e2) + f64::EPSILON * mag(r1);
            let m012 = f64::midpoint(m01, m12) + f64::EPSILON * mag(l2);
            (smallvec![e0, m01, m012], smallvec![m012, m12, e2])
        }
        (&[e0, e1, e2, e3], &[_, l1, l2, l3], &[_, r1, r2, _]) => {
            let pc = parent.control_points();
            let mid12_mag = match pc.as_slice() {
                [_, p1, p2, _] => f64::midpoint(mag(*p1), mag(*p2)),
                _ => mag(l2).max(mag(r1)),
            };
            let m01 = f64::midpoint(e0, e1) + f64::EPSILON * mag(l1);
            let m12 = f64::midpoint(e1, e2) + f64::EPSILON * mid12_mag;
            let m23 = f64::midpoint(e2, e3) + f64::EPSILON * mag(r2);
            let m012 = f64::midpoint(m01, m12) + f64::EPSILON * mag(l2);
            let m123 = f64::midpoint(m12, m23) + f64::EPSILON * mag(r1);
            let m0123 = f64::midpoint(m012, m123) + f64::EPSILON * mag(l3);
            (
                smallvec![e0, m01, m012, m0123],
                smallvec![m0123, m123, m23, e3],
            )
        }
        _ => (SmallVec::from_slice(err), SmallVec::from_slice(err)),
    }
}

/// Shared scale-ratio zoom-in and `[-1, 1]²` normalization driver for all Bézier–Bézier pairs
/// (`QBS×QBS`, `QBS×CBS`, `CBS×CBS`): when one segment's bounding extent exceeds `16×` the
/// other's, de Casteljau halving zooms into the overlapping half so normalizing into the union
/// box does not compress the smaller curve and degrade Bézout conditioning.
type NormalizedPairSolver<C1, C2> = fn(&C1, &C2, &C1, &C2, &UnitBoxFrame) -> PairSolveResult;

fn intersect_beziers_with_zoom<C1: BezierCurve, C2: BezierCurve>(
    a: &C1,
    b: &C2,
    depth: u8,
    zoom_budget: &mut usize,
    err_a: &[f64],
    err_b: &[f64],
    solve_normalized: NormalizedPairSolver<C1, C2>,
) -> PairSolveResult {
    if depth == 0
        && (!a
            .control_points()
            .iter()
            .all(|p| p.x.is_finite() && p.y.is_finite())
            || !b
                .control_points()
                .iter()
                .all(|p| p.x.is_finite() && p.y.is_finite()))
    {
        return PairSolveResult::Isolated(smallvec![]);
    }
    let b1 = a.fast_bounding_box();
    let b2 = b.fast_bounding_box();
    let max_ulp_err = err_a.iter().chain(err_b).copied().fold(0.0_f64, f64::max);
    let world_roundoff = 8.0 * max_ulp_err;
    let Some(norm) = UnitBoxFrame::from_boxes(b1, b2, world_roundoff) else {
        return PairSolveResult::Isolated(smallvec![]);
    };

    const MAX_ZOOM_DEPTH: u8 = 52;
    const MAX_EXTENT_RATIO: f64 = 16.0;
    let e1 = b1.width().max(b1.height());
    let e2 = b2.width().max(b2.height());
    if depth < MAX_ZOOM_DEPTH
        && *zoom_budget > 0
        && e2 > 0.0
        && e1 > MAX_EXTENT_RATIO * e2.max(world_roundoff)
    {
        *zoom_budget -= 1;
        let (left, right) = a.split(0.5);
        let (left_err, right_err) = split_ctrl_errors(a, &left, &right, err_a);
        let PairSolveResult::Isolated(left_hits) = intersect_beziers_with_zoom(
            &left,
            b,
            depth + 1,
            zoom_budget,
            &left_err,
            err_b,
            solve_normalized,
        ) else {
            return PairSolveResult::Coincident;
        };
        let PairSolveResult::Isolated(right_hits) = intersect_beziers_with_zoom(
            &right,
            b,
            depth + 1,
            zoom_budget,
            &right_err,
            err_b,
            solve_normalized,
        ) else {
            return PairSolveResult::Coincident;
        };
        let out: SmallVec<[(f64, f64); 3]> = left_hits
            .into_iter()
            .map(|(t, u)| (0.5 * t, u))
            .chain(right_hits.into_iter().map(|(t, u)| (0.5 + 0.5 * t, u)))
            .collect();
        return PairSolveResult::Isolated(enforce_bezout_bound(
            a,
            b,
            clean_intersections(out),
            C1::DEGREE * C2::DEGREE,
        ));
    }
    if depth < MAX_ZOOM_DEPTH
        && *zoom_budget > 0
        && e1 > 0.0
        && e2 > MAX_EXTENT_RATIO * e1.max(world_roundoff)
    {
        *zoom_budget -= 1;
        let (left, right) = b.split(0.5);
        let (left_err, right_err) = split_ctrl_errors(b, &left, &right, err_b);
        let PairSolveResult::Isolated(left_hits) = intersect_beziers_with_zoom(
            a,
            &left,
            depth + 1,
            zoom_budget,
            err_a,
            &left_err,
            solve_normalized,
        ) else {
            return PairSolveResult::Coincident;
        };
        let PairSolveResult::Isolated(right_hits) = intersect_beziers_with_zoom(
            a,
            &right,
            depth + 1,
            zoom_budget,
            err_a,
            &right_err,
            solve_normalized,
        ) else {
            return PairSolveResult::Coincident;
        };
        let out: SmallVec<[(f64, f64); 3]> = left_hits
            .into_iter()
            .map(|(t, u)| (t, 0.5 * u))
            .chain(right_hits.into_iter().map(|(t, u)| (t, 0.5 + 0.5 * u)))
            .collect();
        return PairSolveResult::Isolated(enforce_bezout_bound(
            a,
            b,
            clean_intersections(out),
            C1::DEGREE * C2::DEGREE,
        ));
    }

    let n1 = norm.map_curve(a);
    let n2 = norm.map_curve(b);
    solve_normalized(a, b, &n1, &n2, &norm)
}

/// Hard cap on total de Casteljau zoom splits per Bézier–Bézier pair (covers up to ~4 distinct
/// 52-level deep crossings while bounding worst-case runtime strictly to `O(1)`).
const MAX_ZOOM_SPLITS: usize = 256;

impl Intersections<QuadraticBezierSegment> for QuadraticBezierSegment {
    fn intersections(&self, rhs: &QuadraticBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        let err_a = initial_ctrl_errors(self);
        let err_b = initial_ctrl_errors(rhs);
        let mut budget = MAX_ZOOM_SPLITS;
        intersect_beziers_with_zoom(
            self,
            rhs,
            0,
            &mut budget,
            &err_a,
            &err_b,
            |raw1, raw2, n1, n2, norm| {
                let c1 = norm.map_qbs_ctrl(raw1);
                let c2 = norm.map_qbs_ctrl(raw2);
                if prefer_rhs_for_implicitization(n1.shape(), n2.shape(), raw1, raw2) {
                    implicit_qbs_intersections(
                        n2,
                        n1,
                        &c2,
                        &DdBezierCtrl::Quad(c1),
                        norm.norm_roundoff,
                    )
                    .swap()
                } else {
                    implicit_qbs_intersections(
                        n1,
                        n2,
                        &c1,
                        &DdBezierCtrl::Quad(c2),
                        norm.norm_roundoff,
                    )
                }
            },
        )
        .into_isolated()
    }
}

impl Intersections<CubicBezierSegment> for QuadraticBezierSegment {
    fn intersections(&self, rhs: &CubicBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        let err_a = initial_ctrl_errors(self);
        let err_b = initial_ctrl_errors(rhs);
        let mut budget = MAX_ZOOM_SPLITS;
        intersect_beziers_with_zoom(
            self,
            rhs,
            0,
            &mut budget,
            &err_a,
            &err_b,
            |raw1, raw2, n1, n2, norm| {
                let c1 = norm.map_qbs_ctrl(raw1);
                let c2 = norm.map_ctrl(raw2);
                // If the CBS is collinear (and longer than the QBS if both are collinear), intersect
                // the QBS with that line directly instead of degree-6 Bézout implicitization.
                if let CurveShape::Collinear(dir) = n2.shape()
                    && prefer_rhs_for_implicitization(
                        n1.shape(),
                        CurveShape::Collinear(dir),
                        raw1,
                        raw2,
                    )
                {
                    return intersect_collinear_with_curve(
                        n2,
                        n1,
                        &c2,
                        &DdBezierCtrl::Quad(c1),
                        (n2.from, dir),
                        norm.norm_roundoff,
                    )
                    .swap();
                }
                implicit_qbs_intersections(n1, n2, &c1, &c2, norm.norm_roundoff)
            },
        )
        .into_isolated()
    }
}

impl Intersections<QuadraticBezierSegment> for CubicBezierSegment {
    fn intersections(&self, rhs: &QuadraticBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        rhs.intersections(self)
            .into_iter()
            .map(|(u, t)| (t, u))
            .collect()
    }
}

/// Implicitizes a normalized CBS `n1` via Sederberg's symmetric 3×3 Bézout resultant matrix
/// in Bernstein basis in ~106-bit [`DoubleDouble`] and intersects it with a normalized CBS `n2`.
fn implicit_cbs_intersections(
    n1: &CubicBezierSegment,
    n2: &CubicBezierSegment,
    ctrl1: &[Vec2<DoubleDouble>; 4],
    ctrl2: &[Vec2<DoubleDouble>; 4],
    norm_roundoff: f64,
) -> PairSolveResult {
    let ctrl1_dd = DdBezierCtrl::Cubic(*ctrl1);
    let ctrl2_dd = DdBezierCtrl::Cubic(*ctrl2);
    // Degenerate case 1: collinear CBS (all control points lie on one straight line).
    if let CurveShape::Collinear(dir) = n1.shape() {
        return intersect_collinear_with_curve(
            n1,
            n2,
            &ctrl1_dd,
            &ctrl2_dd,
            (n1.from, dir),
            norm_roundoff,
        );
    }

    let p = MonomialCurve::<DoubleDouble, 4>::from_ctrl(ctrl1);
    let [c0, c1, c2, c3] = p.0;
    let l32 = c3.cross(c2);
    let l31 = c3.cross(c1);
    let l21 = c2.cross(c1);

    let lower_scale = c2.length().max(c1.length());
    let c3_len = c3.length();
    let poly_scale = c3_len.max(lower_scale);

    // Degenerate case 2: near-quadratic CBS — drop to exact 2×2 QBS implicitization.
    let near_q = DoubleDouble::from_f64(f64::DEGENERATE_COEFF_TOL);
    let degen = DoubleDouble::from_f64(BEZOUT_DEGENERATE_TOL);
    if c3_len <= near_q * lower_scale.max(degen) && c3_len * lower_scale <= near_q * l21.abs() {
        let qbs_power = p.truncate_to_quadratic();
        return BezoutResultant::from_qbs(&qbs_power, &ctrl2_dd, norm_roundoff).solve(
            n1,
            n2,
            &ctrl1_dd,
            &ctrl2_dd,
            norm_roundoff,
            |pt| qbs_power.params_at_point(pt),
        );
    }

    let l30: [DoubleDouble; 4] = ctrl2.map(|pt| c3.cross(c0 - pt));
    let l20: [DoubleDouble; 4] = ctrl2.map(|pt| c2.cross(c0 - pt));
    let l10: [DoubleDouble; 4] = ctrl2.map(|pt| c1.cross(c0 - pt));
    let m11: [DoubleDouble; 4] = l30.map(|v| v + l21);

    // Expand det(M(n2(u))) along Row 0 directly in Bernstein basis:
    // det = l32 * (m11*l10 - l20^2) - l31 * (l31*l10 - l20*l30) + l30 * (l31*l20 - m11*l30)
    let cof00 = bernstein_sub(&bernstein_mul(&m11, &l10), &bernstein_mul(&l20, &l20));
    let cof01 = bernstein_sub(
        &bernstein_scale(&bernstein_elevate(&l10, 6), l31),
        &bernstein_mul(&l20, &l30),
    );
    let cof02 = bernstein_sub(
        &bernstein_scale(&bernstein_elevate(&l20, 6), l31),
        &bernstein_mul(&m11, &l30),
    );

    let term0 = bernstein_scale(&bernstein_elevate(&cof00, 9), l32);
    let term1 = bernstein_scale(&bernstein_elevate(&cof01, 9), l31);
    let term2 = bernstein_mul(&l30, &cof02);
    let coeffs = bernstein_add(&bernstein_sub(&term0, &term1), &term2);

    let term_scale = term0
        .iter()
        .chain(&term1)
        .chain(&term2)
        .map(|v| v.abs())
        .fold(DoubleDouble::ZERO, DoubleDouble::max);
    let eps = DoubleDouble::from_f64(EPS_POW_2_3.max(norm_roundoff));
    let coincident_floor = eps * c3_len * poly_scale * poly_scale * poly_scale;
    BezoutResultant {
        coeffs,
        term_scale,
        coincident_floor,
    }
    .solve(n1, n2, &ctrl1_dd, &ctrl2_dd, norm_roundoff, |pt| {
        p.params_at_point(pt)
    })
}

impl Intersections<CubicBezierSegment> for CubicBezierSegment {
    fn intersections(&self, rhs: &CubicBezierSegment) -> SmallVec<[(f64, f64); 3]> {
        let err_a = initial_ctrl_errors(self);
        let err_b = initial_ctrl_errors(rhs);
        let mut budget = MAX_ZOOM_SPLITS;
        intersect_beziers_with_zoom(
            self,
            rhs,
            0,
            &mut budget,
            &err_a,
            &err_b,
            |raw1, raw2, n1, n2, norm| {
                let c1 = norm.map_cbs_ctrl(raw1);
                let c2 = norm.map_cbs_ctrl(raw2);
                if prefer_rhs_for_implicitization(n1.shape(), n2.shape(), raw1, raw2) {
                    implicit_cbs_intersections(n2, n1, &c2, &c1, norm.norm_roundoff).swap()
                } else {
                    implicit_cbs_intersections(n1, n2, &c1, &c2, norm.norm_roundoff)
                }
            },
        )
        .into_isolated()
    }
}
