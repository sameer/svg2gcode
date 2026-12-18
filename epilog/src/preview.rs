//! Render Epilog PCL job streams or decoded [`LaserEvent`]s to a power-heatmap preview SVG.

use std::io::{self, Cursor, Write};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{ImageFormat, Rgba, RgbaImage};

use crate::simulator::{LaserEvent, RasterMode, Simulator};

fn vector_power_to_rgb(p_percent: u8) -> (u8, u8, u8) {
    let t = (f32::from(p_percent) / 100.0).clamp(0.0, 1.0);
    if t == 0.0 {
        (102, 102, 119)
    } else if t < 0.25 {
        let ratio = t / 0.25;
        (
            0,
            (220.0 + 35.0 * ratio) as u8,
            (255.0 * (1.0 - ratio)) as u8,
        )
    } else if t < 0.50 {
        let ratio = (t - 0.25) / 0.25;
        ((255.0 * ratio) as u8, 255, 0)
    } else if t < 0.75 {
        let ratio = (t - 0.50) / 0.25;
        (255, (255.0 * (1.0 - 0.5 * ratio)) as u8, 0)
    } else {
        let ratio = (t - 0.75) / 0.25;
        (255, (128.0 * (1.0 - ratio)) as u8, (80.0 * ratio) as u8)
    }
}

fn raster_power_to_rgba(power: u8, max_power: u8) -> Rgba<u8> {
    if power == 0 || max_power == 0 {
        return Rgba([0, 0, 0, 0]);
    }
    let norm = f32::from(power) / f32::from(max_power);
    let red = (255.0 * (1.2 * norm + 0.2)).clamp(0.0, 255.0) as u8;
    let green = (255.0 * (0.8 * (1.0 - norm))).clamp(0.0, 255.0) as u8;
    let blue = (255.0 * (0.2 * (1.0 - norm))).clamp(0.0, 255.0) as u8;
    let alpha = (255.0 * (0.3 + 0.7 * norm)).clamp(0.0, 255.0) as u8;
    Rgba([red, green, blue, alpha])
}

struct VectorPath {
    color: (u8, u8, u8),
    pts: Vec<(i32, i32)>,
}

/// Summary statistics returned after rendering a preview SVG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewStats {
    pub vector_paths: usize,
    pub raster_dots: usize,
}

struct PreviewScene {
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
    job_dpi: f64,
    vector_paths: Vec<VectorPath>,
    raster_dots: Vec<(i32, i32, u8)>,
}

impl PreviewScene {
    fn from_events(events: &[LaserEvent]) -> Self {
        let mut scene = Self {
            min_x: i32::MAX,
            max_x: i32::MIN,
            min_y: i32::MAX,
            max_y: i32::MIN,
            job_dpi: 600.0,
            vector_paths: Vec::new(),
            raster_dots: Vec::new(),
        };
        let mut current_mode = RasterMode::Bitmap;
        let mut current_vec_color = (0xff, 0x00, 0x55);

        for event in events {
            match event {
                LaserEvent::BeginRaster { mode, dpi, .. } => {
                    current_mode = mode.clone();
                    if *dpi > 0 {
                        scene.job_dpi = f64::from(*dpi);
                    }
                }
                LaserEvent::VectorSettings { power, .. } => {
                    current_vec_color = vector_power_to_rgb(*power);
                }
                LaserEvent::RasterRow { x, y, rtl, data } => {
                    scene.push_raster_row(&current_mode, *x, *y, *rtl, data);
                }
                LaserEvent::MoveTo { x, y } => {
                    scene.expand_bounds(*x, *y);
                    scene.vector_paths.push(VectorPath {
                        color: current_vec_color,
                        pts: vec![(*x, *y)],
                    });
                }
                LaserEvent::LineTo { x, y } => {
                    scene.expand_bounds(*x, *y);
                    if let Some(last) = scene.vector_paths.last_mut() {
                        last.pts.push((*x, *y));
                    } else {
                        scene.vector_paths.push(VectorPath {
                            color: current_vec_color,
                            pts: vec![(*x, *y)],
                        });
                    }
                }
                _ => {}
            }
        }

        if scene.min_x == i32::MAX {
            scene.min_x = 0;
            scene.max_x = 1200;
            scene.min_y = 0;
            scene.max_y = 1200;
        }
        scene
    }

