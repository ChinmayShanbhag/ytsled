use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use ytsled::transcripts::Transcript;

use crate::metadata::Metadata;

const VIDEOS_SCHEMA: &str = "
    CREATE TABLE videos (
        id TEXT PRIMARY KEY NOT NULL,
        channel_id TEXT,
        title TEXT,
        upload_date TEXT,
        duration INTEGER,
        status TEXT NOT NULL CHECK (status IN ('pending', 'completed', 'failed', 'skipped')),
        transcript_path TEXT,
        created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
        skip_reason TEXT
    );";

pub(crate) struct Video {
    pub id: String,
    pub channel_id: Option<String>,
    pub title: Option<String>,
    pub upload_date: Option<String>,
    pub duration: Option<i64>,
    pub url: String,
    pub unavailable: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum SkipReason {
    Unavailable,
    NoCaptions,
    Date,
}

pub(crate) struct Archive {
    pub(crate) connection: Connection,
    _lock: File,
}

impl Archive {
    pub fn open(path: &Path) -> Result<Self> {
        let mut lock_path = path.as_os_str().to_os_string();
        lock_path.push(".lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)
            .with_context(|| format!("opening archive lock for {}", path.display()))?;
        lock.try_lock()
            .with_context(|| format!("locking archive {}", path.display()))?;

        let mut connection = Connection::open(path)
            .with_context(|| format!("opening archive {}", path.display()))?;
        connection.busy_timeout(Duration::from_secs(5))?;
        let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        ensure!(version <= 4, "unsupported archive schema version {version}");
        if version < 2 {
            let migration = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing: bool = migration.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'videos')",
                [],
                |row| row.get(0),
            )?;
            if existing {
                migration.execute_batch("ALTER TABLE videos RENAME TO videos_v1;")?;
            }
            migration.execute_batch(VIDEOS_SCHEMA)?;
            if existing {
                migration.execute_batch(
                    "INSERT INTO videos (id, channel_id, title, upload_date, duration, status, transcript_path, created_at)
                     SELECT id, channel_id, title, upload_date, duration, status, transcript_path, created_at FROM videos_v1;
                     DROP TABLE videos_v1;",
                )?;
            }
            migration.pragma_update(None, "user_version", 2)?;
            migration.commit().context("migrating the archive")?;
        }
        if version < 3 {
            migrate_search(&mut connection)?;
        }
        if version < 4 {
            migrate_tracks(&mut connection)?;
        }
        Ok(Self {
            connection,
            _lock: lock,
        })
    }

    pub fn read(path: &Path) -> Result<Connection> {
        if !path.exists() {
            drop(Self::open(path)?);
        }
        let connect = || -> Result<Connection> {
            let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .with_context(|| format!("opening archive {}", path.display()))?;
            connection.busy_timeout(Duration::from_secs(5))?;
            Ok(connection)
        };
        let connection = connect()?;
        let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version < 4 {
            drop(connection);
            drop(Self::open(path)?);
            return connect();
        }
        ensure!(version == 4, "unsupported archive schema version {version}");
        Ok(connection)
    }

