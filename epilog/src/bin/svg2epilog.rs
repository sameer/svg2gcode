use std::{
    fs::File,
    io::{self, BufWriter, Write as _},
    path::PathBuf,
};

use clap::Parser;
use log::info;
use svg2epilog::{EpilogConfig, RasterConfig, VectorConfig, svg_to_epilog};
use svg2star::lower::ConversionOptions;

#[derive(Parser)]
#[command(
    name = "svg2epilog",
    about = "Convert an SVG file to Epilog laser cutter output"
)]
struct Opt {
    /// SVG file, or stdin.
    input: Option<PathBuf>,

    /// Output filepath, or stdout.
    #[arg(short, long)]
    out: Option<PathBuf>,

    /// Provide settings from a JSON file. Command-line flags override loaded values.
    #[arg(long)]
    settings: Option<PathBuf>,

    /// Export current settings to a JSON file instead of converting.
    ///
    /// Use `-` to export to standard out.
    #[arg(long)]
    export: Option<PathBuf>,

    /// Print job title (default: input filename stem)
    #[arg(long)]
    title: Option<String>,

    /// Enable or disable job autofocus.
    #[arg(long)]
    autofocus: Option<bool>,

    /// Device resolution in dots per inch (75, 150, 200, 300, 400, 600, 800, or 1200).
    ///
    /// Increasing this will significantly reduce speed, but improves quality.
    #[arg(long)]
    dpi: Option<u32>,

    /// CSS selector for each raster layer (repeatable; empty string matches all rasters).
    #[arg(long = "raster-selector")]
    raster_selectors: Vec<String>,

    /// Laser power (0–100) for each raster layer (repeatable, parallel with `--raster-selector`).
    #[arg(long = "raster-power")]
    raster_powers: Vec<u8>,

    /// Laser speed (0–100) for each raster layer (repeatable, parallel with `--raster-selector`).
    #[arg(long = "raster-speed")]
    raster_speeds: Vec<u8>,

    /// Engrave raster rows from bottom to top (reduces smoke haze with rear exhaust)
    #[arg(long)]
    raster_bottom_up: Option<bool>,

    /// Override machine raster air assist (omit to use machine setting).
    #[arg(long)]
    raster_air_assist: Option<bool>,

    /// SVG DPI for resolving pixel units.
    ///
    /// This usually does not need to change.
    #[arg(long)]
    svg_dpi: Option<f64>,

    /// Reorder paths to minimize job time.
    #[arg(long)]
    optimize: Option<bool>,

    /// CSS selector for each vector layer (repeatable; empty string matches all strokes).
    #[arg(long = "vector-selector")]
    vector_selectors: Vec<String>,

    /// Laser power (0–100) for each vector layer (repeatable, parallel with `--vector-selector`).
    #[arg(long = "vector-power")]
    vector_powers: Vec<u8>,

    /// Laser speed (0–100) for each vector layer (repeatable, parallel with `--vector-selector`).
    #[arg(long = "vector-speed")]
    vector_speeds: Vec<u8>,

    /// Pulse frequency in Hz (10–5000) for each vector layer (repeatable).
    #[arg(long = "vector-frequency")]
    vector_frequencies: Vec<u16>,

    /// Override machine vector air assist (omit to use machine setting).
    #[arg(long)]
    vector_air_assist: Option<bool>,
}

type BoxError = Box<dyn std::error::Error>;

fn main() -> Result<(), BoxError> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("svg2epilog=info"))
        .init();
    let opt = Opt::parse();

    let mut config = if let Some(path) = opt.settings {
        serde_json::from_reader(File::open(path)?)?
    } else {
        EpilogConfig {
            inner: svg2star::lower::ConversionConfig {
                origin: [Some(0.0), Some(0.0)],
                ..Default::default()
            },
            ..Default::default()
        }
    };

    if let Some(title) = opt.title {
        config.title = title;
    } else if config.title.is_empty() {
        config.title = opt.input.as_ref().and_then(|i| i.file_stem()).map_or_else(
            || "svg2epilog".to_string(),
            |s| s.to_string_lossy().into_owned(),
        );
    }

    if let Some(autofocus) = opt.autofocus {
        config.autofocus = autofocus;
    }
    if let Some(dpi) = opt.dpi {
        config.dpi = dpi;
        config.tolerance = 25.4 / f64::from(dpi);
    }
    if let Some(raster_bottom_up) = opt.raster_bottom_up {
        config.raster_bottom_up = raster_bottom_up;
    }
    if let Some(raster_air_assist) = opt.raster_air_assist {
        config.raster_air_assist = Some(raster_air_assist);
    }
    if let Some(svg_dpi) = opt.svg_dpi {
        config.inner.dpi = svg_dpi;
    }
    if let Some(optimize) = opt.optimize {
        config.inner.optimize_path_order = optimize;
    }
    if let Some(vector_air_assist) = opt.vector_air_assist {
        config.vector_air_assist = Some(vector_air_assist);
    }

    let n_cli_rasters = opt
        .raster_selectors
        .len()
        .max(opt.raster_powers.len())
        .max(opt.raster_speeds.len());
    if n_cli_rasters > 0 {
        config.rasters = (0..n_cli_rasters)
            .map(|i| {
                let default = RasterConfig::default();
                RasterConfig {
                    selector_filter: opt
                        .raster_selectors
                        .get(i)
                        .filter(|s| !s.is_empty())
                        .cloned(),
                    power: opt.raster_powers.get(i).copied().unwrap_or(default.power),
                    speed: opt.raster_speeds.get(i).copied().unwrap_or(default.speed),
                    air_assist: None,
                }
            })
            .collect();
    }

    let n_cli_vectors = opt
        .vector_selectors
        .len()
        .max(opt.vector_powers.len())
        .max(opt.vector_speeds.len())
        .max(opt.vector_frequencies.len());
    if n_cli_vectors > 0 {
        config.vectors = (0..n_cli_vectors)
            .map(|i| {
                let default = VectorConfig::default();
                VectorConfig {
                    selector_filter: opt
                        .vector_selectors
                        .get(i)
                        .filter(|s| !s.is_empty())
                        .cloned(),
                    power: opt.vector_powers.get(i).copied().unwrap_or(default.power),
                    speed: opt.vector_speeds.get(i).copied().unwrap_or(default.speed),
                    frequency: opt
                        .vector_frequencies
                        .get(i)
                        .copied()
                        .unwrap_or(default.frequency),
                    air_assist: None,
                }
            })
            .collect();
    }

    if let Some(export_path) = opt.export {
        let json = serde_json::to_vec_pretty(&config)?;
        if export_path.to_string_lossy() == "-" {
            io::stdout().write_all(&json)?;
        } else {
            File::create(export_path)?.write_all(&json)?;
        }
        return Ok(());
    }

    let svg_text = opt.input.as_ref().map_or_else(
        || {
            info!("Reading from standard input");
            std::io::read_to_string(std::io::stdin())
        },
        std::fs::read_to_string,
    )?;
    let doc = roxmltree::Document::parse(&svg_text)?;

    if let Some(path) = opt.out {
        let writer = BufWriter::new(File::create(&path)?);
        svg_to_epilog(&doc, &config, ConversionOptions::default(), writer)?;
    } else {
        let stdout = io::stdout().lock();
        let writer = BufWriter::new(stdout);
        svg_to_epilog(&doc, &config, ConversionOptions::default(), writer)?;
    }

    Ok(())
}
