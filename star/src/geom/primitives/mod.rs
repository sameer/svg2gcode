//! Core 2D geometric primitives: points, vectors, angles, bounding boxes, affine transforms,
//! and internal extended-precision scalar primitives.

mod box2d;
mod double_double;
mod scalar;
mod transform;
mod vec;

pub use self::{
    box2d::Box2D,
    transform::Transform,
    vec::{Angle, Point, Vector, point, vector},
};
pub(in crate::geom) use self::{
    double_double::DoubleDouble,
    scalar::{Scalar, Vec2},
    vec::{diff_of_products, lerp_f64, sum_of_products, unit_circle_residual},
};
