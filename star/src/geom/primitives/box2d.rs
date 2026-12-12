use super::vec::{Point, Vector};
use crate::geom::traits::BoundingBox;

/// An axis-aligned 2D bounding box.
#[must_use]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Box2D {
    pub min: Point,
    pub max: Point,
}

impl Box2D {
    #[inline]
    pub const fn new(min: Point, max: Point) -> Self {
        Self { min, max }
    }

    pub fn from_points(points: impl IntoIterator<Item = Point>) -> Self {
        let mut iter = points.into_iter();
        let Some(first) = iter.next() else {
            return Self::new(Point::zero(), Point::zero());
        };
        let mut min = first;
        let mut max = first;
        for pt in iter {
            min = min.min(pt);
            max = max.max(pt);
        }
        Self { min, max }
    }

    #[inline]
    pub const fn width(&self) -> f64 {
        self.max.x - self.min.x
    }

    #[inline]
    pub const fn height(&self) -> f64 {
        self.max.y - self.min.y
    }

    #[inline]
    pub const fn size(&self) -> Vector {
        Vector::new(self.width(), self.height())
    }

    #[inline]
    pub const fn area(&self) -> f64 {
        self.width() * self.height()
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        !(self.max.x > self.min.x && self.max.y > self.min.y)
    }

    #[inline]
    pub const fn inflate(&self, width: f64, height: f64) -> Self {
        Self {
            min: Point::new(self.min.x - width, self.min.y - height),
            max: Point::new(self.max.x + width, self.max.y + height),
        }
    }

    #[inline]
    pub const fn contains(&self, pt: Point) -> bool {
        self.min.x <= pt.x && pt.x < self.max.x && self.min.y <= pt.y && pt.y < self.max.y
    }

    #[inline]
    pub const fn contains_inclusive(&self, pt: Point) -> bool {
        self.min.x <= pt.x && pt.x <= self.max.x && self.min.y <= pt.y && pt.y <= self.max.y
    }

    #[inline]
    pub const fn contains_box(&self, other: &Self) -> bool {
        self.min.x <= other.min.x
            && other.max.x <= self.max.x
            && self.min.y <= other.min.y
            && other.max.y <= self.max.y
    }

    /// Returns true if the two boxes overlap (including touching edges/corners).
    #[inline]
    pub const fn intersects(&self, other: &Self) -> bool {
        self.intersects_with_margin(other, 0.0)
    }

    /// Returns true if the two boxes overlap when expanded by `margin` on each side.
    #[inline]
    pub const fn intersects_with_margin(&self, other: &Self, margin: f64) -> bool {
        self.min.x <= other.max.x + margin
            && other.min.x <= self.max.x + margin
            && self.min.y <= other.max.y + margin
            && other.min.y <= self.max.y + margin
    }

    /// Component-wise union of two bounding boxes.
    #[inline]
    pub const fn union(&self, other: &Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    /// Returns the overlapping region of two boxes, or `None` if they do not intersect.
    #[inline]
    pub const fn intersection(&self, other: &Self) -> Option<Self> {
        let min = self.min.max(other.min);
        let max = self.max.min(other.max);
        if min.x <= max.x && min.y <= max.y {
            Some(Self { min, max })
        } else {
            None
        }
    }
}

impl BoundingBox for Box2D {
    #[inline]
    fn bounding_box(&self) -> Box2D {
        *self
    }
}
