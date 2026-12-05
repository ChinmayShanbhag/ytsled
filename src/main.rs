mod cli;
mod db;
mod downloader;
mod exporter;
mod ingest;
mod ytdlp;

use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use tokio_util::sync::CancellationToken;

use cli::{Cli, Command};
use ytsled::transcripts::Chunking;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();

    let shutdown = CancellationToken::new();
    let operation = run(cli, shutdown.clone());
    tokio::pin!(operation);

    let result = tokio::select! {
        biased;
        signal = tokio::signal::ctrl_c() => {
            if let Err(error) = signal {
                tracing::error!(%error, "could not listen for Ctrl+C");
            }
            shutdown.cancel();
            tracing::info!("waiting for active work to finish");
            operation.await
        }
        result = &mut operation => result,
    };

    if let Err(error) = &result {
        tracing::error!("{error:#}");
    }
    if shutdown.is_cancelled() {
        ExitCode::from(130)
    } else if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

async fn run(cli: Cli, shutdown: CancellationToken) -> Result<()> {
    match cli.command {
        Command::ImportArchive { archive } => {
            let count = tokio::task::spawn_blocking(move || {
                db::Archive::open(&cli.database)?.import_file(&archive)
            })
            .await
            .context("joining the archive import")??;
            tracing::info!(count, "imported archive IDs");
        }
        Command::Ingest { file_path } => {
            tokio::task::spawn_blocking(move || ingest::ingest(&cli.database, &file_path))
                .await
                .context("joining the ingest hook")??;
        }
        Command::CleanSubs {
            input,
            output,
            format,
            timestamps,
            chunk_words,
            chunk_overlap,
        } => {
            let chunking = chunk_words
                .map(|words| {
                    ensure!(
                        matches!(format, cli::Format::Jsonl),
                        "--chunk-words requires --format jsonl"
                    );
                    Chunking::new(words, chunk_overlap)
                        .context("--chunk-overlap must be less than --chunk-words")
                })
                .transpose()?;
            let count = tokio::task::spawn_blocking(move || {
                exporter::clean_directory(&input, &output, format, timestamps, chunking, &shutdown)
            })
            .await
            .context("joining subtitle cleanup")??;
            tracing::info!(count, "exported transcripts");
        }
        Command::Sync(args) => downloader::sync(cli.database, args, shutdown).await?,
    }
    Ok(())
}
