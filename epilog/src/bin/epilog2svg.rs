use std::{
    fs::File,
    io::{self, BufWriter, Read},
    path::PathBuf,
    time::Instant,
};

use clap::Parser;
use log::info;
use svg2epilog::preview::epilog_to_svg;

#[derive(Debug, Parser)]
#[command(
    name = "epilog2svg",
    version,
    author,
    about = "Generates a prview for an Epilog laser cutter job"
)]
struct Opt {
    /// A file path to an Epilog job file, else reads from stdin
    file: Option<PathBuf>,

    /// Output file path (overwrites old files), else writes to stdout
    #[arg(short, long)]
    out: Option<PathBuf>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("epilog2svg=info"))
        .init();

    let opt = Opt::parse();

    let mut data = Vec::new();
    if let Some(filename) = opt.file {
        File::open(filename)?.read_to_end(&mut data)?;
    } else {
        info!("Reading from standard input");
        io::stdin().read_to_end(&mut data)?;
    }

    let start_time = Instant::now();
    if let Some(out_path) = opt.out {
        let writer = BufWriter::new(File::create(&out_path)?);
        let stats = epilog_to_svg(&data, writer)?;
        info!(
            "Preview SVG saved to {} in {:.2?} ({} vector paths, {} raster dots)",
            out_path.display(),
            start_time.elapsed(),
            stats.vector_paths,
            stats.raster_dots,
        );
    } else {
        let stdout = io::stdout().lock();
        let writer = BufWriter::new(stdout);
        let stats = epilog_to_svg(&data, writer)?;
        info!(
            "Preview SVG written to standard output in {:.2?} ({} vector paths, {} raster dots)",
            start_time.elapsed(),
            stats.vector_paths,
            stats.raster_dots,
        );
    }

    Ok(())
}