    pub fn import_file(&mut self, path: &Path) -> Result<usize> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        self.import(BufReader::new(file))
            .with_context(|| format!("importing {}", path.display()))
    }

    fn import(&mut self, archive: impl BufRead) -> Result<usize> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut imported = 0;
        {
            let mut insert = transaction.prepare(
                "INSERT INTO videos (id, status) VALUES (?1, 'completed')
                 ON CONFLICT(id) DO UPDATE SET status = 'completed', skip_reason = NULL
                 WHERE videos.status <> 'completed'",
            )?;
            for (index, line) in archive.lines().enumerate() {
                let line_number = index + 1;
                let line = line.with_context(|| format!("reading archive line {line_number}"))?;
                let line = line.trim_start_matches('\u{feff}').trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let (_, id) = line
                    .split_once(char::is_whitespace)
                    .with_context(|| format!("missing video ID on archive line {line_number}"))?;
                imported += insert.execute([id.trim()])?;
            }
        }
        transaction.commit().context("committing archive import")?;
        Ok(imported)
    }

    pub fn cutoff(&self, days: u32) -> Result<String> {
        let cutoff: Option<String> = self.connection.query_row(
            "SELECT strftime('%Y%m%d', 'now', ?1)",
            [format!("-{days} days")],
            |row| row.get(0),
        )?;
        cutoff.context("--since is outside the supported date range")
    }

    pub fn stage(
        &mut self,
        catalog: Vec<Video>,
        cutoff: Option<&str>,
        source: Option<&str>,
        retry_no_captions: bool,
    ) -> Result<Vec<Video>> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut pending = Vec::new();
        {
            let mut stage = transaction.prepare(
                "INSERT INTO videos (id, channel_id, title, upload_date, duration, status)
                 SELECT ?1, ?2, ?3, ?4, ?5, 'pending'
                 WHERE ?6 IS NULL OR ?4 IS NULL OR ?4 >= ?6 OR ?7
                 ON CONFLICT(id) DO UPDATE SET
                    channel_id = COALESCE(excluded.channel_id, videos.channel_id),
                    title = COALESCE(excluded.title, videos.title),
                    upload_date = COALESCE(excluded.upload_date, videos.upload_date),
                    duration = COALESCE(excluded.duration, videos.duration),
                    status = 'pending',
                    transcript_path = NULL,
                    skip_reason = NULL
                 WHERE (videos.status IN ('pending', 'failed') OR videos.skip_reason = 'date'
                        OR (?8 AND videos.skip_reason = 'no_captions'))
                 AND (?6 IS NULL OR COALESCE(excluded.upload_date, videos.upload_date) IS NULL
                     OR COALESCE(excluded.upload_date, videos.upload_date) >= ?6 OR ?7)
                 RETURNING upload_date",
            )?;
            let mut membership = transaction.prepare(
                "INSERT OR IGNORE INTO source_entries (source, video_id) VALUES (?1, ?2)",
            )?;
            let mut location = transaction.prepare(
                "INSERT INTO video_details (video_id, url) VALUES (?1, ?2)
                 ON CONFLICT(video_id) DO UPDATE SET url = COALESCE(excluded.url, video_details.url)"
            )?;
            for mut video in catalog {
                if let Some(source) = source {
                    membership.execute(params![source, video.id])?;
                }
                let selected = stage
                    .query_row(
                        params![
                            video.id,
                            video.channel_id,
                            video.title,
                            video.upload_date,
                            video.duration,
                            cutoff,
                            video.unavailable,
                            retry_no_captions,
                        ],
                        |row| row.get::<_, Option<String>>(0),
                    )
                    .optional()
                    .with_context(|| format!("staging video {}", video.id))?;
                if let Some(date) = selected {
                    location.execute(params![
                        video.id,
                        (!video.url.is_empty()).then_some(&video.url)
                    ])?;
                    video.upload_date = date;
                    pending.push(video);
                }
            }
        }
        transaction
            .commit()
            .context("committing the catalog diff")?;
        Ok(pending)
    }

    pub fn complete(&self, video: &Video, transcript: Option<&Path>) -> Result<()> {
        self.finish(video, "completed", transcript, None)
    }

    pub fn fail(&self, video: &Video) -> Result<()> {
        self.finish(video, "failed", None, None)
    }

    pub fn skip(&self, video: &Video, reason: SkipReason) -> Result<()> {
        let reason = match reason {
            SkipReason::Unavailable => "unavailable",
            SkipReason::NoCaptions => "no_captions",
            SkipReason::Date => "date",
        };
        self.finish(video, "skipped", None, Some(reason))
    }

    pub fn record_download(&self, video: &Video, transcript: Option<&Path>) -> Result<()> {
        self.connection.execute(
            "INSERT INTO videos (id, channel_id, title, upload_date, duration, status, transcript_path)
             VALUES (?1, ?2, ?3, ?4, ?5, 'completed', ?6)
             ON CONFLICT(id) DO UPDATE SET
                channel_id = COALESCE(excluded.channel_id, videos.channel_id),
                title = COALESCE(excluded.title, videos.title),
                upload_date = COALESCE(excluded.upload_date, videos.upload_date),
                duration = COALESCE(excluded.duration, videos.duration),
                transcript_path = COALESCE(excluded.transcript_path, videos.transcript_path),
                status = 'completed',
                skip_reason = NULL",
            params![
                video.id, video.channel_id, video.title, video.upload_date, video.duration,
                transcript.map(path_as_text).transpose()?,
            ],
        ).with_context(|| format!("archiving downloaded video {}", video.id))?;
        Ok(())
    }

    fn finish(
        &self,
        video: &Video,
        status: &str,
        transcript: Option<&Path>,
        reason: Option<&str>,
    ) -> Result<()> {
        let id = &video.id;
        let transcript = transcript.map(path_as_text).transpose()?;
        let changed = self
            .connection
            .execute(
                "UPDATE videos SET status = ?2, transcript_path = ?3,
                 channel_id = COALESCE(?4, channel_id), title = COALESCE(?5, title),
                 upload_date = COALESCE(?6, upload_date), duration = COALESCE(?7, duration),
                 skip_reason = ?8
                 WHERE id = ?1 AND status = 'pending'",
                params![
                    id,
                    status,
                    transcript,
                    video.channel_id,
                    video.title,
                    video.upload_date,
                    video.duration,
                    reason,
                ],
            )
            .with_context(|| format!("recording {status} for video {id}"))?;
        ensure!(changed == 1, "video {id} has no pending archive entry");
        Ok(())
    }
}

