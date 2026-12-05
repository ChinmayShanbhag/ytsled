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

use crate::{
    cli::Format,
    db::{self, Archive, Video},
    metadata::{Metadata, subtitle_sidecar},
    ytdlp::valid_upload_date,
};

pub(crate) struct CleanOptions {
    pub format: Format,
    pub timestamps: bool,
    pub chunking: Option<Chunking>,
}

pub(crate) fn clean_directory(
    database: &Path,
    input: &Path,
    output: &Path,
    options: CleanOptions,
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
    let archive = Archive::open(database)?;
    let transaction = archive.connection.unchecked_transaction()?;
    let mut count = 0;
    let mut process = |mut dataset: Option<&mut dyn Write>| -> Result<bool> {
        for batch in subtitles.chunks(128) {
            if shutdown.is_cancelled() {
                return Ok(false);
            }
            let documents: Vec<_> = batch
                .par_iter()
                .map(|path| read_document(path, options.chunking))
                .collect::<Result<_>>()?;
            if dataset.is_none() {
                let extension = if matches!(options.format, Format::Txt) {
                    "txt"
                } else {
                    "md"
                };
                batch.par_iter().zip(&documents).try_for_each(
                    |(source, document)| -> Result<()> {
                        let relative = source
                            .strip_prefix(input)
                            .context("finding relative subtitle path")?;
                        let mut name = OsString::from(relative.as_os_str());
                        name.push(".");
                        name.push(extension);
                        write_atomic(&output.join(name), |writer| {
                            write_readable(
                                writer,
                                &document.transcript,
                                options.format,
                                options.timestamps,
                            )
                        })
                    },
                )?;
            }
            for (source, document) in batch.iter().zip(documents) {
                if let Some(writer) = dataset.as_deref_mut() {
                    if let Some(chunks) = &document.chunks {
                        for chunk in chunks {
                            write_record(writer, chunk)?;
                        }
                    } else {
                        write_record(writer, &document.transcript)?;
                    }
                }
                let video = Video {
                    id: document.transcript.video_id.clone(),
                    title: Some(document.transcript.title.clone()),
                    channel_id: document.metadata.channel_id.clone(),
                    upload_date: document
                        .metadata
                        .upload_date
                        .clone()
                        .filter(|date| valid_upload_date(date)),
                    duration: document
                        .metadata
                        .duration
                        .map(|seconds| seconds.round() as i64),
                    url: String::new(),
                    unavailable: false,
                };
                archive.record_download(&video, None)?;
                db::save_metadata(&transaction, &video.id, &document.metadata)?;
                db::index_transcript(
                    &transaction,
                    &document.transcript,
                    video.channel_id.as_deref(),
                )?;
                for path in [Some(source), document.sidecar.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    db::record_file(&transaction, &video.id, path)?;
                }
                count += 1;
            }
        }
        Ok(!shutdown.is_cancelled())
    };

    let mut produced = false;
    if matches!(options.format, Format::Jsonl) {
        write_atomic_if(&output.join("transcripts.jsonl"), |writer| {
            produced = process(Some(writer))?;
            Ok(produced)
        })?;
    } else {
        produced = process(None)?;
    }
    if produced {
        transaction.commit()?;
    }
    Ok(count)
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

struct Document {
    transcript: Transcript,
    chunks: Option<Vec<Chunk>>,
    metadata: Metadata,
    sidecar: Option<PathBuf>,
}

fn read_document(path: &Path, chunking: Option<Chunking>) -> Result<Document> {
    let name = path
        .file_stem()
        .context("subtitle file has no name")?
        .to_string_lossy();
    let (id, title) = filename_metadata(&name).unwrap_or((&name, &name));
    let captions =
        fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let (metadata, sidecar) = subtitle_sidecar(path)?;
    let mut transcript = Transcript::from_captions(
        metadata
            .id
            .as_deref()
            .filter(|id| !id.is_empty())
            .unwrap_or(id)
            .to_owned(),
        metadata.title.as_deref().unwrap_or(title).to_owned(),
        &captions,
    );
    ensure!(
        !transcript.segments.is_empty(),
        "no caption cues in {}",
        path.display()
    );
    let chapters = metadata.chapters();
    transcript.align_chapters(&chapters);
    let chunks = chunking.map(|chunking| {
        let mut chunks = chunking.split(&transcript.video_id, &transcript.title, &captions);
        for chunk in &mut chunks {
            chunk.chapter_title =
                ytsled::chapters::title_at(&chapters, chunk.start).map(str::to_owned);
        }
        chunks
    });
    Ok(Document {
        transcript,
        chunks,
        metadata,
        sidecar,
    })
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
