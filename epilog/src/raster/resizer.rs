//! Separable row-by-row Lanczos3 image resizer.
//!
//! Resizing to match the target DPI can be done on the fly.
//! This means the memory usage of a custom separable resizer scales `O(width)` (sliding
//! window of cached rows), unlike standard 2D resizing which must allocate `O(width * height)`
//! for the entire output image.
//!
//! For example, upscaling an image to fill a 24"×12" bed at 1200 DPI (28,800×14,400 px) would
//! require ~415 MB for a full output buffer, whereas row-by-row streaming uses under 1 MB
//! of working memory.

use std::{cell::RefCell, collections::HashMap};

struct HorizontalContribution {
    src_col: usize,
    weight: f64,
}

/// Contribution of a single source row to a target row.
struct VerticalContribution {
    src_row: usize,
    weight: f64,
}

struct RowCache {
    rows: HashMap<usize, Vec<f32>>,
    free_rows: Vec<Vec<f32>>,
    accum: Vec<f64>,
}

/// Performs a Lanczos3 resize row-by-row using the separability of the 2D kernel.
///
/// Necessary because the final image can be quite large at high DPI.
pub struct RowResizer {
    luma8: image::GrayImage,
    horiz_contributions: Vec<Vec<HorizontalContribution>>,
    cache: RefCell<RowCache>,
    target_width: u32,
    contributions: Vec<Vec<VerticalContribution>>,
}

/// Support radius (lobes) for the Lanczos3 resampling kernel.
const LANCZOS_A: f32 = 3.;

/// Lanczos kernel with window size 3.
///
/// <https://en.wikipedia.org/wiki/Lanczos_resampling#Lanczos_kernel>
fn lanczos3_kernel(x: f32) -> f32 {
    fn sinc(x: f32) -> f32 {
        if x == 0.0 {
            1.0
        } else {
            let a = x * std::f32::consts::PI;
            a.sin() / a
        }
    }

    let x = x.abs();
    if x < LANCZOS_A {
        sinc(x) * sinc(x / LANCZOS_A)
    } else {
        0.0
    }
}

impl RowResizer {
    pub fn new(img: &image::DynamicImage, target_width: u32, target_height: u32) -> Self {
        let luma8 = if img.color().has_alpha() {
            let rgba = img.to_rgba8();
            let mut blended = image::ImageBuffer::new(img.width(), img.height());
            for (x, y, pixel) in rgba.enumerate_pixels() {
                let r = f32::from(pixel[0]);
                let g = f32::from(pixel[1]);
                let b = f32::from(pixel[2]);
                let a = f32::from(pixel[3]) / 255.0;

                // Alpha-blend over white background (white = 0% laser power)
                let br = r * a + 255.0 * (1.0 - a);
                let bg = g * a + 255.0 * (1.0 - a);
                let bb = b * a + 255.0 * (1.0 - a);

                let luma = (0.2126 * br + 0.7152 * bg + 0.0722 * bb)
                    .clamp(0.0, 255.0)
                    .round() as u8;
                blended.put_pixel(x, y, image::Luma([luma]));
            }
            blended
        } else {
            img.to_luma8()
        };
        let src_width = luma8.width();
        let src_height = luma8.height();

        let ratio_x = src_width as f32 / target_width as f32;
        let sratio_x = if ratio_x < 1.0 { 1.0 } else { ratio_x };
        let src_support_x = LANCZOS_A * sratio_x;

        let mut horiz_contributions = Vec::with_capacity(target_width as usize);
        for x in 0..target_width {
            let src_x = (f64::from(x) + 0.5) * f64::from(ratio_x);
            let left_x =
                ((src_x - f64::from(src_support_x)) as i32).clamp(0, src_width as i32 - 1) as usize;
            let right_x = ((src_x + f64::from(src_support_x)).ceil() as i32)
                .clamp(left_x as i32 + 1, src_width as i32) as usize;

            let mut col_contribs = Vec::new();
            let mut total_weight = 0.0f32;
            let src_x_kernel = src_x as f32 - 0.5;
            for src_col in left_x..right_x {
                let weight = lanczos3_kernel((src_col as f32 - src_x_kernel) / sratio_x);
                if weight != 0.0 {
                    col_contribs.push(HorizontalContribution {
                        src_col,
                        weight: f64::from(weight),
                    });
                    total_weight += weight;
                }
            }
            if total_weight > 0.0 {
                for contrib in &mut col_contribs {
                    contrib.weight /= f64::from(total_weight);
                }
            }
            horiz_contributions.push(col_contribs);
        }

        let ratio = src_height as f32 / target_height as f32;
        let sratio = if ratio < 1.0 { 1.0 } else { ratio };
        let src_support = LANCZOS_A * sratio;

        let mut contributions = Vec::with_capacity(target_height as usize);
        for y in 0..target_height {
            let src_y = (f64::from(y) + 0.5) * f64::from(ratio);
            let left =
                ((src_y - f64::from(src_support)) as i32).clamp(0, src_height as i32 - 1) as usize;
            let right = ((src_y + f64::from(src_support)).ceil() as i32)
                .clamp(left as i32 + 1, src_height as i32) as usize;

            let mut row_contribs = Vec::new();
            let mut total_weight = 0.0f32;
            let src_y_kernel = src_y as f32 - 0.5;
            for src_row in left..right {
                let weight = lanczos3_kernel((src_row as f32 - src_y_kernel) / sratio);
                if weight != 0.0 {
                    row_contribs.push(VerticalContribution {
                        src_row,
                        weight: f64::from(weight),
                    });
                    total_weight += weight;
                }
            }
            if total_weight > 0.0 {
                for contrib in &mut row_contribs {
                    contrib.weight /= f64::from(total_weight);
                }
            }
            contributions.push(row_contribs);
        }

        Self {
            luma8,
            horiz_contributions,
            cache: RefCell::new(RowCache {
                rows: HashMap::new(),
                free_rows: Vec::new(),
                accum: vec![0.0; target_width as usize],
            }),
            target_width,
            contributions,
        }
    }