fn migrate_search(connection: &mut Connection) -> Result<()> {
    let migration = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    migration.execute_batch(
        "CREATE TABLE video_details (
            video_id TEXT PRIMARY KEY NOT NULL, url TEXT, metadata TEXT NOT NULL DEFAULT '{}'
         );
         CREATE TABLE source_entries (
            source TEXT NOT NULL, video_id TEXT NOT NULL, PRIMARY KEY(source, video_id)
         );
         CREATE TABLE documents (video_id TEXT PRIMARY KEY NOT NULL, transcript TEXT NOT NULL);
         CREATE TABLE archive_files (
            video_id TEXT NOT NULL, path TEXT NOT NULL, PRIMARY KEY(video_id, path)
         );
         CREATE TABLE segment_keys (id INTEGER PRIMARY KEY, video_id TEXT NOT NULL);
         CREATE INDEX segment_video ON segment_keys(video_id);
         CREATE VIRTUAL TABLE transcripts_fts USING fts5(
            video_id UNINDEXED, channel_id UNINDEXED, title, chapter_title, start_sec UNINDEXED,
            end_sec UNINDEXED, text, tokenize='unicode61'
         );
         CREATE TABLE embeddings (segment_id INTEGER PRIMARY KEY, vector BLOB NOT NULL);",
    )?;
    migration.pragma_update(None, "user_version", 3)?;
    migration
        .commit()
        .context("migrating transcript search index")
}

