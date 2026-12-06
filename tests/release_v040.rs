use std::{fs, path::Path, process::Command};

use anyhow::{Result, ensure};
use quick_xml::{Reader, events::Event};
use rusqlite::Connection;
use serde_json::{Value, json};
use ytsled::{links::format_timestamp_url, transcripts::subtitle_name};

fn run(directory: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_ytsled"))
        .current_dir(directory)
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn formats_site_urls_and_subtitle_names() {
    let links = [
        (None, Some("youtube"), "https://youtu.be/id?t=252"),
        (
            Some("https://youtu.be/id"),
            None,
            "https://youtu.be/id?t=252",
        ),
        (
            Some("https://www.youtube.com/watch?v=id&t=1&list=list"),
            Some("youtube"),
            "https://www.youtube.com/watch?v=id&list=list&t=252",
        ),
        (
            Some("https://www.twitch.tv/videos/555?quality=720"),
            Some("twitch:vod"),
            "https://www.twitch.tv/videos/555?quality=720&t=0h4m12s",
        ),
        (
            Some("https://vimeo.com/768?share=copy"),
            Some("vimeo"),
            "https://vimeo.com/768?share=copy#t=252s",
        ),
        (
            Some("https://nebula.tv/videos/topic"),
            Some("nebula"),
            "https://nebula.tv/videos/topic#t=252s",
        ),
        (Some("javascript:alert(1)"), Some("generic"), ""),
    ];
    for (url, extractor, expected) in links {
        assert_eq!(format_timestamp_url(url, extractor, "id", 252.9), expected);
    }
    assert_eq!(subtitle_name("video.en"), ("video", "en"));
    assert_eq!(subtitle_name("video.ja"), ("video", "ja"));
    assert_eq!(subtitle_name("video.zh-Hant-TW"), ("video", "zh-Hant-TW"));
    assert_eq!(subtitle_name("video.section"), ("video.section", "und"));
}

#[test]
fn upgrades_v03_tracks_and_preserves_the_index() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let db = Connection::open(dir.join("ytsled.db"))?;
    db.execute_batch(
        "CREATE TABLE videos (id TEXT PRIMARY KEY, channel_id TEXT, title TEXT, upload_date TEXT,
           duration INTEGER, status TEXT, transcript_path TEXT, created_at TEXT, skip_reason TEXT);
         CREATE TABLE documents (video_id TEXT PRIMARY KEY, transcript TEXT NOT NULL);
         CREATE TABLE video_details (video_id TEXT PRIMARY KEY, url TEXT, metadata TEXT NOT NULL);
         CREATE TABLE source_entries (source TEXT, video_id TEXT, PRIMARY KEY(source,video_id));
         CREATE TABLE archive_files (video_id TEXT, path TEXT, PRIMARY KEY(video_id,path));
         CREATE TABLE segment_keys (id INTEGER PRIMARY KEY, video_id TEXT NOT NULL);
         CREATE INDEX segment_video ON segment_keys(video_id);
         CREATE TABLE embeddings (segment_id INTEGER PRIMARY KEY, vector BLOB);
         CREATE VIRTUAL TABLE transcripts_fts USING fts5(video_id UNINDEXED, channel_id UNINDEXED, title,
           chapter_title, start_sec UNINDEXED, end_sec UNINDEXED, text);
         INSERT INTO videos (id, title, status) VALUES ('old', 'Old title', 'completed');
         INSERT INTO segment_keys VALUES (23,'old');
         INSERT INTO embeddings VALUES (23, X'00000000');
         INSERT INTO transcripts_fts (rowid, video_id, title, start_sec, end_sec, text)
           VALUES (23, 'old', 'Old title', 4, 5, 'legacy cue');
         PRAGMA user_version=3;",
    )?;
    db.execute(
        "INSERT INTO documents VALUES ('old',?1)",
        [json!({
            "video_id":"old", "title":"Old title", "text":"legacy cue",
            "segments":[{"start":4.0,"end":5.0,"text":"legacy cue"}]
        })
        .to_string()],
    )?;
    db.execute(
        "INSERT INTO video_details VALUES ('old',NULL,?1)",
        [json!({
            "webpage_url":"https://vimeo.com/old", "extractor":"vimeo"
        })
        .to_string()],
    )?;
    drop(db);
    for _ in 0..2 {
        let hits: Value =
            serde_json::from_str(&run(dir, &["search", "legacy", "--lang", "und", "--json"])?)?;
        assert_eq!(hits[0]["language"], "und");
        assert_eq!(hits[0]["url"], "https://vimeo.com/old#t=4s");
    }
    let db = Connection::open(dir.join("ytsled.db"))?;
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?,
        4
    );
    assert_eq!(
        db.query_row("SELECT segment_id FROM embeddings", [], |row| row
            .get::<_, i64>(0))?,
        23
    );
    Ok(())
}

