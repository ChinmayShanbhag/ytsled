use std::{num::NonZeroUsize, path::PathBuf};

use clap::{Args, Parser, Subcommand, ValueEnum};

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
    Ingest { file_path: PathBuf },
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

    /// Include uploads on or after this many UTC calendar days ago.
    #[arg(long)]
    pub since: Option<u32>,

    /// Inspect at most this many entries from the start of the playlist.
    #[arg(long)]
    pub max_videos: Option<NonZeroUsize>,

    /// Path to the yt-dlp executable.
    #[arg(long, default_value = "yt-dlp")]
    pub yt_dlp: PathBuf,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Format {
    Jsonl,
    Txt,
    Md,
}
