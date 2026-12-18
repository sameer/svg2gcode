use std::{fs::File, io, path::PathBuf};

use clap::Parser;
use log::info;
use svg2epilog::lpd::{self, DEFAULT_LPD_PORT};

#[derive(Debug, Parser)]
#[command(
    name = "epilog-send",
    version,
    author,
    about = "Send an Epilog laser cutter job stream over LPD (RFC 1179)"
)]
struct Opt {
    /// Hostname or IP address of the Epilog laser cutter
    host: String,

    /// A file path to an Epilog job file, else reads from stdin
    file: Option<PathBuf>,

    /// LPD TCP port on the laser cutter
    #[arg(short, long, default_value_t = DEFAULT_LPD_PORT)]
    port: u16,

    /// Fallback job title in the LPD control file (overridden if the job sets `@PJL JOB NAME=`)
    #[arg(short, long)]
    title: Option<String>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("epilog_send=info"))
        .init();

    let opt = Opt::parse();

    let title = opt.title.unwrap_or_else(|| {
        opt.file.as_ref().and_then(|p| p.file_stem()).map_or_else(
            || "svg2epilog".to_string(),
            |s| s.to_string_lossy().into_owned(),
        )
    });

    let bytes_sent = if let Some(ref filename) = opt.file {
        let file = File::open(filename)?;
        let len = file.metadata()?.len();
        lpd::send(&opt.host, opt.port, file, len, &title)?
    } else {
        info!("Reading from standard input");
        lpd::send(&opt.host, opt.port, io::stdin().lock(), 0, &title)?
    };

    info!(
        "Sent {bytes_sent} bytes to {}:{} — job '{title}'",
        opt.host, opt.port,
    );

    Ok(())
}
