//! Printer Job Language backend using HPGL for vector graphics and PCL for raster images.
//!
//! For now, this crate only supports the Epilog Mini (Legend) laser cutter.

#![cfg_attr(not(test), deny(unused_crate_dependencies))]

use std::{
    fmt,
    io::{self, Write},
};

use clap as _;
use env_logger as _;
use log as _;
use roxmltree::Document;
use serde_json as _;
use svg2star::{
    geom::primitives::{Box2D, Point},
    lower::{ConversionConfig, ConversionOptions, svg_to_turtle},
    turtle::{CoordinateSystem, elements::RasterImage},
};

mod config;
mod driver;
pub mod lpd;
mod packbits;
pub mod preview;
mod raster;
pub mod simulator;
mod vector;

pub use config::{EpilogConfig, RasterConfig, VectorConfig};
pub use driver::EpilogDriver;
use raster::{RasterElement, RasterTurtle, draw_raster_groups, group_raster_elements};
use vector::{FlattenedVectorCommand, RasterFill, VectorSnippetTurtle};

/// Epilog Mini firmware overscans 0.67" (~17 mm) per side on raster turnarounds, merge X gaps narrower than two turnarounds (mm).
const RASTER_MERGE_MARGIN_X_MM: f64 = 2.0 * 0.67 * 25.4;

/// Epilog Mini firmware caps raster X at 100k counts/s and vector/slew at 5k counts/s (20x ratio at 100% speed).
const RASTER_TO_SLEW_SPEED_RATIO: f64 = 100_000.0 / 5_000.0;

/// Blank rows are skipped and groups are Y-sorted, only merge vertically stacked blocks within this Y gap (mm).
const RASTER_MERGE_MARGIN_Y_MM: f64 = 5.0;

/// Integer 2D point in device-dot coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Dot {
    x: i32,
    y: i32,
}

impl Dot {
    const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// Axis-aligned bounding box in integer device-dot coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DotBox {
    min: Dot,
    max: Dot,
}

impl DotBox {
    const fn new(min: Dot, max: Dot) -> Self {
        Self { min, max }
    }

    const fn width(&self) -> i32 {
        self.max.x - self.min.x
    }

    const fn height(&self) -> i32 {
        self.max.y - self.min.y
    }

    fn union(&self, other: &Self) -> Self {
        Self {
            min: Dot::new(self.min.x.min(other.min.x), self.min.y.min(other.min.y)),
            max: Dot::new(self.max.x.max(other.max.x), self.max.y.max(other.max.y)),
        }
    }
}

/// Converts millimeters to device dots at the given DPI.
fn mm_to_dots(mm: f64, dpi: u32) -> f64 {
    (mm * f64::from(dpi) / 25.4).round()
}

/// Converts an SVG document to an Epilog laser cutter PCL job stream and writes it to `writer`.
#[allow(clippy::needless_pass_by_value)]
pub fn svg_to_epilog<W: Write + fmt::Debug>(
    doc: &Document,
    config: &EpilogConfig,
    options: ConversionOptions,
    writer: W,
) -> Result<(), io::Error> {
    config
        .validate()
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;

    let mut driver = EpilogDriver::new(writer, config.dpi);
    driver.begin_job(&config.title, config.autofocus)?;

    let base_inner = ConversionConfig {
        origin: [None, None],
        ..config.inner.clone()
    };

    let raster_layers = collect_raster_layers(doc, config, &base_inner, &options);
    let shift = compute_origin_shift(doc, config, &base_inner, &options, &raster_layers);
    let vector_layers = collect_vector_layers(doc, config, &base_inner, &options);

    let margin_y_dots = mm_to_dots(RASTER_MERGE_MARGIN_Y_MM, config.dpi).round() as i32;
    for (layer_cfg, images, fills) in raster_layers {
        let raster_elements =
            prepare_raster_elements(images, fills, shift, config.dpi, layer_cfg.power);
        if raster_elements.is_empty() {
            continue;
        }
        // Backtracking Y across a block costs (raster_speed / slew_speed) per row of vertical overlap.
        let y_backtrack_mm = (RASTER_TO_SLEW_SPEED_RATIO * f64::from(layer_cfg.speed) / 100.0)
            * (25.4 / f64::from(config.dpi));
        let margin_x_dots =
            mm_to_dots(RASTER_MERGE_MARGIN_X_MM + y_backtrack_mm, config.dpi).round() as i32;
        let mut raster_groups =
            group_raster_elements(raster_elements, margin_x_dots, margin_y_dots);
        draw_raster_groups(&mut driver, config, layer_cfg, &mut raster_groups)?;
    }

    emit_vector_layers(&mut driver, config, vector_layers, shift)?;

    driver.end_job()
}

