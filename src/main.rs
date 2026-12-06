mod cli;
mod db;
mod doctor;
mod downloader;
mod exporter;
mod ingest;
mod library;
mod mcp;
mod metadata;
mod nfo;
mod pack;
mod reindex;
mod search;
#[cfg(feature = "semantic")]
mod semantic;
mod transcribe;
mod tui;
mod watch;
mod wiki;
mod ytdlp;

use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use tokio_util::sync::CancellationToken;

use cli::{Cli, Command};
use ytsled::transcripts::{Chunking, normalize_language};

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
        Command::Ingest {
            file_path,
            nfo,
            transcribe_cmd,
        } => {
            if let Some(template) = &transcribe_cmd {
                let transcriber = transcribe::Transcriber::parse(template)?;
                tokio::select! {
                    _ = shutdown.cancelled() => return Ok(()),
                    result = transcriber.captions(&file_path) => { result?; }
                }
            }
            tokio::task::spawn_blocking(move || ingest::ingest(&cli.database, &file_path, nfo))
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
            lang,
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
                exporter::clean_directory(
                    &cli.database,
                    &input,
                    &output,
                    exporter::CleanOptions {
                        format,
                        timestamps,
                        chunking,
                        language: lang.as_deref().map(normalize_language),
                    },
                    &shutdown,
                )
            })
            .await
            .context("joining subtitle cleanup")??;
            tracing::info!(count, "exported transcripts");
        }
        Command::Sync(args) => downloader::sync(cli.database, args, shutdown).await?,
        Command::Search {
            query,
            channel,
            lang,
            limit,
            json,
            semantic,
        } => {
            let results = tokio::task::spawn_blocking(move || {
                search::find(
                    &cli.database,
                    &query,
                    channel.as_deref(),
                    lang.as_deref().map(normalize_language).as_deref(),
                    limit,
                    semantic,
                )
            })
            .await??;
            if json {
                println!("{}", serde_json::to_string_pretty(&results)?);
            } else if results.is_empty() {
                println!("No matches.");
            } else {
                for hit in results {
                    let chapter = hit
                        .chapter_title
                        .as_deref()
                        .map_or_else(String::new, |chapter| format!(" · {chapter}"));
                    println!(
                        "{}  {} [{}]{chapter}\n  {}\n  {}\n",
                        hit.timestamp, hit.title, hit.language, hit.snippet, hit.url
                    );
                }
            }
        }
        Command::Mcp => mcp::serve(&cli.database).await?,
        Command::Watch {
            config,
            init,
            ytdlp_args,
            transcribe_cmd,
        } => {
            watch::run(
                cli.database,
                config,
                init,
                ytdlp_args,
                transcribe_cmd,
                shutdown,
            )
            .await?;
        }
        Command::ExportNfo { input } => {
            let count =
                tokio::task::spawn_blocking(move || nfo::export_directory(&input)).await??;
            tracing::info!(count, "exported NFO files");
        }
        Command::ExportWiki {
            output,
            format,
            lang,
        } => {
            tokio::task::spawn_blocking(move || {
                let db = db::Archive::read(&cli.database)?;
                let lang = lang.as_deref().map(normalize_language);
                wiki::export(
                    &library::tracks(&db, None, None, lang.as_deref(), true)?,
                    &output,
                    format,
                )
            })
            .await??;
        }
        Command::Doctor { json } => doctor::run(&cli.database, json).await?,
        Command::Reindex { archive_dir } => {
            tokio::task::spawn_blocking(move || {
                reindex::run(&cli.database, &archive_dir, &shutdown)
            })
            .await
            .context("joining the archive reindex")??;
        }
        Command::Pack(args) => {
            tokio::task::spawn_blocking(move || pack::run(&cli.database, args))
                .await
                .context("joining the context pack export")??;
        }
        Command::Stats { json } => {
            let stats = tokio::task::spawn_blocking(move || {
                library::stats(&db::Archive::read(&cli.database)?, &cli.database)
            })
            .await??;
            if json {
                println!("{}", serde_json::to_string_pretty(&stats)?);
            } else {
                let percent = if stats.videos == 0 {
                    0.0
                } else {
                    100.0 * stats.transcripts as f64 / stats.videos as f64
                };
                println!(
                    "Videos: {}\nArchived duration: {:.2} hours\nStorage: {} bytes\nTranscript coverage: {}/{} ({percent:.1}%)",
                    stats.videos,
                    stats.archived_hours,
                    stats.storage_bytes,
                    stats.transcripts,
                    stats.videos
                );
                for channel in stats.top_channels {
                    println!("  {}: {}", channel.name, channel.videos);
                }
            }
        }
        Command::Dedupe {
            dry_run,
            input,
            json,
        } => {
            let report = tokio::task::spawn_blocking(move || {
                library::dedupe(&db::Archive::read(&cli.database)?, &input)
            })
            .await??;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "{}",
                    if dry_run {
                        "Deduplication dry run"
                    } else {
                        "Duplicate and orphan report"
                    }
                );
                for (id, sources) in report.repeated_ids {
                    println!("Repeated ID: {id} ({sources} sources)");
                }
                for group in report.matching_titles_and_durations {
                    println!("Matching title and duration: {}", group.join(", "));
                }
                for path in report.orphaned_files {
                    println!("Orphaned sidecar: {}", path.display());
                }
            }
        }
        Command::Tui { yt_dlp, output } => loop {
            let database = cli.database.clone();
            let token = shutdown.clone();
            let Some(url) =
                tokio::task::spawn_blocking(move || tui::run(&database, &token)).await??
            else {
                break;
            };
            let mut args = cli::SyncArgs::for_url(url);
            args.yt_dlp.clone_from(&yt_dlp);
            args.output.clone_from(&output);
            if let Err(error) = downloader::sync(cli.database.clone(), args, shutdown.clone()).await
            {
                tracing::warn!("{error:#}");
            }
        },
    }
    Ok(())
}
