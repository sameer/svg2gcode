//! Signed area under 2D curve primitives via Green's theorem.

use super::{Arc, CubicBezierSegment, LineSegment, QuadraticBezierSegment, SvgArc};
use crate::geom::primitives::Point;

/// Computes the signed area contribution of a directed 2D curve segment under Green's theorem
/// (`½ ∫ (x dy − y dx)`). Summing over a closed counter-clockwise loop yields positive area;
/// clockwise yields negative area.
pub trait SignedArea {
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
