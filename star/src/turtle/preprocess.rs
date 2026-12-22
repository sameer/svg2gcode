use lyon_geom::Box2D;

use super::{Turtle, elements::Shape};

/// Generates a tight bounding box for all draw operations, used to apply [`crate::lower::ConversionConfig::origin`]
/// and SVG features like `clipPathUnits="objectBoundingBox"`.
#[derive(Debug, Default)]
pub struct PreprocessTurtle {
    bounding_box: Option<Box2D<f64>>,
    /// Bounding box of strokes only, i.e. what a plotter actually draws.
    stroke_bounding_box: Option<Box2D<f64>>,
}

impl PreprocessTurtle {
    pub fn into_inner(self) -> Option<Box2D<f64>> {
        self.bounding_box
    }

    /// Bounding box of strokes only, falling back to the bounding box of everything when there are none.
    ///
    /// Used by [`crate::lower::ConversionConfig::fit_to_area`] since fills and images are not plotted.
    pub fn into_stroke_bounding_box(self) -> Option<Box2D<f64>> {
        self.stroke_bounding_box.or(self.bounding_box)
    }

    fn union(existing: Option<Box2D<f64>>, bbox: Box2D<f64>) -> Box2D<f64> {
        match existing {
            Some(existing) => Box2D::from_points([existing.min, existing.max, bbox.min, bbox.max]),
            None => bbox,
        }
    }

    fn expand(&mut self, bbox: Box2D<f64>) {
        self.bounding_box = Some(Self::union(self.bounding_box, bbox));
    }
}

impl Turtle for PreprocessTurtle {
    fn begin(&mut self) {}

    fn end(&mut self) {}

    #[cfg(feature = "image")]
    fn image(&mut self, image: super::elements::RasterImage) {
        self.expand(image.bounding_box());
    }

    fn fill(&mut self, shape: Shape) {
        self.expand(shape.bounding_box());
    }

    fn stroke(&mut self, stroke: super::elements::Stroke) {
        let bbox = stroke.bounding_box();
        self.stroke_bounding_box = Some(Self::union(self.stroke_bounding_box, bbox));
        self.expand(bbox);
    }
}
