#[cfg(feature = "image")]
use super::elements::RasterImage;
use super::{
    Turtle,
    elements::{Shape, Stroke},
};

/// Collects geometry for pre-flattening operations.
#[derive(Debug, Default)]
pub struct StrokeCollectingTurtle {
    strokes: Vec<Stroke>,
    fill_regions: Vec<Shape>,
    #[cfg(feature = "image")]
    images: Vec<RasterImage>,
}

/// Everything collected from one document.
pub struct Geometry {
    pub strokes: Vec<Stroke>,
    pub fill_regions: Vec<Shape>,
    #[cfg(feature = "image")]
    pub images: Vec<RasterImage>,
}

impl StrokeCollectingTurtle {
    pub fn into_geometry(self) -> Geometry {
        Geometry {
            strokes: self.strokes,
            fill_regions: self.fill_regions,
            #[cfg(feature = "image")]
            images: self.images,
        }
    }

    pub fn into_strokes(self) -> Vec<Stroke> {
        self.strokes
    }
}

impl Turtle for StrokeCollectingTurtle {
    fn begin(&mut self) {}
    fn end(&mut self) {}

    fn stroke(&mut self, stroke: Stroke) {
        self.strokes.push(stroke);
    }

    #[cfg(feature = "image")]
    fn image(&mut self, image: RasterImage) {
        self.images.push(image);
    }

    fn fill(&mut self, shape: Shape) {
        self.fill_regions.push(shape);
    }
}