    fn expand_bounds(&mut self, x: i32, y: i32) {
        self.min_x = self.min_x.min(x);
        self.max_x = self.max_x.max(x);
        self.min_y = self.min_y.min(y);
        self.max_y = self.max_y.max(y);
    }

    fn push_raster_row(&mut self, mode: &RasterMode, x: u32, y: u32, rtl: bool, data: &[u8]) {
        let py = y as i32;
        match mode {
            RasterMode::Bitmap => {
                let n_bits = data.len() as u32 * 8;
                let mut bit_off = 0u32;
                for &byte in data {
                    if byte != 0 {
                        for bit in 0..8 {
                            if (byte >> (7 - bit)) & 1 != 0 {
                                let px = if rtl {
                                    x as i32 + (n_bits.saturating_sub(1) - bit_off) as i32
                                } else {
                                    x as i32 + bit_off as i32
                                };
                                self.expand_bounds(px, py);
                                self.raster_dots.push((px, py, 255));
                            }
                            bit_off += 1;
                        }
                    } else {
                        bit_off += 8;
                    }
                }
            }
            RasterMode::Greyscale3D => {
                let n_pix = data.len() as u32;
                for (pixel_idx, &pval) in data.iter().enumerate() {
                    if pval > 0 {
                        let px = if rtl {
                            x as i32 + (n_pix.saturating_sub(1) - pixel_idx as u32) as i32
                        } else {
                            x as i32 + pixel_idx as i32
                        };
                        self.expand_bounds(px, py);
                        self.raster_dots.push((px, py, pval));
                    }
                }
            }
        }
    }
}

/// Parse a raw Epilog PCL byte stream and write a power-heatmap preview SVG to `writer`.
pub fn epilog_to_svg<W: Write>(pcl: &[u8], writer: W) -> io::Result<PreviewStats> {
    let events =
        Simulator::parse(pcl).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    events_to_svg(&events, writer)
}

/// Render decoded [`LaserEvent`]s as a power-heatmap preview SVG directly to `writer`.
pub fn events_to_svg<W: Write>(events: &[LaserEvent], mut writer: W) -> io::Result<PreviewStats> {
    let scene = PreviewScene::from_events(events);
    let stats = PreviewStats {
        vector_paths: scene.vector_paths.len(),
        raster_dots: scene.raster_dots.len(),
    };

    let margin = 50;
    let vb_min_x = scene.min_x - margin;
    let vb_min_y = scene.min_y - margin;
    let vb_w = (scene.max_x - scene.min_x + 2 * margin).max(100);
    let vb_h = (scene.max_y - scene.min_y + 2 * margin).max(100);
    let width_in = f64::from(vb_w) / scene.job_dpi;
    let height_in = f64::from(vb_h) / scene.job_dpi;

    writeln!(
        writer,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width_in:.2}in\" height=\"{height_in:.2}in\" viewBox=\"{vb_min_x} {vb_min_y} {vb_w} {vb_h}\">\n  <rect x=\"{vb_min_x}\" y=\"{vb_min_y}\" width=\"{vb_w}\" height=\"{vb_h}\" fill=\"#14141e\"/>"
    )?;
    write_raster_layer(&mut writer, &scene.raster_dots)?;
    write_vector_layer(&mut writer, &scene.vector_paths)?;
    write_legend(&mut writer)?;
    writeln!(writer, "</svg>")?;

    Ok(stats)
}

