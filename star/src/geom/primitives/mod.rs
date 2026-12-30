//! Core 2D geometric primitives: points, vectors, angles, bounding boxes, and affine transforms.

mod box2d;
mod transform;
mod vec;

pub(in crate::geom) use self::vec::{
    diff_of_products, lerp_f64, sum_of_products, unit_circle_residual,
};
pub use self::{
    box2d::Box2D,
    transform::Transform,
    vec::{Angle, Point, Vector, point, vector},
};