    /// Compute the resized target row `y` on the fly into `row_buf`.
    pub fn get_resized_row(&self, y: u32, row_buf: &mut [u8]) {
        debug_assert_eq!(row_buf.len(), self.target_width as usize);
        let Some(row_contribs) = self.contributions.get(y as usize) else {
            return;
        };
        let width = self.target_width as usize;
        let mut cache = self.cache.borrow_mut();

        let min_src_row = row_contribs.iter().map(|c| c.src_row).min();
        let max_src_row = row_contribs.iter().map(|c| c.src_row).max();
        if let (Some(min), Some(max)) = (min_src_row, max_src_row) {
            let RowCache {
                rows, free_rows, ..
            } = &mut *cache;
            rows.retain(|&k, v| {
                if k >= min && k <= max {
                    true
                } else {
                    free_rows.push(std::mem::take(v));
                    false
                }
            });
        }

        for contrib in row_contribs {
            if !cache.rows.contains_key(&contrib.src_row) {
                let mut row = cache.free_rows.pop().unwrap_or_else(|| vec![0.0f32; width]);
                debug_assert_eq!(row.len(), width);
                for (cell, hcs) in row.iter_mut().zip(&self.horiz_contributions) {
                    let mut hval = 0.0f64;
                    for hc in hcs {
                        let pixel_val = f64::from(
                            self.luma8
                                .get_pixel(hc.src_col as u32, contrib.src_row as u32)[0],
                        ) / 255.0;
                        hval += pixel_val * hc.weight;
                    }
                    *cell = hval as f32;
                }
                cache.rows.insert(contrib.src_row, row);
            }
        }

        let RowCache { rows, accum, .. } = &mut *cache;
        accum.fill(0.0);
        for contrib in row_contribs {
            if let Some(cached_row) = rows.get(&contrib.src_row) {
                for (acc, &px) in accum.iter_mut().zip(cached_row) {
                    *acc += f64::from(px) * 255.0 * contrib.weight;
                }
            }
        }
        for (out, &val) in row_buf.iter_mut().zip(accum.iter()) {
            *out = val.clamp(0.0, 255.0).round() as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};
    use image::{
        DynamicImage, GrayImage,
        imageops::{self, FilterType},
    };

    use super::*;

    #[hegel::test]
    fn row_resizer_matches_2d_lanczos3(tc: TestCase) {
        let src_w = tc.draw(gs::integers::<u32>().min_value(1).max_value(20));
        let src_h = tc.draw(gs::integers::<u32>().min_value(1).max_value(20));
        let dst_w = tc.draw(gs::integers::<u32>().min_value(1).max_value(24));
        let dst_h = tc.draw(gs::integers::<u32>().min_value(1).max_value(24));
        let bottom_up = tc.draw(gs::booleans());

        let mut gray = GrayImage::new(src_w, src_h);
        for y in 0..src_h {
            for x in 0..src_w {
                let val = tc.draw(gs::integers::<u8>());
                gray.put_pixel(x, y, image::Luma([val]));
            }
        }
        let dynamic_img = DynamicImage::ImageLuma8(gray.clone());
        let resized_2d = imageops::resize(&gray, dst_w, dst_h, FilterType::Lanczos3);

        let row_resizer = RowResizer::new(&dynamic_img, dst_w, dst_h);
        let mut row_buf = vec![0u8; dst_w as usize];

        let ys: Vec<u32> = if bottom_up {
            (0..dst_h).rev().collect()
        } else {
            (0..dst_h).collect()
        };
        for y in ys {
            row_resizer.get_resized_row(y, &mut row_buf);
            for (x, &p_1d) in row_buf.iter().enumerate() {
                let p_2d = resized_2d.get_pixel(x as u32, y)[0];
                assert!(
                    p_1d.abs_diff(p_2d) <= 1,
                    "pixel ({x}, {y}) differed by > 1: row={p_1d}, 2d={p_2d} ({src_w}x{src_h} -> {dst_w}x{dst_h}, bottom_up={bottom_up})"
                );
            }
        }
    }

    #[hegel::test]
    fn constant_image_stays_constant(tc: TestCase) {
        let src_w = tc.draw(gs::integers::<u32>().min_value(1).max_value(20));
        let src_h = tc.draw(gs::integers::<u32>().min_value(1).max_value(20));
        let dst_w = tc.draw(gs::integers::<u32>().min_value(1).max_value(24));
        let dst_h = tc.draw(gs::integers::<u32>().min_value(1).max_value(24));
        let val = tc.draw(gs::integers::<u8>());

        let gray = GrayImage::from_pixel(src_w, src_h, image::Luma([val]));
        let row_resizer = RowResizer::new(&DynamicImage::ImageLuma8(gray), dst_w, dst_h);
        let mut row_buf = vec![0u8; dst_w as usize];

        for y in 0..dst_h {
            row_resizer.get_resized_row(y, &mut row_buf);
            assert!(
                row_buf.iter().all(|&px| px == val),
                "constant image {val} drifted on row {y} ({src_w}x{src_h} -> {dst_w}x{dst_h}): {row_buf:?}"
            );
        }
    }
}
