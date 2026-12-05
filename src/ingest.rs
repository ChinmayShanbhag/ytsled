use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use ytsled::transcripts::Transcript;

use crate::{
    db::{Archive, Video},
    exporter::{filename_metadata, is_subtitle, write_atomic, write_record},
    ytdlp::valid_upload_date,
};

#[derive(Default, Deserialize)]
struct Info {
    id: Option<String>,
    title: Option<String>,
    channel_id: Option<String>,
    upload_date: Option<String>,
    duration: Option<f64>,
}

pub(crate) fn ingest(database: &Path, media: &Path) -> Result<()> {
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
    let video = video_info(&media, stem)?;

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
                    name == stem
                        || name
                            .strip_prefix(stem)
                            .is_some_and(|suffix| suffix.starts_with('.'))
                })
        {
            captions.push(path);
        }
    }
    captions.sort_unstable();

    let mut first_transcript = None;
    let mut exported = 0;
    for path in captions {
        if let Some(transcript) = clean_caption(&path, &video)? {
            first_transcript.get_or_insert(transcript);
            exported += 1;
        }
    }
    archive.record_download(&video, first_transcript.as_deref())?;
    tracing::info!(video_id = %video.id, exported, "ingested downloaded media");
    Ok(())
}

fn video_info(media: &Path, stem: &str) -> Result<Video> {
    let sidecar = media.with_extension("info.json");
    let info = match fs::read(&sidecar) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("parsing {}", sidecar.display()))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Info::default(),
        Err(error) => return Err(error).with_context(|| format!("reading {}", sidecar.display())),
    };
    let filename = filename_metadata(stem);
    let id = info
        .id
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

    Ok(Video {
        id,
        title: info
            .title
            .or_else(|| filename.map(|(_, title)| title.to_owned())),
        channel_id: info.channel_id,
        upload_date: info.upload_date.filter(|date| valid_upload_date(date)),
        duration: info.duration.map(|seconds| seconds.round() as i64),
        url: String::new(),
        unavailable: false,
    })
}

fn clean_caption(path: &Path, video: &Video) -> Result<Option<PathBuf>> {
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
        && let Ok(record) = serde_json::from_slice::<Transcript>(&bytes)
        && record.video_id == video.id
        && record.title == title
    {
        let mut rendered = Vec::new();
        write_captions(&mut rendered, &record, vtt)?;
        if rendered == source.as_bytes() {
            return Ok(Some(output));
        }
    }

    let record = Transcript::from_captions(video.id.clone(), title.to_owned(), &source);
    if record.segments.is_empty() {
        tracing::warn!(subtitle = %path.display(), "no valid caption cues");
        return Ok(None);
    }
    write_atomic(&output, |writer| write_record(writer, &record))?;
    write_atomic(path, |writer| write_captions(writer, &record, vtt))?;
    Ok(Some(output))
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