fn collect_raster_layers<'a>(
    doc: &Document,
    config: &'a EpilogConfig,
    base_inner: &ConversionConfig,
    options: &ConversionOptions,
) -> Vec<(&'a RasterConfig, Vec<RasterImage>, Vec<RasterFill>)> {
    let vector_selectors: Vec<&str> = config
        .vectors
        .iter()
        .filter_map(|c| c.selector_filter.as_deref())
        .collect();

    config
        .rasters
        .iter()
        .map(|layer_cfg| {
            let image_filter = match (
                config.inner.selector_filter.as_deref(),
                layer_cfg.selector_filter.as_deref(),
            ) {
                (Some(global), Some(layer)) => format!("image:is({global}):is({layer})"),
                (Some(sel), None) | (None, Some(sel)) => format!("image:is({sel})"),
                (None, None) => "image".to_string(),
            };
            let images = svg_to_turtle(
                doc,
                &ConversionConfig {
                    selector_filter: Some(image_filter),
                    optimize_path_order: false,
                    ..base_inner.clone()
                },
                options.clone(),
                RasterTurtle::default(),
                CoordinateSystem::YDown,
            )
            .into_inner();

            let fill_filter = if let Some(layer) = layer_cfg.selector_filter.as_deref() {
                format!(":is({layer}):not(image)")
            } else if vector_selectors.is_empty() {
                ":not(image)".to_string()
            } else {
                format!(":not(image):not({})", vector_selectors.join("):not("))
            };
            let fills = svg_to_turtle(
                doc,
                &ConversionConfig {
                    selector_filter: Some(fill_filter),
                    optimize_path_order: false,
                    ..base_inner.clone()
                },
                options.clone(),
                VectorSnippetTurtle::new(config.dpi, config.tolerance),
                CoordinateSystem::YDown,
            )
            .into_strokes_and_fills()
            .1;

            (layer_cfg, images, fills)
        })
        .collect()
}

fn compute_origin_shift(
    doc: &Document,
    config: &EpilogConfig,
    base_inner: &ConversionConfig,
    options: &ConversionOptions,
    raster_layers: &[(&RasterConfig, Vec<RasterImage>, Vec<RasterFill>)],
) -> Dot {
    let [Some(target_ox), Some(target_oy)] = config.inner.origin else {
        return Dot::new(0, 0);
    };

    let doc_turtle = svg_to_turtle(
        doc,
        base_inner,
        options.clone(),
        VectorSnippetTurtle::new(config.dpi, config.tolerance),
        CoordinateSystem::YDown,
    );
    let (doc_strokes, doc_fills) = doc_turtle.into_strokes_and_fills();
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;

    for (_, images, _) in raster_layers {
        for img in images {
            min_x = min_x.min(mm_to_dots(img.dimensions.min.x, config.dpi) as i32);
            min_y = min_y.min(mm_to_dots(img.dimensions.min.y, config.dpi) as i32);
        }
    }
    for stroke in &doc_strokes {
        let (FlattenedVectorCommand::MoveTo(x, y) | FlattenedVectorCommand::LineTo(x, y)) = stroke;
        min_x = min_x.min(*x);
        min_y = min_y.min(*y);
    }
    for fill in &doc_fills {
        min_x = min_x.min(fill.bbox.min.x);
        min_y = min_y.min(fill.bbox.min.y);
    }

    if min_x != i32::MAX && min_y != i32::MAX {
        let target_x = mm_to_dots(target_ox, config.dpi) as i32;
        let target_y = mm_to_dots(target_oy, config.dpi) as i32;
        Dot::new(target_x - min_x, target_y - min_y)
    } else {
        Dot::new(0, 0)
    }
}

fn collect_vector_layers<'a>(
    doc: &Document,
    config: &'a EpilogConfig,
    base_inner: &ConversionConfig,
    options: &ConversionOptions,
) -> Vec<(&'a VectorConfig, Vec<FlattenedVectorCommand>)> {
    config
        .vectors
        .iter()
        .map(|layer_cfg| {
            let filter = layer_cfg.selector_filter.as_ref().map_or_else(
                || ":not(image)".to_string(),
                |selector| format!(":is({selector}):not(image)"),
            );
            let conv = ConversionConfig {
                selector_filter: Some(filter),
                ..base_inner.clone()
            };
            let turtle = svg_to_turtle(
                doc,
                &conv,
                options.clone(),
                VectorSnippetTurtle::new(config.dpi, config.tolerance),
                CoordinateSystem::YDown,
            );
            (layer_cfg, turtle.into_strokes_and_fills().0)
        })
        .collect()
}

