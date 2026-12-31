use super::vec::{Point, Vector};
use crate::geom::traits::BoundingBox;

/// An axis-aligned 2D bounding box defined by inclusive `min` and `max` corners.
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

    /// Returns the tightest bounding box enclosing `first` and all points in `rest`.
    pub fn from_points(first: Point, rest: impl IntoIterator<Item = Point>) -> Self {
        let mut min = first;
        let mut max = first;
        for pt in rest {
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

    /// `L∞` coordinate magnitude across the box corners `max(|min.x|, |min.y|, |max.x|, |max.y|)`.
    #[inline]
    pub const fn max_abs(&self) -> f64 {
        self.min.max_abs().max(self.max.max_abs())
    }

    /// Returns `true` if either `max.x <= min.x` or `max.y <= min.y`.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        !(self.max.x > self.min.x && self.max.y > self.min.y)
    }

    /// Expands the box outward by `width` on both X sides and `height` on both Y sides.
    #[inline]
    pub const fn inflate(&self, width: f64, height: f64) -> Self {
        Self {
            min: Point::new(self.min.x - width, self.min.y - height),
            max: Point::new(self.max.x + width, self.max.y + height),
        }
    }

    /// Half-open point containment: `min.x <= pt.x < max.x && min.y <= pt.y < max.y`.
    #[inline]
    pub const fn contains(&self, pt: Point) -> bool {
        self.min.x <= pt.x && pt.x < self.max.x && self.min.y <= pt.y && pt.y < self.max.y
    }

    /// Closed point containment: `min.x <= pt.x <= max.x && min.y <= pt.y <= max.y`.
    #[inline]
    pub const fn contains_inclusive(&self, pt: Point) -> bool {
        self.min.x <= pt.x && pt.x <= self.max.x && self.min.y <= pt.y && pt.y <= self.max.y
    }

    /// Returns `true` if `other` lies completely inside `self` (inclusive of boundaries).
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

#[cfg(test)]
mod tests {
    use hegel::TestCase;

    use super::Box2D;
    use crate::geom::{
        primitives::{Point, point},
        test_generators::{point_in, rect_in},
        traits::BoundingBox,
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-100.0, -100.0), Point::new(100.0, 100.0));

    #[test]
    fn box2d_degenerate_contracts() {
        let single = Box2D::from_points(point(3.0, 4.0), []);
        assert_eq!(single, Box2D::new(point(3.0, 4.0), point(3.0, 4.0)));
        assert!(single.is_empty());
        assert_eq!(single.area(), 0.0);

        let inverted = Box2D::new(point(5.0, 5.0), point(2.0, 3.0));
        assert!(inverted.is_empty());
        assert!(!inverted.contains(point(3.0, 4.0)));
    }

    #[hegel::test]
    fn box2d_lattice_and_containment_laws(tc: TestCase) {
        let a = tc.draw(rect_in(BOUNDS, 0.0));
        let b = tc.draw(rect_in(BOUNDS, 0.0));
        let c = tc.draw(rect_in(BOUNDS, 0.0));

        assert_eq!(a.bounding_box(), a);
        assert!((a.area() - a.width() * a.height()).abs() <= 1e-10 * a.area().abs().max(1.0));
        assert_eq!(a.is_empty(), a.width() <= 0.0 || a.height() <= 0.0);

        // Union: commutative, associative, idempotent
        assert_eq!(a.union(&b), b.union(&a));
        assert_eq!(a.union(&b).union(&c), a.union(&b.union(&c)));
        assert_eq!(a.union(&a), a);

        // Union contains both inputs
        let u = a.union(&b);
        assert!(u.contains_box(&a));
        assert!(u.contains_box(&b));

        // Intersection: commutative, idempotent, consistent with intersects()
        assert_eq!(a.intersection(&b), b.intersection(&a));
        assert_eq!(a.intersection(&a), Some(a));
        assert_eq!(a.intersection(&b).is_some(), a.intersects(&b));

        // Absorption and containment for intersection
        if let Some(inter) = a.intersection(&b) {
            assert!(a.contains_box(&inter));
            assert!(b.contains_box(&inter));
            assert_eq!(a.union(&inter), a);
        }
        assert_eq!(a.intersection(&u), Some(a));

        // Point containment: half-open bounds, single-axis outside, and monotonicity under union
        if !a.is_empty() {
            let center = a.min.lerp(a.max, 0.5);
            if center.x > a.min.x && center.x < a.max.x && center.y > a.min.y && center.y < a.max.y
            {
                assert!(a.contains(center));
            }
            assert!(!a.contains(point(a.max.x, a.min.y)));
            assert!(!a.contains(point(a.min.x, a.max.y)));
            assert!(!a.contains(a.max));
        }
        assert!(!a.contains_inclusive(point(a.min.x - 1.0, a.min.y)));
        assert!(!a.contains_inclusive(point(a.max.x + 1.0, a.min.y)));
        assert!(!a.contains_inclusive(point(a.min.x, a.min.y - 1.0)));
        assert!(!a.contains_inclusive(point(a.min.x, a.max.y + 1.0)));

        // contains_box must reject protrusion on any individual side
        assert!(!a.contains_box(&Box2D::new(point(a.min.x - 1.0, a.min.y), a.max)));
        assert!(!a.contains_box(&Box2D::new(a.min, point(a.max.x + 1.0, a.max.y))));
        assert!(!a.contains_box(&Box2D::new(point(a.min.x, a.min.y - 1.0), a.max)));
        assert!(!a.contains_box(&Box2D::new(a.min, point(a.max.x, a.max.y + 1.0))));

        let p = tc.draw(point_in(BOUNDS));
        if a.contains(p) {
            assert!(a.contains_inclusive(p));
        }
        if a.contains_inclusive(p) || b.contains_inclusive(p) {
            assert!(u.contains_inclusive(p));
        }
        if let Some(inter) = a.intersection(&b) {
            assert_eq!(
                inter.contains_inclusive(p),
                a.contains_inclusive(p) && b.contains_inclusive(p)
            );
        }

        // inflate & intersects_with_margin laws (allowing 1-ULP boundary rounding between x - m <= y and x <= y + m)
        let margin = crate::geom::test_generators::coord(0.0, 20.0);
        let m = tc.draw(margin);
        let inf = a.inflate(m, m);
        assert!(inf.contains_box(&a));
        assert!((inf.width() - (a.width() + 2.0 * m)).abs() <= 1e-10 * inf.width().max(1.0));
        assert!((inf.height() - (a.height() + 2.0 * m)).abs() <= 1e-10 * inf.height().max(1.0));
        let eps = 1e-12 * (a.width().max(a.height()).max(m).max(1.0));
        if a.intersects_with_margin(&b, m) {
            assert!(a.inflate(m + eps, m + eps).intersects(&b));
        }
        if inf.intersects(&b) {
            assert!(a.intersects_with_margin(&b, m + eps));
        }

        // from_points soundness & tightness
        let pts = [p, a.min, a.max, b.min, b.max];
        let fp = Box2D::from_points(p, [a.min, a.max, b.min, b.max]);
        for pt in pts {
            assert!(fp.contains_inclusive(pt));
        }
        assert!(pts.iter().any(|pt| (pt.x - fp.min.x).abs() == 0.0));
        assert!(pts.iter().any(|pt| (pt.x - fp.max.x).abs() == 0.0));
        assert!(pts.iter().any(|pt| (pt.y - fp.min.y).abs() == 0.0));
        assert!(pts.iter().any(|pt| (pt.y - fp.max.y).abs() == 0.0));
    }
}
