use std::fmt;

use lyon_geom::Box2D;

/// Allowance for floating point noise, in millimeters.
const EPSILON: f64 = 1e-6;

/// The drawing extends past the edges of the machine's bed.
#[derive(Debug, Clone, PartialEq)]
pub struct OutOfBounds {
    /// Bounding box of the drawing in millimeters.
    pub bounds: Box2D<f64>,
    /// Bed width and height in millimeters (see [`crate::config::MachineConfig::bed_size`]).
    pub bed_size: [Option<f64>; 2],
    /// How far the drawing goes past each edge, in millimeters, as `(edge, overshoot)`.
    pub overshoot: Vec<(&'static str, f64)>,
}

impl fmt::Display for OutOfBounds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bed = self
            .bed_size
            .map(|dim| dim.map_or_else(|| "any".to_owned(), |d| format!("{d}")));
        write!(
            f,
            "drawing spans X {:.3}..{:.3} mm, Y {:.3}..{:.3} mm, which does not fit the {} x {} mm bed (",
            self.bounds.min.x,
            self.bounds.max.x,
            self.bounds.min.y,
            self.bounds.max.y,
            bed[0],
            bed[1],
        )?;
        for (i, (edge, overshoot)) in self.overshoot.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{overshoot:.3} mm past the {edge} edge")?;
        }
        f.write_str(")")
    }
}

impl std::error::Error for OutOfBounds {}

/// Checks that `bounds` lies within a bed spanning from `(0, 0)` to `bed_size`, in millimeters.
///
/// An axis of `bed_size` that is `None` is not checked. Nothing drawn (`bounds` is `None`) always fits.
pub fn check_bed_bounds(
    bounds: Option<Box2D<f64>>,
    bed_size: [Option<f64>; 2],
) -> Result<(), OutOfBounds> {
    let Some(bounds) = bounds else {
        return Ok(());
    };
    let [width, height] = bed_size;
    let mut overshoot = vec![];
    if let Some(width) = width {
        if bounds.min.x < -EPSILON {
            overshoot.push(("left", -bounds.min.x));
        }
        if bounds.max.x > width + EPSILON {
            overshoot.push(("right", bounds.max.x - width));
        }
    }
    if let Some(height) = height {
        if bounds.min.y < -EPSILON {
            overshoot.push(("bottom", -bounds.min.y));
        }
        if bounds.max.y > height + EPSILON {
            overshoot.push(("top", bounds.max.y - height));
        }
    }
    if overshoot.is_empty() {
        Ok(())
    } else {
        Err(OutOfBounds {
            bounds,
            bed_size,
            overshoot,
        })
    }
}

#[cfg(test)]
mod tests {
    use lyon_geom::point;

    use super::*;

    fn bbox(min: (f64, f64), max: (f64, f64)) -> Box2D<f64> {
        Box2D::new(point(min.0, min.1), point(max.0, max.1))
    }

    #[test]
    fn inside_bed_is_ok() {
        assert!(
            check_bed_bounds(Some(bbox((0., 0.), (300., 200.))), [Some(300.), Some(200.)]).is_ok()
        );
        assert!(check_bed_bounds(None, [Some(1.), Some(1.)]).is_ok());
        assert!(check_bed_bounds(Some(bbox((-5., -5.), (900., 900.))), [None, None]).is_ok());
    }

    #[test]
    fn outside_bed_reports_each_edge() {
        let err = check_bed_bounds(
            Some(bbox((-2., 1.), (310., 250.))),
            [Some(300.), Some(200.)],
        )
        .unwrap_err();
        assert_eq!(
            err.overshoot,
            vec![("left", 2.), ("right", 10.), ("top", 50.)]
        );
        assert!(err.to_string().contains("10.000 mm past the right edge"));
    }

    #[test]
    fn unchecked_axis_is_ignored() {
        assert!(check_bed_bounds(Some(bbox((0., -50.), (100., 500.))), [Some(100.), None]).is_ok());
    }
}
