//! Self-contained 2D geometry primitives and curve algorithms (`f64`).
//!
//! # Layout
//! - [`primitives`]: `Point`, `Vector`, `Angle`, `Box2D`, and row-vector affine [`primitives::Transform`],
//!   with Kahan 2-FMA [`primitives::diff_of_products`] for cancellation-free 2×2 determinants.
//! - [`traits`]: [`traits::ParamCurve`], [`traits::BoundingBox`], [`traits::Transformable`].
//! - [`curves`]: `Line`, `LineSegment`, `QuadraticBezierSegment`, `CubicBezierSegment`, `Arc`, `SvgArc`,
//!   Green's theorem [`curves::SignedArea`], and polynomial root solvers.
//! - [`flatten`]: polyline and biarc flattening within a Hausdorff tolerance.
//! - [`intersect`]: exact parametric `(t, u)` intersections via Bézout resultant implicitization
//!   (Bézier–Bézier), degree-6/Weierstrass polynomial solving (arc–Bézier / arc–arc), and
//!   closed-form line intersections.

pub mod curves;
pub mod flatten;
pub mod intersect;
pub mod primitives;
#[cfg(test)]
pub(crate) mod test_generators;
pub mod traits;