fn migrate_tracks(connection: &mut Connection) -> Result<()> {
    let migration = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for column in ["webpage_url", "extractor"] {
        let exists: bool = migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('videos') WHERE name = ?1)",
            [column],
            |row| row.get(0),
        )?;
        if !exists {
            migration.execute_batch(&format!("ALTER TABLE videos ADD COLUMN {column} TEXT"))?;
        }
    }
    migration.execute_batch(
        "UPDATE videos SET
            webpage_url = COALESCE(webpage_url, (SELECT json_extract(metadata, '$.webpage_url')
                FROM video_details WHERE video_id = videos.id)),
            extractor = COALESCE(extractor, (SELECT json_extract(metadata, '$.extractor')
                FROM video_details WHERE video_id = videos.id));
         ALTER TABLE documents RENAME TO documents_v3;
         CREATE TABLE documents (
            video_id TEXT NOT NULL, language TEXT NOT NULL DEFAULT 'und',
            transcript TEXT NOT NULL, PRIMARY KEY(video_id, language)
         );
         INSERT INTO documents (video_id, transcript) SELECT video_id, transcript FROM documents_v3;
         DROP TABLE documents_v3;
         ALTER TABLE segment_keys ADD COLUMN language TEXT NOT NULL DEFAULT 'und';
         DROP INDEX segment_video;
         CREATE INDEX segment_video ON segment_keys(video_id, language);
         ALTER TABLE transcripts_fts RENAME TO transcripts_fts_v3;
         CREATE VIRTUAL TABLE transcripts_fts USING fts5(
            video_id UNINDEXED, channel_id UNINDEXED, title, chapter_title, start_sec UNINDEXED,
            end_sec UNINDEXED, text, language UNINDEXED, tokenize='unicode61'
         );
         INSERT INTO transcripts_fts (rowid, video_id, channel_id, title, chapter_title, start_sec, end_sec, text, language)
           SELECT rowid, video_id, channel_id, title, chapter_title, start_sec, end_sec, text, 'und'
           FROM transcripts_fts_v3;
         DROP TABLE transcripts_fts_v3;",
    )?;
    {
        let mut statement = migration.prepare(
            "SELECT id, channel_id, transcript_path FROM videos v WHERE transcript_path IS NOT NULL AND NOT EXISTS
             (SELECT 1 FROM documents WHERE video_id = v.id)",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let (id, channel, path): (String, Option<String>, String) =
                (row.get(0)?, row.get(1)?, row.get(2)?);
            if let Ok(bytes) = fs::read(&path)
                && let Ok(record) = serde_json::from_slice::<Transcript>(&bytes)
                && record.video_id == id
            {
                index_transcript(&migration, &record, channel.as_deref())?;
            }
        }
    }
    migration.pragma_update(None, "user_version", 4)?;
    migration
        .commit()
        .context("migrating archive language tracks")
}

pub(crate) fn save_metadata(connection: &Connection, id: &str, metadata: &Metadata) -> Result<()> {
    let extractor = metadata
        .extractor
        .as_deref()
        .or(metadata.extractor_key.as_deref());
    connection.execute(
        "UPDATE videos SET webpage_url = COALESCE(?2, webpage_url), extractor = COALESCE(?3, extractor)
         WHERE id = ?1", params![id, metadata.webpage_url, extractor],
    )?;
    let mut value = serde_json::to_value(metadata)?;
    if let Some(object) = value.as_object_mut() {
        object.retain(|_, value| !value.is_null());
    }
    connection.execute(
        "INSERT INTO video_details (video_id, url, metadata) VALUES (?1, ?2, ?3)
         ON CONFLICT(video_id) DO UPDATE SET url = COALESCE(excluded.url, video_details.url),
         metadata = json_patch(video_details.metadata, excluded.metadata)",
        params![id, metadata.webpage_url, value.to_string()],
    )?;
    Ok(())
}

pub(crate) fn record_file(connection: &Connection, id: &str, path: &Path) -> Result<()> {
    let path = std::path::absolute(path)?;
    connection.execute(
        "INSERT OR IGNORE INTO archive_files (video_id, path) VALUES (?1, ?2)",
        params![id, path_as_text(&path)?],
    )?;
    Ok(())
}