fn prepare_raster_elements(
    raster_images: Vec<RasterImage>,
    general_fills: Vec<RasterFill>,
    shift: Dot,
    dpi: u32,
    power: u8,
) -> Vec<(RasterElement, DotBox)> {
    let mut elements = Vec::new();
    let dots_to_mm = 25.4 / f64::from(dpi);
    let shift_mm_x = f64::from(shift.x) * dots_to_mm;
    let shift_mm_y = f64::from(shift.y) * dots_to_mm;

    for mut img in raster_images {
        img.dimensions = Box2D::new(
            Point::new(
                img.dimensions.min.x + shift_mm_x,
                img.dimensions.min.y + shift_mm_y,
            ),
            Point::new(
                img.dimensions.max.x + shift_mm_x,
                img.dimensions.max.y + shift_mm_y,
            ),
        );
        let x_dots = mm_to_dots(img.dimensions.min.x, dpi) as i32;
        let y_dots = mm_to_dots(img.dimensions.min.y, dpi) as i32;
        let w_dots = mm_to_dots(img.dimensions.width(), dpi) as i32;
        let h_dots = mm_to_dots(img.dimensions.height(), dpi) as i32;
        let bbox = DotBox::new(
            Dot::new(x_dots, y_dots),
            Dot::new(x_dots + w_dots - 1, y_dots + h_dots - 1),
        );
        elements.push((RasterElement::Image(img), bbox));
    }

    let page_w_threshold = mm_to_dots(200.0, dpi) as i32;
    let page_h_threshold = mm_to_dots(180.0, dpi) as i32;

    for mut fill in general_fills {
        fill.bbox = DotBox::new(
            Dot::new(fill.bbox.min.x + shift.x, fill.bbox.min.y + shift.y),
            Dot::new(fill.bbox.max.x + shift.x, fill.bbox.max.y + shift.y),
        );
        for span in &mut fill.spans {
            span.y += shift.y;
            span.x_left += shift.x;
            span.x_right += shift.x;
        }

        // Ignore full-canvas background/bounding page frames (e.g. >= 200mm x 180mm)
        if fill.bbox.width() >= page_w_threshold && fill.bbox.height() >= page_h_threshold {
            continue;
        }
        let bbox = fill.bbox;
        elements.push((RasterElement::Fill { fill, power }, bbox));
    }

    elements
}

