//! Parametric 2D curve primitives and Green's theorem signed area.

mod arc;
mod area;
mod cubic;
mod line;
mod quadratic;
pub(crate) mod roots;

pub use self::{
    arc::{Arc, ArcFlags, SvgArc},
    area::SignedArea,
    cubic::CubicBezierSegment,
    line::{Line, LineSegment},
    quadratic::QuadraticBezierSegment,
};
