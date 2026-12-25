//! Raster collection, grouping, resizing, and emission.

mod group;
mod resizer;

use std::collections::BTreeMap;

pub use group::{RasterElement, RasterGroup, group_raster_elements};
use resizer::RowResizer;
use svg2star::{
    geom::primitives::Box2D,
    turtle::{
        Turtle,
        elements::{RasterImage, Shape, Stroke},
    },
};

use crate::{EpilogConfig, EpilogDriver, RasterConfig, mm_to_dots};

/// Collects all raster images in the SVG.
#[derive(Debug, Default)]
pub struct RasterTurtle {
    images: Vec<RasterImage>,
}

impl RasterTurtle {
    pub fn into_inner(self) -> Vec<RasterImage> {
        self.images
    }
}

impl Turtle for RasterTurtle {
    fn begin(&mut self) {}
    fn end(&mut self) {}
    fn fill(&mut self, _shape: Shape) {}
    fn stroke(&mut self, _stroke: Stroke) {}

    fn image(&mut self, image: RasterImage) {
        self.images.push(image);
    }
}

/// Emit PCL raster blocks for each grouped raster region of a single raster layer.
pub fn draw_raster_groups<W: std::io::Write>(
    driver: &mut EpilogDriver<W>,
    config: &EpilogConfig,
    layer: &RasterConfig,
    groups: &mut [RasterGroup],
) -> Result<(), std::io::Error> {
    if config.raster_bottom_up {
        groups.sort_by(|a, b| {
            b.bbox
                .max
                .y
                .cmp(&a.bbox.max.y)
                .then_with(|| a.bbox.min.x.cmp(&b.bbox.min.x))
        });
    }

    for group in groups {
        if group.images.is_empty() && !group.fills.is_empty() {
            draw_binary_group(driver, config, layer, group)?;
        } else if !group.images.is_empty() {
            draw_3d_group(driver, config, layer, group)?;
        }
    }
    Ok(())
}

struct RowOrder {
    range: std::ops::Range<i32>,
    bottom_up: bool,
}

impl Iterator for RowOrder {
    type Item = i32;

    fn next(&mut self) -> Option<Self::Item> {
        if self.bottom_up {
            self.range.next_back()
        } else {
            self.range.next()
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.range.size_hint()
    }
}

impl DoubleEndedIterator for RowOrder {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.bottom_up {
            self.range.next()
        } else {
            self.range.next_back()
        }
    }
}

impl ExactSizeIterator for RowOrder {
    fn len(&self) -> usize {
        self.range.len()
    }
}

impl std::iter::FusedIterator for RowOrder {}

fn row_order(y_min: i32, y_max: i32, bottom_up: bool) -> RowOrder {
    RowOrder {
        range: y_min..y_max + 1,
        bottom_up,
    }
}

fn draw_binary_group<W: std::io::Write>(
    driver: &mut EpilogDriver<W>,
    config: &EpilogConfig,
    layer: &RasterConfig,
    group: &RasterGroup,
) -> Result<(), std::io::Error> {
    let x_min = group.bbox.min.x;
    let x_max = group.bbox.max.x;
    let y_min = group.bbox.min.y;
    let y_max = group.bbox.max.y;

    let block_width = (x_max - x_min + 1) as u32;
    let block_height = (y_max - y_min + 1) as u32;
    let width = (x_max - x_min + 1) as usize;

    let fill_power = group
        .fills
        .iter()
        .map(|(_, p)| *p)
        .max()
        .unwrap_or(layer.power);
    driver.begin_raster(
        fill_power,
        layer.speed,
        block_width,
        block_height,
        config.raster_bottom_up,
        layer.air_assist.or(config.raster_air_assist),
    )?;

    let mut spans_by_y: BTreeMap<i32, Vec<(i32, i32)>> = BTreeMap::new();
    for (fill, _) in &group.fills {
        for span in &fill.spans {
            if span.y >= y_min && span.x_right >= x_min {
                spans_by_y
                    .entry(span.y)
                    .or_default()
                    .push((span.x_left.max(x_min), span.x_right));
            }
        }
    }

    let mut row_buf = vec![0u8; width.div_ceil(8)];
    for y in row_order(y_min, y_max, config.raster_bottom_up) {
        row_buf.fill(0);
        if let Some(spans) = spans_by_y.get(&y) {
            for &(x1, x2) in spans {
                let span_start = x1 - x_min;
                let span_end = x2 - x_min;
                for x in span_start..=span_end {
                    let byte_idx = (x / 8) as usize;
                    let bit_idx = 7 - (x % 8);
                    if let Some(cell) = row_buf.get_mut(byte_idx) {
                        *cell |= 1 << bit_idx;
                    }
                }
            }
        }
        driver.write_raster_line(x_min as u32, y as u32, &row_buf)?;
    }

    driver.end_raster()
}