fn emit_vector_layers<W: Write>(
    driver: &mut EpilogDriver<W>,
    config: &EpilogConfig,
    vector_layers: Vec<(&VectorConfig, Vec<FlattenedVectorCommand>)>,
    shift: Dot,
) -> io::Result<()> {
    for (layer_cfg, strokes) in vector_layers {
        if strokes.is_empty() {
            continue;
        }
        driver.set_vector_settings(
            layer_cfg.power,
            layer_cfg.speed,
            layer_cfg.frequency,
            layer_cfg.air_assist.or(config.vector_air_assist),
        )?;
        for cmd in strokes {
            match cmd {
                FlattenedVectorCommand::MoveTo(x, y) => driver.move_to(x + shift.x, y + shift.y)?,
                FlattenedVectorCommand::LineTo(x, y) => driver.line_to(x + shift.x, y + shift.y)?,
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simulator::{LaserEvent, RasterMode, Simulator};

    #[test]
    fn test_negative_coordinates_clipping() {
        let svg_text = r#"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg"
     xmlns:xlink="http://www.w3.org/1999/xlink"
     width="50mm" height="50mm"
     viewBox="0 0 188.976 188.976">
  <!-- Out of bounds raster image starting at negative coordinates (should be skipped) -->
  <image x="-200" y="-200" width="80" height="80"
         xlink:href="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAAAAADhZOFXAAAAKklEQVR4nGNgEFIx84jOrYfRExmg9GIGKL2NAUqfYIDStxig9BsGKP0fAIisH8J8JelJAAAAAElFTkSuQmCC"/>
  <!-- Out of bounds path (filled rect) that should be cropped to positive quadrant -->
  <rect x="-10" y="-10" width="20" height="20" fill="black" />
</svg>
"#;

        let doc = roxmltree::Document::parse(svg_text).unwrap();
        let dpi = 600u32;
        let config = EpilogConfig {
            inner: ConversionConfig {
                dpi: 96.0,
                origin: [Some(0.0), Some(0.0)],
                extra_attribute_name: None,
                optimize_path_order: false,
                selector_filter: None,
                starting_point: [None; 2],
                ..Default::default()
            },
            title: "negative-test".to_string(),
            autofocus: false,
            tolerance: 25.4 / f64::from(dpi),
            dpi,
            rasters: vec![RasterConfig {
                power: 70,
                speed: 60,
                ..Default::default()
            }],
            raster_bottom_up: false,
            raster_air_assist: None,
            vectors: vec![VectorConfig {
                power: 80,
                ..Default::default()
            }],
            vector_air_assist: None,
        };

        let mut data = vec![];
        svg_to_epilog(&doc, &config, ConversionOptions::default(), &mut data)
            .expect("SVG conversion failed");

        let events = Simulator::parse(&data).expect("simulator parse failed");

        let mut found_raster = false;
        for event in &events {
            match event {
                LaserEvent::BeginRaster {
                    mode,
                    width,
                    height,
                    power,
                    ..
                } => {
                    if *power > 0 {
                        assert_eq!(*mode, RasterMode::Bitmap);
                        assert!(*width < 5000, "Raster width is too large: {width}");
                        assert!(*height < 5000, "Raster height is too large: {height}");
                        found_raster = true;
                    }
                }
                LaserEvent::RasterRow { x, y, .. } => {
                    assert!(*x < 5000, "Raster row X is too large: {x}");
                    assert!(*y < 5000, "Raster row Y is too large: {y}");
                }
                _ => {}
            }
        }
        assert!(
            found_raster,
            "No raster events found, but filled rect should have been rendered"
        );
    }

    #[test]
    fn test_negative_coordinates_image_only() {
        let svg_text = r#"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg"
     xmlns:xlink="http://www.w3.org/1999/xlink"
     width="50mm" height="50mm"
     viewBox="0 0 188.976 188.976">
  <!-- Out of bounds raster image starting at negative coordinates (should be skipped) -->
  <image x="-200" y="-200" width="80" height="80"
         xlink:href="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAAAAADhZOFXAAAAKklEQVR4nGNgEFIx84jOrYfRExmg9GIGKL2NAUqfYIDStxig9BsGKP0fAIisH8J8JelJAAAAAElFTkSuQmCC"/>
</svg>
"#;

        let doc = roxmltree::Document::parse(svg_text).unwrap();
        let dpi = 600u32;
        let config = EpilogConfig {
            inner: ConversionConfig {
                dpi: 96.0,
                origin: [Some(0.0), Some(0.0)],
                extra_attribute_name: None,
                optimize_path_order: false,
                selector_filter: None,
                starting_point: [None; 2],
                ..Default::default()
            },
            title: "negative-image-only-test".to_string(),
            autofocus: false,
            tolerance: 25.4 / f64::from(dpi),
            dpi,
            rasters: vec![RasterConfig {
                power: 70,
                speed: 60,
                ..Default::default()
            }],
            raster_bottom_up: false,
            raster_air_assist: None,
            vectors: vec![],
            vector_air_assist: None,
        };

        let mut data = vec![];
        svg_to_epilog(&doc, &config, ConversionOptions::default(), &mut data)
            .expect("SVG conversion failed");

        let events = Simulator::parse(&data).expect("simulator parse failed");

        for event in &events {
            if let LaserEvent::RasterRow { .. } = event {
                panic!("Should not generate raster rows for out-of-bounds image");
            }
        }
    }

    #[test]
    fn test_partially_out_of_bounds_image_cropping() {
        let svg_text = r#"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg"
     xmlns:xlink="http://www.w3.org/1999/xlink"
     width="50mm" height="50mm"
     viewBox="0 0 188.976 188.976">
  <!-- Partially out of bounds raster image (should be cropped and rendered) -->
  <image x="-10" y="-10" width="80" height="80"
         xlink:href="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAAAAADhZOFXAAAAKklEQVR4nGNgEFIx84jOrYfRExmg9GIGKL2NAUqfYIDStxig9BsGKP0fAIisH8J8JelJAAAAAElFTkSuQmCC"/>
</svg>
"#;

        let doc = roxmltree::Document::parse(svg_text).unwrap();
        let dpi = 600u32;
        let config = EpilogConfig {
            inner: ConversionConfig {
                dpi: 96.0,
                origin: [Some(0.0), Some(0.0)],
                extra_attribute_name: None,
                optimize_path_order: false,
                selector_filter: None,
                starting_point: [None; 2],
                ..Default::default()
            },
            title: "partial-image-test".to_string(),
            autofocus: false,
            tolerance: 25.4 / f64::from(dpi),
            dpi,
            rasters: vec![RasterConfig {
                power: 70,
                speed: 60,
                ..Default::default()
            }],
            raster_bottom_up: false,
            raster_air_assist: None,
            vectors: vec![],
            vector_air_assist: None,
        };

        let mut data = vec![];
        svg_to_epilog(&doc, &config, ConversionOptions::default(), &mut data)
            .expect("SVG conversion failed");

        let events = Simulator::parse(&data).expect("simulator parse failed");

        let mut found_raster = false;
        for event in &events {
            if let LaserEvent::BeginRaster {
                power,
                width,
                height,
                ..
            } = event
                && *power > 0
            {
                assert!(*width > 0, "Raster width should be positive");
                assert!(*height > 0, "Raster height should be positive");
                found_raster = true;
            }
        }
        assert!(
            found_raster,
            "Should have rendered the cropped raster image"
        );
    }
}
