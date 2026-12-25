//! Core geometry traits for 2D curve primitives.

use std::ops::Range;

use super::primitives::{Box2D, Point, Transform, Vector};

/// A 2D curve parameterized over `t ∈ [0, 1]`.
pub trait ParamCurve: Sized {
    /// Evaluates a point on the curve at parameter `t`.
    fn sample(&self, t: f64) -> Point;

    /// Evaluates the parametric derivative `dP/dt` at parameter `t`.
    fn derivative(&self, t: f64) -> Vector;

    /// Extracts the sub-curve over `t_range`.
    #[must_use]
    fn split_range(&self, t_range: Range<f64>) -> Self;

    /// Splits the curve into two sub-curves at parameter `t`.
    #[must_use]
    fn split(&self, t: f64) -> (Self, Self) {
        (self.split_range(0.0..t), self.split_range(t..1.0))
    }

    /// Returns the curve traversing the same geometry in the opposite direction.
    #[must_use]
    fn reversed(&self) -> Self;
}

/// Exact axis-aligned bounding box of a 2D geometric object.
pub trait BoundingBox {
    /// Returns the tightest axis-aligned [`Box2D`] enclosing `self`.
    fn bounding_box(&self) -> Box2D;
}

/// Applies a 2D affine [`Transform`] to produce a transformed value.
pub trait Transformable {
    /// Returns a new value obtained by applying `transform` to `self`.
    #[must_use]
    fn transformed(&self, transform: &Transform) -> Self;
}
