//! CLI application for the mixed-language project.

use clap::{Parser, Subcommand};
use mixed_core::{DataProcessor, ProcessingConfig};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "mixed-cli", version, about = "Mixed-language project CLI")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Process data from a JSON file
    Process {
        /// Input JSON file path
        #[arg(short, long)]
        input: PathBuf,

        /// Output JSON file path
        #[arg(short, long)]
        output: PathBuf,

        /// Number of parallel workers
        #[arg(long, default_value = "4")]
        workers: usize,

        /// Batch size for processing
        #[arg(long, default_value = "1000")]
        batch_size: usize,
    },
    /// Show configuration
    Config,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Process {
            input,
            output,
            workers,
            batch_size,
        } => {
            println!("Processing: {} -> {}", input.display(), output.display());

            let config = ProcessingConfig {
                batch_size,
                parallel_workers: workers,
                ..Default::default()
            };

            let processor = DataProcessor::new(config);

            // Read input
            let content = tokio::fs::read_to_string(&input).await?;
            let records: Vec<mixed_core::DataRecord> = serde_json::from_str(&content)?;

            println!("Loaded {} records", records.len());

            // Process
            let result = processor.process_batch(records).await?;

            println!(
                "Processed: {} succeeded, {} failed in {}ms",
                result.processed_count, result.failed_count, result.duration_ms
            );

            // Write output
            let output_json = serde_json::to_string_pretty(&result)?;
            tokio::fs::write(&output, output_json).await?;

            println!("Output written to: {}", output.display());
        }
        Commands::Config => {
            let config = ProcessingConfig::default();
            println!("{}", serde_json::to_string_pretty(&config)?);
        }
    }

    Ok(())
}