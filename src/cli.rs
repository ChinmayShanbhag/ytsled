use std::{num::NonZeroUsize, path::PathBuf};

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::wiki::WikiFormat;

#[derive(Parser)]
#[command(version, about)]
pub(crate) struct Cli {
    #[arg(long, global = true, default_value = "ytsled.db")]
    pub database: PathBuf,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Archive a channel or playlist and fetch its captions.
    Sync(SyncArgs),
    /// Mark the IDs in a yt-dlp download archive as completed.
    ImportArchive { archive: PathBuf },
    /// Archive a downloaded media file and clean its adjacent subtitles.
    Ingest {
        file_path: PathBuf,
        #[arg(long)]
        nfo: bool,
        #[arg(long)]
        transcribe_cmd: Option<String>,
    },
    /// Search the local transcript index.
    Search {
        query: String,
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        lang: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        semantic: bool,
    },
    /// Serve the local archive to MCP clients over stdio.
    Mcp,
    /// Sync and export every source in a watchlist.
    Watch {
        #[arg(long, default_value = "ytsled.toml")]
        config: PathBuf,
        #[arg(long)]
        init: bool,
        #[arg(long, allow_hyphen_values = true)]
        ytdlp_args: Option<String>,
        #[arg(long)]
        transcribe_cmd: Option<String>,
    },
    /// Generate media-server NFO metadata from existing .info.json files.
    ExportNfo { input: PathBuf },
    /// Export an Obsidian vault or searchable offline HTML.
    ExportWiki {
        #[arg(long)]
        output: PathBuf,
        #[arg(long, value_enum, default_value = "obsidian")]
        format: WikiFormat,
        #[arg(long)]
        lang: Option<String>,
    },
    /// Check external tools, bundled SQLite, and archive storage.
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Index local metadata and subtitles without contacting any sites.
    Reindex { archive_dir: PathBuf },
    /// Bundle archive transcripts into a token-budgeted Markdown or XML file.
    Pack(crate::pack::Args),
    /// Print archive coverage, duration, and storage totals.
    Stats {
        #[arg(long)]
        json: bool,
    },
    /// Report repeated IDs, matching titles and durations, and orphaned sidecars.
    Dedupe {
        #[arg(long)]
        dry_run: bool,
        #[arg(long, default_value = ".")]
        input: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Browse the archive in an interactive terminal.
    Tui {
        #[arg(long, default_value = "yt-dlp")]
        yt_dlp: PathBuf,
        #[arg(long, default_value = "transcripts")]
        output: PathBuf,
    },
    /// Clean local VTT and SRT files into transcripts.
    CleanSubs {
        input: PathBuf,

        #[arg(long)]
        output: PathBuf,

        #[arg(long, value_enum)]
        format: Format,

        /// Include segment start times in text and Markdown.
        #[arg(long)]
        timestamps: bool,

        /// Maximum words per JSONL chunk.
        #[arg(long)]
        chunk_words: Option<NonZeroUsize>,

        /// Words shared by consecutive chunks.
        #[arg(long, default_value_t = 30, requires = "chunk_words")]
        chunk_overlap: usize,
        #[arg(long)]
        lang: Option<String>,
    },
}

#[derive(Args)]
pub(crate) struct SyncArgs {
    pub url: String,

    #[arg(long, default_value = "8")]
    pub concurrency: NonZeroUsize,

    #[arg(long, default_value = "transcripts")]
    pub output: PathBuf,

    /// Caption language to prefer, including regional variants.
    #[arg(long, default_value = "en")]
    pub language: String,

    /// Also download the source media through yt-dlp.
    #[arg(long)]
    pub media: bool,

    /// Export media-server metadata.
    #[arg(long)]
    pub nfo: bool,

    /// Include uploads on or after this many UTC calendar days ago.
    #[arg(long)]
    pub since: Option<u32>,

    /// Inspect at most this many entries from the start of the playlist.
    #[arg(long)]
    pub max_videos: Option<NonZeroUsize>,

    /// Path to the yt-dlp executable.
    #[arg(long, default_value = "yt-dlp")]
    pub yt_dlp: PathBuf,

    /// Additional yt-dlp options, split with shell-style quoting.
    #[arg(long, allow_hyphen_values = true)]
    pub ytdlp_args: Option<String>,

    /// Local command template to produce captions when none are available.
    #[arg(long)]
    pub transcribe_cmd: Option<String>,
}

impl SyncArgs {
    pub(crate) fn for_url(url: String) -> Self {
        Self {
            url,
            concurrency: NonZeroUsize::new(8).unwrap_or(NonZeroUsize::MIN),
            output: PathBuf::from("transcripts"),
            language: "en".into(),
            media: false,
            nfo: false,
            since: None,
            max_videos: None,
            yt_dlp: PathBuf::from("yt-dlp"),
            ytdlp_args: None,
            transcribe_cmd: None,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Format {
    Jsonl,
    Txt,
    Md,
}