fn write_raster_layer<W: Write>(writer: &mut W, raster_dots: &[(i32, i32, u8)]) -> io::Result<()> {
    writeln!(
        writer,
        "  <!-- Raster Heatmap Layer -->\n  <g id=\"raster-heatmap\">"
    )?;
    if !raster_dots.is_empty() {
        let mut r_min_x = i32::MAX;
        let mut r_max_x = i32::MIN;
        let mut r_min_y = i32::MAX;
        let mut r_max_y = i32::MIN;
        let mut max_raster_power = 0u8;
        for &(x, y, p) in raster_dots {
            r_min_x = r_min_x.min(x);
            r_max_x = r_max_x.max(x);
            r_min_y = r_min_y.min(y);
            r_max_y = r_max_y.max(y);
            max_raster_power = max_raster_power.max(p);
        }
        let r_w = (r_max_x - r_min_x + 1) as u32;
        let r_h = (r_max_y - r_min_y + 1) as u32;
        let mut img = RgbaImage::new(r_w, r_h);
        for &(x, y, p) in raster_dots {
            let rgba = raster_power_to_rgba(p, max_raster_power);
            if rgba[3] > 0 {
                img.put_pixel((x - r_min_x) as u32, (y - r_min_y) as u32, rgba);
            }
        }
        let mut png_bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .map_err(io::Error::other)?;
        let b64 = STANDARD.encode(&png_bytes);
        writeln!(
            writer,
            "    <image x=\"{r_min_x}\" y=\"{r_min_y}\" width=\"{r_w}\" height=\"{r_h}\" image-rendering=\"pixelated\" href=\"data:image/png;base64,{b64}\"/>"
        )?;
    }
    writeln!(writer, "  </g>")
}

fn write_vector_layer<W: Write>(writer: &mut W, vector_paths: &[VectorPath]) -> io::Result<()> {
    writeln!(
        writer,
        "  <!-- Vector Paths Layer -->\n  <g id=\"vector-paths\">"
    )?;
    for path in vector_paths {
        let Some((first, rest)) = path.pts.split_first() else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }
        write!(writer, "    <path d=\"M {},{}", first.0, first.1)?;
        for pt in rest {
            write!(writer, " L {},{}", pt.0, pt.1)?;
        }
        let (r, g, b) = path.color;
        writeln!(
            writer,
            "\" stroke=\"#{r:02x}{g:02x}{b:02x}\" stroke-width=\"5\" stroke-linecap=\"round\" stroke-linejoin=\"round\" fill=\"none\"/>",
        )?;
    }
    writeln!(writer, "  </g>")
}

