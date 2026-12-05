use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub(crate) struct Video {
    pub id: String,
    pub channel_id: Option<String>,
    pub title: Option<String>,
    pub upload_date: Option<String>,
    pub duration: Option<i64>,
    pub url: String,
}

pub(crate) struct Archive {
    connection: Connection,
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
        ensure!(version <= 1, "unsupported archive schema version {version}");
        if version == 0 {
            let migration = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            migration.execute_batch(
                "CREATE TABLE IF NOT EXISTS videos (
                    id TEXT PRIMARY KEY NOT NULL,
                    channel_id TEXT,
                    title TEXT,
                    upload_date TEXT,
                    duration INTEGER,
                    status TEXT NOT NULL CHECK (status IN ('pending', 'completed', 'failed')),
                    transcript_path TEXT,
                    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
                );
                PRAGMA user_version = 1;",
            )?;
            migration.commit().context("migrating the archive")?;
        }
        Ok(Self {
            connection,
            _lock: lock,
        })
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
                 ON CONFLICT(id) DO UPDATE SET status = 'completed'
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

    pub fn stage(&mut self, catalog: Vec<Video>) -> Result<Vec<Video>> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut pending = Vec::new();
        {
            let mut stage = transaction.prepare(
                "INSERT INTO videos (id, channel_id, title, upload_date, duration, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'pending')
                 ON CONFLICT(id) DO UPDATE SET
                    channel_id = COALESCE(excluded.channel_id, videos.channel_id),
                    title = COALESCE(excluded.title, videos.title),
                    upload_date = COALESCE(excluded.upload_date, videos.upload_date),
                    duration = COALESCE(excluded.duration, videos.duration),
                    status = 'pending',
                    transcript_path = NULL
                 WHERE videos.status <> 'completed'
                 RETURNING id",
            )?;
            for video in catalog {
                let selected = stage
                    .query_row(
                        params![
                            video.id,
                            video.channel_id,
                            video.title,
                            video.upload_date,
                            video.duration
                        ],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()
                    .with_context(|| format!("staging video {}", video.id))?;
                if selected.is_some() {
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
        self.finish(video, "completed", transcript)
    }

    pub fn fail(&self, video: &Video) -> Result<()> {
        self.finish(video, "failed", None)
    }

    fn finish(&self, video: &Video, status: &str, transcript: Option<&Path>) -> Result<()> {
        let id = &video.id;
        let transcript = transcript
            .map(|path| path.to_str().context("transcript path is not UTF-8"))
            .transpose()?;
        let changed = self
            .connection
            .execute(
                "UPDATE videos SET status = ?2, transcript_path = ?3,
                 channel_id = COALESCE(?4, channel_id), title = COALESCE(?5, title),
                 upload_date = COALESCE(?6, upload_date), duration = COALESCE(?7, duration)
                 WHERE id = ?1 AND status = 'pending'",
                params![
                    id,
                    status,
                    transcript,
                    video.channel_id,
                    video.title,
                    video.upload_date,
                    video.duration
                ],
            )
            .with_context(|| format!("recording {status} for video {id}"))?;
        ensure!(changed == 1, "video {id} has no pending archive entry");
        Ok(())
    }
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
}
