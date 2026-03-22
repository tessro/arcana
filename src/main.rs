use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

mod api;
mod config;
mod extract;
mod render;

#[derive(Parser)]
#[command(name = "arcana", about = "Sync pages from reMarkable notebooks")]
struct Cli {
    /// Path to config file
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Register this device with reMarkable cloud
    Register {
        /// One-time code from https://my.remarkable.com/device/desktop/connect
        #[arg(long)]
        code: String,
    },
    /// Fetch pages from reMarkable notebooks as images
    Fetch {
        /// Output directory for exported images
        #[arg(long, short)]
        output_dir: Option<PathBuf>,

        /// Notebook name(s) to fetch (can be specified multiple times)
        #[arg(long, short)]
        notebook: Vec<String>,
    },
    /// Extract project plans from page images using Claude
    Extract {
        /// Directory containing page images (PNGs)
        #[arg(long, short)]
        input_dir: Option<PathBuf>,

        /// Output directory for project markdown files
        #[arg(long, short)]
        output_dir: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let config_path = config::resolve_path(cli.config.as_deref());

    match cli.command {
        Command::Register { code } => {
            let device_token = api::register_device(&code).await?;
            let mut cfg = config::load(&config_path).unwrap_or_default();
            cfg.device_token = Some(device_token);
            config::save(&config_path, &cfg)?;
            println!(
                "Device registered successfully. Token saved to {}",
                config_path.display()
            );
        }
        Command::Fetch {
            output_dir,
            notebook,
        } => {
            let cfg = config::load(&config_path)
                .context("Failed to load config. Run `arcana register` first.")?;

            let device_token = cfg
                .device_token
                .as_deref()
                .context("No device token. Run `arcana register --code <CODE>` first.")?;

            let output = output_dir
                .or(cfg.fetch.as_ref().and_then(|f| f.output_dir.clone()))
                .unwrap_or_else(|| PathBuf::from("./pages"));

            let notebooks: Vec<String> = if notebook.is_empty() {
                cfg.fetch
                    .as_ref()
                    .map(|f| f.notebooks.clone())
                    .unwrap_or_default()
            } else {
                notebook
            };

            if notebooks.is_empty() {
                anyhow::bail!("No notebooks specified. Use --notebook or set in config.");
            }

            let user_token = api::refresh_token(device_token).await?;
            let client = api::Client::new(user_token);
            let documents = client.list_documents().await?;

            for nb_name in &notebooks {
                let matching: Vec<_> = documents
                    .iter()
                    .filter(|d| d.visible_name == *nb_name && d.doc_type == "DocumentType")
                    .collect();

                if matching.is_empty() {
                    eprintln!("Warning: notebook '{nb_name}' not found");
                    continue;
                }

                for doc in matching {
                    let nb_dir = output.join(&doc.visible_name);
                    std::fs::create_dir_all(&nb_dir)?;

                    println!("Fetching '{}'...", doc.visible_name);
                    let zip_data = client.download_document(doc).await?;
                    render::export_pages(&zip_data, &nb_dir)?;
                }
            }

            println!("Done. Pages exported to {}", output.display());
        }
        Command::Extract {
            input_dir,
            output_dir,
        } => {
            let cfg = config::load(&config_path).unwrap_or_default();
            let extract_cfg = cfg.extract.as_ref();

            let input = input_dir
                .or(extract_cfg.and_then(|e| e.input_dir.clone()))
                .context(
                    "No input directory. Use --input-dir or set [extract] input_dir in config.",
                )?;

            let output = output_dir
                .or(extract_cfg.and_then(|e| e.output_dir.clone()))
                .unwrap_or_else(|| PathBuf::from("projects"));

            let projects = extract::extract_projects(&input, &output).await?;
            println!(
                "Done. Extracted {} project(s) to {}",
                projects.len(),
                output.display()
            );
        }
    }

    Ok(())
}