fn write_legend<W: Write>(writer: &mut W) -> io::Result<()> {
    writeln!(
        writer,
        "  <!-- Legend -->\n  <g id=\"legend\" transform=\"translate(30, 30)\">\n    <rect width=\"280\" height=\"75\" rx=\"8\" fill=\"rgba(0,0,0,0.85)\" stroke=\"#333344\" stroke-width=\"2\"/>\n    <text x=\"15\" y=\"25\" fill=\"#ffffff\" font-family=\"sans-serif\" font-size=\"14\" font-weight=\"bold\">Laser Power Heatmap</text>"
    )?;
    for i in 0..250 {
        let p_pct = (100.0 * (i as f32 / 250.0)) as u8;
        let (r, g, b) = vector_power_to_rgb(p_pct);
        writeln!(
            writer,
            "    <rect x=\"{}\" y=\"35\" width=\"1\" height=\"12\" fill=\"rgb({r},{g},{b})\"/>",
            15 + i,
        )?;
    }
    writeln!(
        writer,
        "    <text x=\"15\" y=\"62\" fill=\"#aaaaaa\" font-family=\"sans-serif\" font-size=\"10\">0% (Low)</text>\n    <text x=\"125\" y=\"62\" fill=\"#aaaaaa\" font-family=\"sans-serif\" font-size=\"10\" text-anchor=\"middle\">50%</text>\n    <text x=\"265\" y=\"62\" fill=\"#aaaaaa\" font-family=\"sans-serif\" font-size=\"10\" text-anchor=\"end\">100% (Full Power)</text>\n  </g>"
    )
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};

    use super::*;
    use crate::EpilogDriver;

    #[hegel::test]
    fn preview_always_produces_valid_xml_and_consistent_stats(tc: TestCase) {
        let dpi = tc.draw(gs::sampled_from(&[75u32, 150, 300, 600, 1200]));
        let has_raster = tc.draw(gs::booleans());
        let has_vector = tc.draw(gs::booleans());

        let mut prn = Vec::new();
        let mut driver = EpilogDriver::new(&mut prn, dpi);
        driver.begin_job("preview-test", false).unwrap();

        let mut expected_raster_dots = 0usize;
        if has_raster {
            let is_3d = tc.draw(gs::booleans());
            let bottom_up = tc.draw(gs::booleans());
            let power = tc.draw(gs::integers::<u8>().min_value(1).max_value(100));
            let n_rows = tc.draw(gs::integers::<usize>().min_value(1).max_value(4));
            let row_len = tc.draw(gs::integers::<usize>().min_value(1).max_value(4));
            let block_w = if is_3d {
                row_len as u32
            } else {
                (row_len * 8) as u32
            };
            if is_3d {
                driver
                    .begin_raster_3d(power, 80, block_w, n_rows as u32, bottom_up, None)
                    .unwrap();
                tc.event("3d_raster");
            } else {
                driver
                    .begin_raster(power, 80, block_w, n_rows as u32, bottom_up, None)
                    .unwrap();
                tc.event("binary_raster");
            }
            for y in 0..n_rows {
                let row = tc.draw(
                    gs::vecs(gs::integers::<u8>())
                        .min_size(row_len)
                        .max_size(row_len),
                );
                if is_3d {
                    expected_raster_dots += row.iter().filter(|&&b| b > 0).count();
                    driver.write_raster_line_3d(0, y as u32, &row).unwrap();
                } else {
                    expected_raster_dots +=
                        row.iter().map(|b| b.count_ones() as usize).sum::<usize>();
                    driver.write_raster_line(0, y as u32, &row).unwrap();
                }
            }
            driver.end_raster().unwrap();
        }

        let mut expected_paths = 0usize;
        if has_vector {
            let power = tc.draw(gs::integers::<u8>().min_value(0).max_value(100));
            driver.set_vector_settings(power, 50, 500, None).unwrap();
            let n_paths = tc.draw(gs::integers::<usize>().min_value(1).max_value(4));
            for _ in 0..n_paths {
                let x0 = tc.draw(gs::integers::<i32>().min_value(0).max_value(1000));
                let y0 = tc.draw(gs::integers::<i32>().min_value(0).max_value(1000));
                let x1 = tc.draw(gs::integers::<i32>().min_value(0).max_value(1000));
                let y1 = tc.draw(gs::integers::<i32>().min_value(0).max_value(1000));
                driver.move_to(x0, y0).unwrap();
                driver.line_to(x1, y1).unwrap();
                expected_paths += 1;
            }
            tc.event("vectors");
        }

        driver.end_job().unwrap();

        let mut svg_bytes = Vec::new();
        let stats = epilog_to_svg(&prn, &mut svg_bytes).expect("epilog_to_svg");
        let svg = String::from_utf8(svg_bytes).expect("valid UTF-8 SVG");

        // Must always parse as valid XML with an <svg> root.
        let doc = roxmltree::Document::parse(&svg).expect("preview SVG must be valid XML");
        assert_eq!(doc.root_element().tag_name().name(), "svg");
        assert_eq!(stats.vector_paths, expected_paths);
        assert_eq!(stats.raster_dots, expected_raster_dots);
        assert_eq!(
            svg.contains("data:image/png;base64,"),
            expected_raster_dots > 0
        );
    }
}
