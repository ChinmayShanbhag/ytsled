use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use ytsled::transcripts::{Transcript, normalize_language, subtitle_name};

use crate::{
    db::{self, Archive, Video},
    exporter::{filename_metadata, is_subtitle, write_atomic, write_record},
    metadata::Metadata,
    nfo,
};

pub(crate) fn ingest(database: &Path, media: &Path, emit_nfo: bool) -> Result<()> {
    let media = std::path::absolute(media).context("resolving the downloaded media path")?;
    ensure!(
        media
            .metadata()
            .with_context(|| format!("opening {}", media.display()))?
            .is_file(),
        "{} is not a regular media file",
        media.display()
    );
    let parent = media
        .parent()
        .context("media file has no parent directory")?;
    ensure!(
        parent.to_str().is_some(),
        "media directory must be UTF-8 for the SQLite archive"
    );
    let stem = media
        .file_stem()
        .and_then(|stem| stem.to_str())
        .context("media filename must be UTF-8")?;
    let archive = Archive::open(database)?;
    let (video, metadata, info_path) = video_info(&media, stem)?;
    let chapters = metadata.chapters();

    let mut transcripts = Vec::new();
    let mut files = vec![media.clone()];
    files.extend(info_path);
    for path in subtitle_paths(&media)? {
        let language = caption_language(&path, &media);
        if let Some((output, transcript)) = clean_caption(&path, &video, &chapters, &language)? {
            files.push(path);
            files.push(output.clone());
            transcripts.push((output, transcript));
        }
    }
    if emit_nfo {
        let path = media.with_extension("nfo");
        nfo::write(
            &path,
            &metadata,
            video.title.as_deref().unwrap_or(&video.id),
        )?;
        files.push(path);
    }
    let transaction = archive.connection.unchecked_transaction()?;
    archive.record_download(&video, transcripts.first().map(|(path, _)| path.as_path()))?;
    db::save_metadata(&transaction, &video.id, &metadata)?;
    for (_, transcript) in &transcripts {
        db::index_transcript(&transaction, transcript, video.channel_id.as_deref())?;
    }
    for file in files {
        db::record_file(&transaction, &video.id, &file)?;
    }
    transaction.commit()?;
    tracing::info!(video_id = %video.id, exported = transcripts.len(), "ingested downloaded media");
    Ok(())
}

fn video_info(media: &Path, stem: &str) -> Result<(Video, Metadata, Option<PathBuf>)> {
    let sidecar = media.with_extension("info.json");
    let (mut info, path) = match fs::metadata(&sidecar) {
        Ok(_) => (Metadata::read(&sidecar)?, Some(sidecar)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (Metadata::default(), None),
        Err(error) => return Err(error).with_context(|| format!("reading {}", sidecar.display())),
    };
    let filename = filename_metadata(stem);
    let id = info
        .id
        .clone()
        .filter(|id| !id.trim().is_empty())
        .or_else(|| filename.map(|(id, _)| id.to_owned()))
        .or_else(|| {
            (stem.len() == 11
                && stem
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
            .then_some(stem.to_owned())
        })
        .context(
            "could not identify the video; use yt-dlp's default filename or --write-info-json",
        )?;

    let title = info
        .title
        .clone()
        .or_else(|| filename.map(|(_, title)| title.to_owned()));
    info.id = Some(id.clone());
    info.title.clone_from(&title);
    let video = info.video(id, title);
    Ok((video, info, path))
}

pub(crate) fn subtitle_paths(media: &Path) -> Result<Vec<PathBuf>> {
    let parent = media
        .parent()
        .context("media file has no parent directory")?;
    let stem = media
        .file_stem()
        .and_then(|name| name.to_str())
        .context("media filename must be UTF-8")?;
    let full = media
        .file_name()
        .and_then(|name| name.to_str())
        .context("media filename must be UTF-8")?;
    let mut captions = Vec::new();
    for entry in fs::read_dir(parent).with_context(|| format!("listing {}", parent.display()))? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file()
            && is_subtitle(&path)
            && path != media
            && path
                .file_stem()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    let (base, _) = subtitle_name(name);
                    name == stem || base == stem || name == full || base == full
                })
        {
            captions.push(path);
        }
    }
    captions.sort_unstable();
    Ok(captions)
}

pub(crate) fn caption_language(path: &Path, media: &Path) -> String {
    if path.file_stem() == media.file_stem() || path.file_stem() == media.file_name() {
        return "und".into();
    }
    let name = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    normalize_language(subtitle_name(name).1)
}

fn clean_caption(
    path: &Path,
    video: &Video,
    chapters: &[ytsled::chapters::Chapter],
    language: &str,
) -> Result<Option<(PathBuf, Transcript)>> {
    let source = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut name = OsString::from(path.as_os_str());
    name.push(".jsonl");
    let output = PathBuf::from(name);
    let vtt = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("vtt"));
    let title = video.title.as_deref().unwrap_or(&video.id);

    // Reuse an existing record if its rendered captions match the current file exactly.
    // This preserves deliberate repetitions when a hook is rerun on already-clean captions.
    if let Ok(bytes) = fs::read(&output)
        && let Ok(mut record) = serde_json::from_slice::<Transcript>(&bytes)
        && record.video_id == video.id
    {
        let mut rendered = Vec::new();
        write_captions(&mut rendered, &record, vtt)?;
        if rendered == source.as_bytes() {
            record.title = title.to_owned();
            record.language = language.to_owned();
            record.align_chapters(chapters);
            let mut updated = Vec::new();
            write_record(&mut updated, &record)?;
            if updated != bytes {
                write_atomic(&output, |writer| write_record(writer, &record))?;
            }
            return Ok(Some((output, record)));
        }
    }

    let mut record = Transcript::from_captions(video.id.clone(), title.to_owned(), &source);
    if record.segments.is_empty() {
        tracing::warn!(subtitle = %path.display(), "no valid caption cues");
        return Ok(None);
    }
    record.language = language.to_owned();
    record.align_chapters(chapters);
    write_atomic(&output, |writer| write_record(writer, &record))?;
    write_atomic(path, |writer| write_captions(writer, &record, vtt))?;
    Ok(Some((output, record)))
}

fn write_captions(writer: &mut dyn Write, record: &Transcript, vtt: bool) -> Result<()> {
    if vtt {
        writeln!(writer, "WEBVTT\n")?;
    }
    let separator = if vtt { '.' } else { ',' };
    for (index, segment) in record.segments.iter().enumerate() {
        if !vtt {
            writeln!(writer, "{}", index + 1)?;
        }
        writeln!(
            writer,
            "{} --> {}",
            timestamp(segment.start, separator),
            timestamp(segment.end, separator)
        )?;
        writeln!(writer, "{}\n", html_escape::encode_text(&segment.text))?;
    }
    Ok(())
}

fn timestamp(seconds: f64, separator: char) -> String {
    let millis = (seconds * 1_000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}{separator}{:03}",
        millis / 3_600_000,
        millis / 60_000 % 60,
        millis / 1_000 % 60,
        millis % 1_000
    )
}
