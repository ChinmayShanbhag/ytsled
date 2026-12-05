use std::path::Path;

use anyhow::{Result, ensure};
use rusqlite::{Connection, Row, params};
use serde::Serialize;

use crate::{db::Archive, library::CHANNEL};

#[derive(Serialize)]
pub(crate) struct Hit {
    #[cfg(feature = "semantic")]
    #[serde(skip)]
    pub row_id: i64,
    pub video_id: String,
    pub channel: Option<String>,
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
        return crate::semantic::find(database, query, channel, limit);
        #[cfg(not(feature = "semantic"))]
        anyhow::bail!("semantic search requires a build with --features semantic");
    }
    lexical(&Archive::read(database)?, query, channel, limit)
}

pub(crate) fn lexical(
    connection: &Connection,
    query: &str,
    channel: Option<&str>,
    limit: usize,
) -> Result<Vec<Hit>> {
    let expression = query
        .split_whitespace()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ");
    if expression.is_empty() {
        return Ok(Vec::new());
    }
    let mut statement = connection.prepare(&format!(
        "SELECT f.rowid, f.video_id, {CHANNEL}, f.title, f.chapter_title, f.start_sec, f.end_sec,
                snippet(transcripts_fts, 6, '[', ']', ' … ', 20)
         FROM transcripts_fts f JOIN videos v ON v.id = f.video_id
         LEFT JOIN video_details d ON d.video_id = v.id
         WHERE transcripts_fts MATCH ?1 AND ({CHANNEL_MATCH})
         ORDER BY bm25(transcripts_fts, 0, 0, 3, 2, 0, 0, 1), f.rowid LIMIT ?3",
    ))?;
    let rows = statement.query_map(params![expression, channel, limit as i64], hit)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(crate) const CHANNEL_MATCH: &str = "?2 IS NULL OR lower(v.channel_id) = lower(?2)
     OR lower(json_extract(d.metadata, '$.channel')) = lower(?2)
     OR lower(json_extract(d.metadata, '$.uploader')) = lower(?2)";

pub(crate) fn hit(row: &Row<'_>) -> rusqlite::Result<Hit> {
    let video_id: String = row.get(1)?;
    let start = row.get(5)?;
    Ok(Hit {
        #[cfg(feature = "semantic")]
        row_id: row.get(0)?,
        timestamp: timestamp(start),
        url: link(&video_id, start),
        video_id,
        channel: row.get(2)?,
        title: row.get(3)?,
        chapter_title: row.get(4)?,
        start,
        end: row.get(6)?,
        snippet: row.get(7)?,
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

pub(crate) fn link(id: &str, seconds: f64) -> String {
    let mut encoded = String::new();
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    format!("https://youtu.be/{encoded}?t={}", seconds.floor() as u64)
}