fn draw_3d_group<W: std::io::Write>(
    driver: &mut EpilogDriver<W>,
    config: &EpilogConfig,
    layer: &RasterConfig,
    group: &RasterGroup,
) -> Result<(), std::io::Error> {
    let x_min = group.bbox.min.x;
    let x_max = group.bbox.max.x;
    let y_min = group.bbox.min.y;
    let y_max = group.bbox.max.y;

    let block_width = (x_max - x_min + 1) as u32;
    let block_height = (y_max - y_min + 1) as u32;
    let width = (x_max - x_min + 1) as usize;
    let base_power = 100u8;

    driver.begin_raster_3d(
        base_power,
        layer.speed,
        block_width,
        block_height,
        config.raster_bottom_up,
        layer.air_assist.or(config.raster_air_assist),
    )?;

    let resizers = group
        .images
        .iter()
        .map(|img| {
            let w = mm_to_dots(img.dimensions.width(), config.dpi) as u32;
            let h = mm_to_dots(img.dimensions.height(), config.dpi) as u32;
            let rsz = RowResizer::new(&img.image, w, h);
            (img, rsz, w, h)
        })
        .collect::<Vec<_>>();

    let mut combined_dims: Option<Box2D> = None;
    for img in &group.images {
        combined_dims = match combined_dims {
            Some(dims) => Some(dims.union(&img.dimensions)),
            None => Some(img.dimensions),
        };
    }

    let mut spans_by_y: BTreeMap<i32, Vec<(i32, i32, u8)>> = BTreeMap::new();
    for (fill, power) in &group.fills {
        for span in &fill.spans {
            if span.y >= y_min && span.x_right >= x_min {
                spans_by_y.entry(span.y).or_default().push((
                    span.x_left.max(x_min),
                    span.x_right,
                    *power,
                ));
            }
        }
    }

    let mut row_buf = vec![0u8; width];
    let mut img_row_buf = Vec::new();

    for y in row_order(y_min, y_max, config.raster_bottom_up) {
        row_buf.fill(0);

        if let Some(dims) = combined_dims {
            let x_dots = mm_to_dots(dims.min.x, config.dpi) as i32;
            let y_dots = mm_to_dots(dims.min.y, config.dpi) as i32;

            for (img, resizer, w, h) in &resizers {
                let offset_y = mm_to_dots(img.dimensions.min.y - dims.min.y, config.dpi) as i32;
                let row_y = y - (y_dots + offset_y);
                if row_y >= 0 && row_y < *h as i32 {
                    if img_row_buf.len() < *w as usize {
                        img_row_buf.resize(*w as usize, 0);
                    }
                    if let Some(img_slice) = img_row_buf.get_mut(..*w as usize) {
                        resizer.get_resized_row(row_y as u32, img_slice);
                        let offset_x =
                            mm_to_dots(img.dimensions.min.x - dims.min.x, config.dpi) as i32;
                        let img_x_dots = x_dots + offset_x;
                        for (x_idx, &g) in img_slice.iter().enumerate() {
                            let buf_idx = (img_x_dots + x_idx as i32 - x_min) as usize;
                            if let Some(cell) = row_buf.get_mut(buf_idx) {
                                let p = ((255u32 - u32::from(g)) * u32::from(layer.power)
                                    / u32::from(base_power))
                                    as u8;
                                *cell = (*cell).max(p);
                            }
                        }
                    }
                }
            }
        }

        // Overlay fills on non-image pixels
        if let Some(spans) = spans_by_y.get(&y) {
            for &(x_l, x_r, power) in spans {
                let power_byte = (u32::from(power) * 255 / u32::from(base_power)) as u8;
                let start = (x_l - x_min) as usize;
                let end = ((x_r - x_min + 1) as usize).min(width);
                if let Some(slice) = row_buf.get_mut(start..end) {
                    for b in slice {
                        if *b == 0 {
                            *b = power_byte;
                        }
                    }
                }
            }
        }

        driver.write_raster_line_3d(x_min as u32, y as u32, &row_buf)?;
    }

    driver.end_raster()
}
