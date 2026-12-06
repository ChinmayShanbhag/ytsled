use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use walkdir::WalkDir;
use ytsled::{links::format_timestamp_url, transcripts::Transcript};

use crate::{exporter::is_subtitle, metadata::Metadata};

pub(crate) const CHANNEL: &str = "COALESCE(json_extract(d.metadata, '$.channel'), json_extract(d.metadata, '$.uploader'), v.channel_id)";

pub(crate) struct Entry {
    pub id: String,
    pub title: String,
    pub status: String,
    pub channel: Option<String>,
    pub date: Option<String>,
    pub duration: Option<i64>,
    pub url: Option<String>,
    pub metadata: Metadata,
    pub webpage_url: Option<String>,
    pub extractor: Option<String>,
    pub transcript: Option<Transcript>,
}

impl Entry {
    pub fn link(&self, seconds: f64) -> String {
        format_timestamp_url(
            self.webpage_url.as_deref(),
            self.extractor.as_deref(),
            &self.id,
            seconds,
        )
    }
}

pub(crate) fn tracks(
    connection: &Connection,
    query: Option<&str>,
    channel: Option<&str>,
    language: Option<&str>,
    include_metadata_only: bool,
) -> Result<Vec<Entry>> {
    let channel_match = crate::search::CHANNEL_MATCH;
    let mut statement = connection.prepare(&format!(
        "SELECT v.id, COALESCE(v.title, v.id), v.status, {CHANNEL}, v.upload_date, v.duration,
                d.url, d.metadata, t.transcript, COALESCE(v.webpage_url, d.url), v.extractor
         FROM videos v LEFT JOIN documents t ON t.video_id = v.id
         LEFT JOIN video_details d ON d.video_id = v.id
         WHERE (?1 IS NULL OR t.language = ?1) AND ({channel_match}) AND (?4 OR t.language IS NOT NULL)
           AND (?3 IS NULL OR (t.video_id, t.language) IN (
                 SELECT video_id, language FROM transcripts_fts WHERE transcripts_fts MATCH ?3))
         ORDER BY v.upload_date DESC, v.id, t.language"
    ))?;
    let mut rows = statement.query(params![language, channel, query, include_metadata_only])?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        entries.push(entry(row)?);
    }
    Ok(entries)
}

pub(crate) fn entries(
    connection: &Connection,
    source: Option<&str>,
    details: bool,
) -> Result<Vec<Entry>> {
    let mut statement = connection.prepare(&format!(
        "SELECT v.id, COALESCE(v.title, v.id), v.status, {CHANNEL}, v.upload_date, v.duration,
                d.url, CASE WHEN ?2 THEN d.metadata END, CASE WHEN ?2 THEN t.transcript END,
                COALESCE(v.webpage_url, d.url), v.extractor
         FROM videos v LEFT JOIN video_details d ON d.video_id = v.id
         LEFT JOIN documents t ON ?2 AND t.video_id = v.id AND t.language = (
             SELECT language FROM documents WHERE video_id = v.id ORDER BY language <> 'en', language = 'und', language LIMIT 1
         )
         WHERE ?1 IS NULL OR EXISTS (
            SELECT 1 FROM source_entries s WHERE s.source = ?1 AND s.video_id = v.id
         )
         ORDER BY v.upload_date DESC, v.id"
    ))?;
    let mut rows = statement.query(params![source, details])?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        entries.push(entry(row)?);
    }
    Ok(entries)
}

fn entry(row: &Row<'_>) -> Result<Entry> {
    let metadata: Option<String> = row.get(7)?;
    let transcript: Option<String> = row.get(8)?;
    Ok(Entry {
        id: row.get(0)?,
        title: row.get(1)?,
        status: row.get(2)?,
        channel: row.get(3)?,
        date: row.get(4)?,
        duration: row.get(5)?,
        url: row.get(6)?,
        webpage_url: row.get(9)?,
        extractor: row.get(10)?,
        metadata: metadata
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default(),
        transcript: transcript
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?,
    })
}

pub(crate) fn transcript(
    connection: &Connection,
    id: &str,
    language: Option<&str>,
) -> Result<Option<Transcript>> {
    let json: Option<String> = connection
        .query_row(
            "SELECT transcript FROM documents WHERE video_id = ?1 AND (?2 IS NULL OR language = ?2)
             ORDER BY language <> 'en', language = 'und', language LIMIT 1",
            params![id, language],
            |row| row.get(0),
        )
        .optional()?;
    Ok(json.as_deref().map(serde_json::from_str).transpose()?)
}

#[derive(Serialize)]
pub(crate) struct Channel {
    id: Option<String>,
    pub name: String,
    pub videos: i64,
}