#[test]
fn reindexes_and_packs_multiple_tracks_without_touching_inputs() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let media = dir.join("storage");
    fs::create_dir(&media)?;
    fs::write(
        media.join("video.info.json"),
        json!({
            "id":"555", "title":"One & two", "channel":"Station & friends", "channel_id":"station",
            "extractor":"twitch:vod","webpage_url":"https://www.twitch.tv/videos/555",
            "description":"00:00 Intro\n04:12 Topic & examples", "duration":350, "tags":["A & B"]
        })
        .to_string(),
    )?;
    let english = "WEBVTT\n\n04:12.000 --> 04:14.000\nArchive words &amp; examples\n";
    let japanese = "WEBVTT\n\n04:12.000 --> 04:14.000\nArchive 日本語\n";
    fs::write(media.join("video.en.vtt"), english)?;
    fs::write(media.join("video.ja.vtt"), japanese)?;
    fs::write(media.join("bad.es.srt"), "empty")?;
    for _ in 0..2 {
        run(dir, &["reindex", "storage"])?;
    }
    let hits: Value = serde_json::from_str(&run(dir, &["search", "archive", "--json"])?)?;
    assert_eq!(hits.as_array().map(Vec::len), Some(2));
    let filtered: Value =
        serde_json::from_str(&run(dir, &["search", "archive", "--lang", "JA", "--json"])?)?;
    assert_eq!(filtered.as_array().map(Vec::len), Some(1));
    assert_eq!(filtered[0]["language"], "ja");
    assert_eq!(
        filtered[0]["url"],
        "https://www.twitch.tv/videos/555?t=0h4m12s"
    );
    assert_eq!(filtered[0]["chapter_title"], "Topic & examples");
    run(
        dir,
        &[
            "pack",
            "--query",
            "archive",
            "--channel",
            "station",
            "--lang",
            "ja",
            "--max-tokens",
            "160",
            "--output",
            "context.xml",
        ],
    )?;
    let xml = fs::read_to_string(dir.join("context.xml"))?;
    assert!(xml.len().div_ceil(4) <= 160);
    assert!(xml.contains("日本語"));
    assert!(xml.contains("Topic &amp; examples"));
    assert!(!xml.contains("Archive words"));
    let mut reader = Reader::from_str(&xml);
    loop {
        if matches!(reader.read_event()?, Event::Eof) {
            break;
        }
    }
    run(
        dir,
        &[
            "pack",
            "--lang",
            "en",
            "--max-tokens",
            "80",
            "--output",
            "context.md",
        ],
    )?;
    let markdown = fs::read_to_string(dir.join("context.md"))?;
    assert!(markdown.len().div_ceil(4) <= 80);
    assert!(markdown.contains("https://www.twitch.tv/videos/555?t=0h4m12s"));
    assert!(markdown.contains("Archive words"));
    run(dir, &["export-wiki", "--lang", "ja", "--output", "wiki"])?;
    let wiki = fs::read_to_string(dir.join("wiki/video-555.md"))?;
    assert!(wiki.contains("日本語"));
    assert!(!wiki.contains("Archive words"));
    fs::remove_file(media.join("bad.es.srt"))?;
    run(
        dir,
        &[
            "clean-subs",
            "storage",
            "--lang",
            "ja",
            "--output",
            "filtered",
            "--format",
            "jsonl",
        ],
    )?;
    let output = fs::read_to_string(dir.join("filtered/transcripts.jsonl"))?;
    assert_eq!(output.lines().count(), 1);
    assert_eq!(serde_json::from_str::<Value>(&output)?["language"], "ja");
    assert_eq!(fs::read_to_string(media.join("video.en.vtt"))?, english);
    assert_eq!(fs::read_to_string(media.join("video.ja.vtt"))?, japanese);
    let stats: Value = serde_json::from_str(&run(dir, &["stats", "--json"])?)?;
    assert_eq!(stats["videos"], 1);
    assert_eq!(stats["transcripts"], 1);
    Ok(())
}

#[test]
fn doctor_reports_missing_tools_and_leaves_archive_uncreated() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let output = Command::new(env!("CARGO_BIN_EXE_ytsled"))
        .current_dir(temp.path())
        .env("PATH", "")
        .args(["doctor", "--json"])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["fts5"], true);
    assert!(report["sqlite_version"].is_string());
    assert_eq!(report["yt_dlp"]["available"], false);
    assert_eq!(report["ffmpeg"]["available"], false);
    assert_eq!(report["database_size_bytes"], 0);
    assert!(
        report["free_disk_bytes"]
            .as_u64()
            .is_some_and(|bytes| bytes > 0)
    );
    assert!(!temp.path().join("ytsled.db").exists());
    Ok(())
}
