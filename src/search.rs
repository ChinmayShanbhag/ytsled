use std::path::Path;

use anyhow::{Result, ensure};
use rusqlite::{Connection, Row, params};
use serde::Serialize;
use ytsled::links::format_timestamp_url;

use crate::{db::Archive, library::CHANNEL};

#[derive(Serialize)]
pub(crate) struct Hit {
    #[cfg(feature = "semantic")]
    #[serde(skip)]
    pub row_id: i64,
    pub video_id: String,
    pub channel: Option<String>,
    pub language: String,
    pub title: String,
    pub chapter_title: Option<String>,
    pub start: f64,
    pub end: f64,
    pub timestamp: String,
    pub url: String,
    pub snippet: String,
}

pub(crate) fn find(
    database: &Path,
    query: &str,
    channel: Option<&str>,
    language: Option<&str>,
    limit: usize,
    semantic: bool,
) -> Result<Vec<Hit>> {
    ensure!(!query.trim().is_empty(), "search query is empty");
    ensure!(
        (1..=1000).contains(&limit),
        "search limit must be between 1 and 1000"
    );
    if semantic {
        #[cfg(feature = "semantic")]
        return crate::semantic::find(database, query, channel, language, limit);
        #[cfg(not(feature = "semantic"))]
        anyhow::bail!("semantic search requires a build with --features semantic");
    }
    lexical(&Archive::read(database)?, query, channel, language, limit)
}

pub(crate) fn lexical(
    connection: &Connection,
    query: &str,
    channel: Option<&str>,
    language: Option<&str>,
    limit: usize,
) -> Result<Vec<Hit>> {
    let expression = expression(query);
    if expression.is_empty() {
        return Ok(Vec::new());
    }
    let mut statement = connection.prepare(&format!(
        "SELECT f.rowid, f.video_id, {CHANNEL}, f.title, f.chapter_title, f.start_sec, f.end_sec,
                snippet(transcripts_fts, 6, '[', ']', ' … ', 20), f.language,
                COALESCE(v.webpage_url, d.url), v.extractor
         FROM transcripts_fts f JOIN videos v ON v.id = f.video_id
         LEFT JOIN video_details d ON d.video_id = v.id
         WHERE transcripts_fts MATCH ?1 AND ({CHANNEL_MATCH}) AND (?4 IS NULL OR f.language = ?4)
         ORDER BY bm25(transcripts_fts, 0, 0, 3, 2, 0, 0, 1, 0), f.rowid LIMIT ?3",
    ))?;
    let rows = statement.query_map(params![expression, channel, limit as i64, language], hit)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn expression(query: &str) -> String {
    query
        .split_whitespace()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) const CHANNEL_MATCH: &str = "?2 IS NULL OR lower(v.channel_id) = lower(?2)
     OR lower(json_extract(d.metadata, '$.channel')) = lower(?2)
     OR lower(json_extract(d.metadata, '$.uploader')) = lower(?2)";

pub(crate) fn hit(row: &Row<'_>) -> rusqlite::Result<Hit> {
    let video_id: String = row.get(1)?;
    let start = row.get(5)?;
    let webpage_url: Option<String> = row.get(9)?;
    let extractor: Option<String> = row.get(10)?;
    Ok(Hit {
        #[cfg(feature = "semantic")]
        row_id: row.get(0)?,
        timestamp: timestamp(start),
        url: format_timestamp_url(
            webpage_url.as_deref(),
            extractor.as_deref(),
            &video_id,
            start,
        ),
        video_id,
        channel: row.get(2)?,
        title: row.get(3)?,
        chapter_title: row.get(4)?,
        start,
        end: row.get(6)?,
        snippet: row.get(7)?,
        language: row.get(8)?,
    })
}

pub(crate) fn timestamp(seconds: f64) -> String {
    let total = seconds.floor() as u64;
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        total / 60 % 60,
        total % 60
    )
}