pub(crate) fn index_transcript(
    connection: &Connection,
    transcript: &Transcript,
    channel: Option<&str>,
) -> Result<()> {
    let language = &transcript.language;
    let serialized = serde_json::to_string(transcript)?;
    let mutated = connection.execute(
        "INSERT INTO documents (video_id, language, transcript) VALUES (?1, ?2, ?3)
         ON CONFLICT(video_id, language) DO UPDATE SET transcript = excluded.transcript
         WHERE documents.transcript <> excluded.transcript",
        params![transcript.video_id, language, serialized],
    )?;
    if mutated == 0 {
        connection.execute(
            "UPDATE transcripts_fts SET channel_id = COALESCE(?1, channel_id)
             WHERE rowid IN (SELECT id FROM segment_keys WHERE video_id = ?2 AND language = ?3)
             AND ?1 IS NOT NULL AND channel_id IS NOT ?1",
            params![channel, transcript.video_id, language],
        )?;
        return Ok(());
    }
    connection.execute(
        "DELETE FROM embeddings WHERE segment_id IN (SELECT id FROM segment_keys WHERE video_id = ?1 AND language = ?2)",
        params![transcript.video_id, language],
    )?;
    connection.execute(
        "DELETE FROM transcripts_fts WHERE rowid IN (SELECT id FROM segment_keys WHERE video_id = ?1 AND language = ?2)",
        params![transcript.video_id, language],
    )?;
    connection.execute(
        "DELETE FROM segment_keys WHERE video_id = ?1 AND language = ?2",
        params![transcript.video_id, language],
    )?;
    let mut key =
        connection.prepare("INSERT INTO segment_keys (video_id, language) VALUES (?1, ?2)")?;
    let mut insert = connection.prepare(
        "INSERT INTO transcripts_fts (rowid, video_id, channel_id, title, chapter_title, start_sec, end_sec, text, language)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?;
    for segment in &transcript.segments {
        key.execute(params![transcript.video_id, language])?;
        insert.execute(params![
            connection.last_insert_rowid(),
            transcript.video_id,
            channel,
            transcript.title,
            segment.chapter_title,
            segment.start,
            segment.end,
            segment.text,
            language,
        ])?;
    }
    Ok(())
}

fn path_as_text(path: &Path) -> Result<&str> {
    path.to_str().context("transcript path is not UTF-8")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_import_is_atomic_and_idempotent() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let mut archive = Archive::open(&sandbox.path().join("archive.db"))?;
        let mut source = String::from("\u{feff}# yt-dlp archive\n\n");
        for index in 0..20_000 {
            use std::fmt::Write;
            writeln!(source, "youtube video-{index}")?;
        }
        assert_eq!(archive.import(source.as_bytes())?, 20_000);
        assert_eq!(archive.import(source.as_bytes())?, 0);
        assert!(
            archive
                .import("youtube rolled-back\ninvalid\n".as_bytes())
                .is_err()
        );
        let total: i64 = archive.connection.query_row(
            "SELECT count(*) FROM videos WHERE status = 'completed'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(total, 20_000);
        Ok(())
    }

    #[test]
    fn migrates_existing_archives_and_retries_interrupted_or_failed_work() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let path = sandbox.path().join("archive.db");
        let old = Connection::open(&path)?;
        old.execute_batch(
            "CREATE TABLE videos (
                id TEXT PRIMARY KEY NOT NULL, channel_id TEXT, title TEXT, upload_date TEXT, duration INTEGER,
                status TEXT NOT NULL CHECK (status IN ('pending', 'completed', 'failed')),
                transcript_path TEXT, created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
             );
             INSERT INTO videos (id, status, title, transcript_path, created_at)
             VALUES ('done', 'completed', 'Old title', 'old.jsonl', '2025-01-01 01:00:00');
             INSERT INTO videos (id, status) VALUES ('failed', 'failed');
             PRAGMA user_version = 1;",
        )?;
        drop(old);

        let catalog = || {
            ["done", "failed", "interrupted", "private"]
                .into_iter()
                .map(|id| Video {
                    id: id.to_owned(),
                    url: format!("https://example.test/{id}"),
                    title: None,
                    channel_id: None,
                    upload_date: None,
                    duration: None,
                    unavailable: id == "private",
                })
                .collect()
        };
        let mut archive = Archive::open(&path)?;
        let pending = archive.stage(catalog(), None, None, false)?;
        assert_eq!(
            pending
                .iter()
                .map(|video| video.id.as_str())
                .collect::<Vec<_>>(),
            ["failed", "interrupted", "private"]
        );
        archive.fail(&pending[0])?;
        archive.skip(&pending[2], SkipReason::Unavailable)?;
        drop(archive);

        let mut archive = Archive::open(&path)?;
        let pending = archive.stage(catalog(), None, None, false)?;
        assert_eq!(
            pending
                .iter()
                .map(|video| video.id.as_str())
                .collect::<Vec<_>>(),
            ["failed", "interrupted"]
        );
        archive.complete(&pending[0], Some(Path::new("new.jsonl")))?;
        assert_eq!(archive.stage(catalog(), None, None, false)?.len(), 1);
        let preserved: (String, String, String) = archive.connection.query_row(
            "SELECT title, transcript_path, created_at FROM videos WHERE id = 'done'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert_eq!(
            preserved,
            (
                "Old title".into(),
                "old.jsonl".into(),
                "2025-01-01 01:00:00".into()
            )
        );
        Ok(())
    }
}
