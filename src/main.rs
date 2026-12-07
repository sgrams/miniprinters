use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use miniprinters::ble::{self, PrintOptions};
use miniprinters::img::{self, BinarizationAlgo, PRINT_WIDTH};
use miniprinters::web;

#[derive(Debug, Parser)]
#[command(
    name = "miniprinters",
    version,
    about = "Print images to BLE thermal pocket printers (TRONIC Thermo Printer & Classic Cat Printer) via CLI or WebUI"
)]
struct Cli {
    /// Log level (error, warn, info, debug, trace)
    #[arg(short, long, default_value = "info", global = true)]
    log_level: String,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Print an image to a BLE thermal printer
    Print {
        /// Path to the image file to print
        filename: PathBuf,

        /// Image binarization / dithering algorithm
        #[arg(short = 'b', long = "img-binarization-algo", value_enum, default_value_t = BinarizationAlgo::FloydSteinberg)]
        algo: BinarizationAlgo,

        /// BLE device name, UUID (macOS), or MAC address (Linux); auto-discovers if omitted
        #[arg(short, long)]
        device: Option<String>,

        /// Thermal energy for classic Cat Printers (0x0000..0xffff)
        #[arg(short, long, value_parser = parse_energy, default_value = "0xffff")]
        energy: u16,

        /// Print density for TRONIC Thermo Printer (0..6); derived from --energy if omitted
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..=6))]
        density: Option<u8>,

        /// Extra paper feed steps (0..255) after printing on TRONIC Thermo Printer
        #[arg(long, default_value_t = 0)]
        feed: u8,

        /// Save 1-bit preview PNG to this path and exit without printing
        #[arg(long)]
        preview_out: Option<PathBuf>,
    },

    /// Scan for nearby supported BLE thermal printers
    Scan {
        /// Scan duration in seconds
        #[arg(short, long, default_value_t = 5)]
        timeout: u64,
    },

    /// Start the embedded WebUI server
    Serve {
        /// Host address to bind
        #[arg(long, default_value = "127.0.0.1")]
        host: String,

        /// Port to listen on
        #[arg(short, long, default_value_t = 3000)]
        port: u16,
    },
}

fn parse_energy(s: &str) -> Result<u16, String> {
    let trimmed = s.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u16::from_str_radix(hex, 16).map_err(|e| format!("invalid hex energy '{s}': {e}"))
    } else {
        trimmed
            .parse::<u16>()
            .map_err(|e| format!("invalid energy '{s}': {e}"))
    }
}

async fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
        Commands::Print {
            filename,
            algo,
            device,
            energy,
            density,
            feed,
            preview_out,
        } => {
            let bin = img::load_and_binarize_file(&filename, PRINT_WIDTH, algo)?;
            info!("Read image: {}x{} px ({algo:?})", bin.width, bin.height);

            if let Some(out_path) = preview_out {
                let png = bin.to_preview_png()?;
                std::fs::write(&out_path, png)?;
                info!("Saved 1-bit preview to {}", out_path.display());
                return Ok(());
            }

            let opts = PrintOptions {
                device,
                energy,
                density,
                feed,
            };
            let report = ble::print_image(&bin, &opts).await?;
            info!(
                "Printed via {} to {} ({} packets, {} bytes)",
                report.protocol, report.device_name, report.packets, report.bytes_sent
            );
            Ok(())
        }
        Commands::Scan { timeout } => {
            info!("Scanning for BLE thermal printers ({timeout}s)...");
            let printers = ble::scan_printers(Duration::from_secs(timeout)).await?;
            if printers.is_empty() {
                println!("No supported BLE thermal printers found.");
            } else {
                for p in printers {
                    let rssi = p
                        .rssi
                        .map(|r| format!("{r} dBm"))
                        .unwrap_or_else(|| "n/a".into());
                    println!(
                        "{} | {} | {} | {} | {}",
                        p.id, p.name, p.protocol, p.address, rssi
                    );
                }
            }
            Ok(())
        }
        Commands::Serve { host, port } => web::serve(&host, port).await,
    }
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    let filter = EnvFilter::try_new(&cli.log_level).unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    if let Err(err) = run(cli).await {
        error!("{err}");
        std::process::exit(1);
    }
}
