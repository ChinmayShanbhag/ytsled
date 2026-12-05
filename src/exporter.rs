use std::{
    ffi::OsString,
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use tempfile::NamedTempFile;
use tokio_util::sync::CancellationToken;
use walkdir::WalkDir;
use ytsled::transcripts::{Chunk, Chunking, Transcript};

use crate::cli::Format;

pub(crate) fn clean_directory(
    input: &Path,
    output: &Path,
    format: Format,
    timestamps: bool,
    chunking: Option<Chunking>,
    shutdown: &CancellationToken,
) -> Result<usize> {
    ensure!(input.is_dir(), "{} is not a directory", input.display());
    let mut subtitles = Vec::new();
    for entry in WalkDir::new(input).min_depth(1) {
        if shutdown.is_cancelled() {
            return Ok(0);
        }
        let entry = entry.with_context(|| format!("walking {}", input.display()))?;
        if entry.file_type().is_file() && is_subtitle(entry.path()) {
            subtitles.push(entry.into_path());
        }
    }
    subtitles.sort_unstable();

    match format {
        Format::Jsonl => write_dataset(
            &subtitles,
            &output.join("transcripts.jsonl"),
            chunking,
            shutdown,
        ),
        Format::Txt | Format::Md => {
            let extension = if matches!(format, Format::Txt) {
                "txt"
            } else {
                "md"
            };
            subtitles
                .par_iter()
                .map(|source| {
                    if shutdown.is_cancelled() {
                        return Ok(0);
                    }
                    let transcript = read_transcript(source)?;
                    let relative = source
                        .strip_prefix(input)
                        .context("finding relative subtitle path")?;
                    let mut name = OsString::from(relative.as_os_str());
                    name.push(".");
                    name.push(extension);
                    write_atomic(&output.join(name), |writer| {
                        write_readable(writer, &transcript, format, timestamps)
                    })?;
                    Ok(1)
                })
                .try_reduce(|| 0, |left, right| Ok(left + right))
        }
    }
}

fn read_transcript(path: &Path) -> Result<Transcript> {
    let (id, title, captions) = read_source(path)?;
    let transcript = Transcript::from_captions(id, title, &captions);
    ensure!(
        !transcript.segments.is_empty(),
        "no caption cues in {}",
        path.display()
    );
    Ok(transcript)
}

pub(crate) fn is_subtitle(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("vtt") || ext.eq_ignore_ascii_case("srt"))
}

pub(crate) fn filename_metadata(stem: &str) -> Option<(&str, &str)> {
    let (title, tail) = stem.rsplit_once(" [")?;
    let (id, suffix) = tail.split_once(']')?;
    (!id.is_empty() && (suffix.is_empty() || suffix.starts_with('.'))).then_some((id, title))
}

fn read_source(path: &Path) -> Result<(String, String, String)> {
    let name = path
        .file_stem()
        .context("subtitle file has no name")?
        .to_string_lossy();
    let (id, title) = filename_metadata(&name).unwrap_or((&name, &name));
    let captions =
        fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok((id.to_owned(), title.to_owned(), captions))
}

enum Records {
    Transcript(Transcript),
    Chunks(Vec<Chunk>),
}

fn read_records(path: &Path, chunking: Option<Chunking>) -> Result<Records> {
    let Some(chunking) = chunking else {
        return read_transcript(path).map(Records::Transcript);
    };
    let (id, title, captions) = read_source(path)?;
    let chunks = chunking.split(&id, &title, &captions);
    ensure!(!chunks.is_empty(), "no caption cues in {}", path.display());
    Ok(Records::Chunks(chunks))
}

fn write_dataset(
    subtitles: &[PathBuf],
    output: &Path,
    chunking: Option<Chunking>,
    shutdown: &CancellationToken,
) -> Result<usize> {
    let mut count = 0;
    write_atomic_if(output, |writer| {
        // Keep only a batch of transcripts in memory while preserving source order.
        for batch in subtitles.chunks(128) {
            if shutdown.is_cancelled() {
                return Ok(false);
            }
            let transcripts: Vec<_> = batch
                .par_iter()
                .map(|source| read_records(source, chunking))
                .collect::<Result<_>>()?;
            count += transcripts.len();
            for records in transcripts {
                match records {
                    Records::Transcript(transcript) => write_record(writer, &transcript)?,
                    Records::Chunks(chunks) => {
                        for chunk in chunks {
                            write_record(writer, &chunk)?;
                        }
                    }
                }
            }
        }
        Ok(!shutdown.is_cancelled())
    })?;
    Ok(count)
}

pub(crate) fn write_video(output: &Path, transcript: &Transcript) -> Result<PathBuf> {
    let path = output.join(format!("{}.jsonl", video_file_stem(&transcript.video_id)));
    write_atomic(&path, |writer| write_record(writer, transcript))?;
    Ok(path)
}

pub(crate) fn video_file_stem(id: &str) -> String {
    let mut name = String::from("video-");
    for byte in id.bytes() {
        // Escape uppercase bytes too so IDs stay distinct on case-insensitive filesystems.
        if byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_') {
            name.push(char::from(byte));
        } else {
            name.push('~');
            name.push(char::from(b"0123456789abcdef"[usize::from(byte >> 4)]));
            name.push(char::from(b"0123456789abcdef"[usize::from(byte & 15)]));
        }
    }
    name
}

pub(crate) fn write_record(writer: &mut dyn Write, record: &impl serde::Serialize) -> Result<()> {
    serde_json::to_writer(&mut *writer, record)?;
    writeln!(writer)?;
    Ok(())
}

fn write_readable(
    writer: &mut dyn Write,
    transcript: &Transcript,
    format: Format,
    timestamps: bool,
) -> Result<()> {
    if matches!(format, Format::Md) {
        writeln!(writer, "# {}\n", transcript.title)?;
    }
    if timestamps {
        for segment in &transcript.segments {
            let millis = (segment.start * 1000.0).round() as u64;
            writeln!(
                writer,
                "[{:02}:{:02}:{:02}.{:03}] {}",
                millis / 3_600_000,
                millis / 60_000 % 60,
                millis / 1_000 % 60,
                millis % 1_000,
                segment.text
            )?;
            if matches!(format, Format::Md) {
                writeln!(writer)?;
            }
        }
    } else {
        writeln!(writer, "{}", transcript.text)?;
    }
    Ok(())
}

pub(crate) fn write_atomic(
    path: &Path,
    write: impl FnOnce(&mut dyn Write) -> Result<()>,
) -> Result<()> {
    write_atomic_if(path, |writer| {
        write(writer)?;
        Ok(true)
    })
}

fn write_atomic_if(path: &Path, write: impl FnOnce(&mut dyn Write) -> Result<bool>) -> Result<()> {
    let parent = path
        .parent()
        .context("output file has no parent directory")?;
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let mut temporary =
        NamedTempFile::new_in(parent).with_context(|| format!("staging {}", path.display()))?;
    {
        let mut writer = BufWriter::new(temporary.as_file_mut());
        if !write(&mut writer).with_context(|| format!("writing {}", path.display()))? {
            return Ok(());
        }
        writer
            .flush()
            .with_context(|| format!("flushing {}", path.display()))?;
    }
    temporary
        .as_file()
        .sync_all()
        .with_context(|| format!("syncing {}", path.display()))?;
    temporary
        .persist(path)
        .with_context(|| format!("publishing {}", path.display()))?;
    Ok(())
}
