use std::{
    fs,
    io::Write,
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use ytsled::transcripts::Chunking;

use crate::{cli::SyncArgs, db::Archive, downloader, exporter, library, nfo, wiki};

const STARTER: &str = "\
# Paths are relative to this configuration file.
[[channels]]
url = \"https://www.youtube.com/@RustVideos/videos\"
since = 7
max_videos = 20
output = \"transcripts/rust\"
formats = [\"jsonl\", \"md\", \"nfo\", \"obsidian\"]
chunk_words = 250
chunk_overlap = 30
";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    ytdlp_args: Option<String>,
    transcribe_cmd: Option<String>,
    channels: Vec<Channel>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Channel {
    url: String,
    since: Option<u32>,
    max_videos: Option<NonZeroUsize>,
    output: Option<PathBuf>,
    #[serde(default = "default_formats")]
    formats: Vec<Format>,
    chunk_words: Option<NonZeroUsize>,
    chunk_overlap: Option<usize>,
    language: Option<String>,
    yt_dlp: Option<PathBuf>,
    ytdlp_args: Option<String>,
    transcribe_cmd: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    Jsonl,
    Md,
    Nfo,
    Obsidian,
}

fn default_formats() -> Vec<Format> {
    vec![Format::Jsonl]
}

pub(crate) async fn run(
    database: PathBuf,
    path: PathBuf,
    init: bool,
    ytdlp_args: Option<String>,
    transcribe_cmd: Option<String>,
    shutdown: CancellationToken,
) -> Result<()> {
    if init {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        file.write_all(STARTER.as_bytes())?;
        tracing::info!(config = %path.display(), "created watchlist");
        return Ok(());
    }
    let config: Config = toml::from_str(
        &fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?,
    )
    .with_context(|| format!("parsing {}", path.display()))?;
    ensure!(!config.channels.is_empty(), "watchlist has no channels");
    let parent = path.parent().context("watchlist has no parent directory")?;
    let mut sources = Vec::new();
    for (index, entry) in config.channels.into_iter().enumerate() {
        ensure!(!entry.url.trim().is_empty(), "channel URL is empty");
        ensure!(
            !entry.formats.is_empty(),
            "watchlist formats cannot be empty"
        );
        ensure!(
            entry.chunk_overlap.is_none() || entry.chunk_words.is_some(),
            "chunk_overlap requires chunk_words"
        );
        let chunking = entry
            .chunk_words
            .map(|size| {
                Chunking::new(size, entry.chunk_overlap.unwrap_or(30))
                    .context("chunk_overlap must be less than chunk_words")
            })
            .transpose()?;
        let mut args = SyncArgs::for_url(entry.url);
        args.output = parent.join(
            entry
                .output
                .unwrap_or_else(|| PathBuf::from(format!("transcripts/watch-{}", index + 1))),
        );
        args.since = entry.since;
        args.max_videos = entry.max_videos;
        args.nfo = entry.formats.contains(&Format::Nfo);
        args.ytdlp_args = ytdlp_args
            .clone()
            .or(entry.ytdlp_args)
            .or_else(|| config.ytdlp_args.clone());
        args.transcribe_cmd = transcribe_cmd
            .clone()
            .or(entry.transcribe_cmd)
            .or_else(|| config.transcribe_cmd.clone());
        if let Some(language) = entry.language {
            args.language = language;
        }
        if let Some(yt_dlp) = entry.yt_dlp {
            args.yt_dlp = if yt_dlp.components().count() > 1 {
                parent.join(yt_dlp)
            } else {
                yt_dlp
            };
        }
        sources.push((args, entry.formats, chunking));
    }
    let mut failures = 0;
    for (args, formats, chunking) in sources {
        if shutdown.is_cancelled() {
            break;
        }
        let source = args.url.clone();
        let output = args.output.clone();
        if let Err(error) = downloader::sync(database.clone(), args, shutdown.clone()).await {
            failures += 1;
            tracing::warn!(%source, "{error:#}");
        }
        if shutdown.is_cancelled() {
            break;
        }
        let database = database.clone();
        tokio::task::spawn_blocking(move || {
            let entries = library::entries(&Archive::read(&database)?, Some(&source), true)?;
            export(&entries, &output, &formats, chunking)
        })
        .await
        .context("joining watchlist exports")??;
    }
    if failures > 0 {
        bail!("{failures} watchlist source(s) reported sync failures");
    }
    Ok(())
}

fn export(
    entries: &[library::Entry],
    dir: &Path,
    formats: &[Format],
    chunking: Option<Chunking>,
) -> Result<()> {
    if formats.contains(&Format::Jsonl) {
        exporter::write_atomic(&dir.join("transcripts.jsonl"), |writer| {
            for transcript in entries.iter().filter_map(|entry| entry.transcript.as_ref()) {
                if let Some(chunking) = chunking {
                    for chunk in chunking.split_transcript(transcript) {
                        exporter::write_record(writer, &chunk)?;
                    }
                } else {
                    exporter::write_record(writer, transcript)?;
                }
            }
            Ok(())
        })?;
    }
    for entry in entries {
        let stem = exporter::video_file_stem(&entry.id);
        if formats.contains(&Format::Md) && entry.transcript.is_some() {
            exporter::write_atomic(&dir.join(format!("{stem}.md")), |writer| {
                writeln!(writer, "# {}\n", entry.title.replace(['\r', '\n'], " "))?;
                wiki::markdown_transcript(writer, entry)
            })?;
        }
        if formats.contains(&Format::Nfo) && entry.metadata.id.is_some() {
            nfo::write(
                &dir.join(format!("{stem}.nfo")),
                &entry.metadata,
                &entry.title,
            )?;
        }
    }
    if formats.contains(&Format::Obsidian) {
        wiki::export(entries, &dir.join("obsidian"), wiki::WikiFormat::Obsidian)?;
    }
    Ok(())
}