pub(crate) fn channels(connection: &Connection) -> Result<Vec<Channel>> {
    let mut statement = connection.prepare(&format!(
        "SELECT v.channel_id, COALESCE({CHANNEL}, 'Unknown'), COUNT(*)
         FROM videos v LEFT JOIN video_details d ON d.video_id = v.id
         GROUP BY v.channel_id, COALESCE({CHANNEL}, 'Unknown')
         ORDER BY COUNT(*) DESC, 2 COLLATE NOCASE"
    ))?;
    let rows = statement.query_map([], |row| {
        Ok(Channel {
            id: row.get(0)?,
            name: row.get(1)?,
            videos: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[derive(Serialize)]
pub(crate) struct Stats {
    pub videos: i64,
    pub archived_hours: f64,
    pub storage_bytes: u64,
    pub transcripts: i64,
    pub top_channels: Vec<Channel>,
}

pub(crate) fn stats(connection: &Connection, database: &Path) -> Result<Stats> {
    let (videos, seconds, transcripts): (i64, i64, i64) = connection.query_row(
        "SELECT (SELECT COUNT(*) FROM videos),
            (SELECT COALESCE(SUM(duration), 0) FROM videos WHERE status = 'completed'),
            (SELECT COUNT(DISTINCT video_id) FROM documents)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let mut files = connection.prepare(
        "SELECT path FROM archive_files UNION SELECT transcript_path FROM videos WHERE transcript_path IS NOT NULL"
    )?;
    let mut paths = files
        .query_map([], |row| row.get::<_, String>(0).map(PathBuf::from))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    paths.push(database.to_owned());
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = database.as_os_str().to_os_string();
        name.push(suffix);
        paths.push(PathBuf::from(name));
    }
    let storage_bytes = paths
        .into_iter()
        .filter_map(|path| fs::canonicalize(path).ok())
        .collect::<HashSet<_>>()
        .into_iter()
        .filter_map(|path| fs::metadata(path).ok())
        .map(|metadata| metadata.len())
        .sum();
    let mut top_channels = channels(connection)?;
    top_channels.truncate(10);
    Ok(Stats {
        videos,
        archived_hours: seconds as f64 / 3600.0,
        storage_bytes,
        transcripts,
        top_channels,
    })
}

#[derive(Serialize)]
pub(crate) struct DuplicateReport {
    pub repeated_ids: Vec<(String, i64)>,
    pub matching_titles_and_durations: Vec<Vec<String>>,
    pub orphaned_files: Vec<PathBuf>,
}

pub(crate) fn dedupe(connection: &Connection, directory: &Path) -> Result<DuplicateReport> {
    let mut repeated = connection.prepare(
        "SELECT video_id, COUNT(*) FROM source_entries GROUP BY video_id HAVING COUNT(*) > 1 ORDER BY video_id",
    )?;
    let repeated_ids = repeated
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut title_rows = connection.prepare(
        "SELECT id, title, duration FROM videos WHERE title IS NOT NULL AND duration > 0 ORDER BY id",
    )?;
    let mut groups = BTreeMap::<(String, i64), Vec<String>>::new();
    for row in title_rows.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })? {
        let (id, title, duration) = row?;
        let normalized: String = title
            .chars()
            .filter(|character| character.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        if !normalized.is_empty() {
            groups.entry((normalized, duration)).or_default().push(id);
        }
    }
    let matching_titles_and_durations = groups
        .into_values()
        .filter(|group| group.len() > 1)
        .collect();
    let mut stored = connection.prepare("SELECT path FROM archive_files")?;
    let known = stored
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter_map(|path| fs::canonicalize(path).ok())
        .collect::<HashSet<_>>();
    let mut media = HashSet::new();
    let mut sidecars = Vec::new();
    for entry in WalkDir::new(directory).into_iter().filter_entry(|entry| {
        entry.depth() == 0 || !matches!(entry.file_name().to_str(), Some(".git" | "target"))
    }) {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.into_path();
        if is_media(&path) {
            media.insert(path.with_extension(""));
        } else if is_subtitle(&path) || path.to_string_lossy().ends_with(".info.json") {
            sidecars.push(path);
        }
    }
    let mut orphaned_files = Vec::new();
    for path in sidecars {
        if fs::canonicalize(&path).is_ok_and(|absolute| known.contains(&absolute)) {
            continue;
        }
        let stem = path.with_extension("");
        if !media.contains(&stem) && !media.contains(&stem.with_extension("")) {
            orphaned_files.push(path);
        }
    }
    orphaned_files.sort();
    Ok(DuplicateReport {
        repeated_ids,
        matching_titles_and_durations,
        orphaned_files,
    })
}

pub(crate) fn is_media(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "mp4"
                    | "mkv"
                    | "webm"
                    | "mov"
                    | "avi"
                    | "m4v"
                    | "mp3"
                    | "m4a"
                    | "opus"
                    | "ogg"
                    | "wav"
                    | "flac"
            )
        })
}
