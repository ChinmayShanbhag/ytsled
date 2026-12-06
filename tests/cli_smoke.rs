use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use anyhow::{Result, ensure};
use rusqlite::Connection;
use ytsled::transcripts::{Chunk, Transcript};

fn cli(directory: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ytsled"));
    command.current_dir(directory);
    command
}

fn check_success(output: &Output) -> Result<()> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn imports_an_archive_and_exports_each_caption_format() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let directory = sandbox.path();
    fs::write(
        directory.join("archive.txt"),
        "youtube imported\nyoutube imported\n",
    )?;
    check_success(
        &cli(directory)
            .args(["import-archive", "archive.txt"])
            .output()?,
    )?;
    let archive = Connection::open(directory.join("ytsled.db"))?;
    let count: i64 = archive.query_row("SELECT count(*) FROM videos", [], |row| row.get(0))?;
    assert_eq!(count, 1);

    let input = directory.join("captions").join("nested");
    fs::create_dir_all(&input)?;
    fs::write(
        input.join("Demo [clip].en.vtt"),
        include_str!("fixtures/rolling.vtt"),
    )?;
    fs::write(
        input.join("Demo [clip].en.srt"),
        "1\n00:00:01,000 --> 00:00:02,000\nOther source\n",
    )?;
    for format in ["jsonl", "txt", "md"] {
        check_success(
            &cli(directory)
                .args([
                    "clean-subs",
                    "captions",
                    "--output",
                    "dataset",
                    "--format",
                    format,
                    "--timestamps",
                ])
                .output()?,
        )?;
    }
    let dataset = fs::read_to_string(directory.join("dataset").join("transcripts.jsonl"))?;
    let records: Vec<Transcript> = dataset
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].text, "Other source");
    assert_eq!(records[1].video_id, "clip");
    assert_eq!(records[1].title, "Demo");
    assert_eq!(records[1].segments.len(), 3);
    let readable = directory.join("dataset").join("nested");
    let markdown = fs::read_to_string(readable.join("Demo [clip].en.vtt.md"))?;
    assert!(markdown.starts_with("# Demo\n\n[00:00:00.000] Hello world."));
    let text = fs::read_to_string(readable.join("Demo [clip].en.srt.txt"))?;
    assert_eq!(text, "[00:00:01.000] Other source\n");
    Ok(())
}

#[test]
fn sync_downloads_with_ytdlp_and_resumes_failed_videos() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let directory = sandbox.path();
    let fixture = compile_ytdlp_fixture(directory)?;

    fs::write(directory.join("archive.txt"), "youtube imported\n")?;
    check_success(
        &cli(directory)
            .args(["import-archive", "archive.txt"])
            .output()?,
    )?;

    let sync = |fail| {
        cli(directory)
            .args([
                "sync",
                "https://example.test/catalog",
                "--concurrency",
                "2",
                "--media",
                "--yt-dlp",
            ])
            .arg(&fixture)
            .env("YTSLED_SMOKE_FAIL", fail)
            .output()
    };
    let first = sync("yes")?;
    assert!(!first.status.success());
    assert!(String::from_utf8_lossy(&first.stderr).contains("simulated extractor failure"));

    let archive = Connection::open(directory.join("ytsled.db"))?;
    let get_status = |id: &str| {
        archive.query_row("SELECT status FROM videos WHERE id = ?1", [id], |row| {
            row.get::<_, String>(0)
        })
    };
    assert_eq!(get_status("recover")?, "failed");
    assert_eq!(get_status("fallback")?, "completed");
    let (status, title, date, duration, path): (String, String, String, i64, String) = archive
        .query_row(
            "SELECT status, title, upload_date, duration, transcript_path FROM videos WHERE id = 'direct'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )?;
    assert_eq!(
        (status.as_str(), title.as_str(), date.as_str(), duration),
        ("completed", "Detailed title", "20220102", 43)
    );
    let transcript: Transcript = serde_json::from_str(&fs::read_to_string(path)?)?;
    assert_eq!(
        transcript.text,
        "Hello world. Fish & chips <3 Fish & chips <3"
    );
    assert!(
        directory
            .join("transcripts/media/video-direct.mp4")
            .is_file()
    );
    assert!(directory.join("transcripts/video-fallback.jsonl").is_file());

    check_success(&sync("no")?)?;
    assert_eq!(get_status("recover")?, "skipped");
    assert_eq!(get_status("imported")?, "completed");
    let path: Option<String> = archive.query_row(
        "SELECT transcript_path FROM videos WHERE id = 'recover'",
        [],
        |row| row.get(0),
    )?;
    assert!(path.is_none());
    assert!(
        directory
            .join("transcripts/media/video-recover.mp4")
            .is_file()
    );
    Ok(())
}

fn compile_ytdlp_fixture(directory: &Path) -> Result<std::path::PathBuf> {
    let fixture = directory.join(format!("yt-dlp-fixture{}", std::env::consts::EXE_SUFFIX));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_ytdlp.rs");
    let rustc =
        Path::new(env!("CARGO")).with_file_name(format!("rustc{}", std::env::consts::EXE_SUFFIX));
    check_success(
        &Command::new(rustc)
            .arg("--edition=2024")
            .arg(source)
            .arg("-o")
            .arg(&fixture)
            .output()?,
    )?;
    Ok(fixture)
}

#[test]
fn forwards_quoted_args_and_transcribes_only_when_tracks_are_missing() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let fixture = compile_ytdlp_fixture(dir)?;
    let executable = fixture.to_string_lossy().replace('\\', "/");
    let template = format!("'{executable}' --transcribe-test {{input}} --out-prefix {{output}}");
    let mut command = cli(dir);
    command
        .args(["sync", "https://example.test/transcribe", "--yt-dlp"])
        .arg(&fixture);
    check_success(&command.output()?)?;
    let db = Connection::open(dir.join("ytsled.db"))?;
    let get_status = || {
        db.query_row(
            "SELECT status FROM videos WHERE id = 'missing'",
            [],
            |row| row.get::<_, String>(0),
        )
    };
    assert_eq!(get_status()?, "skipped");
    check_success(
        &command
            .args([
                "--transcribe-cmd",
                &template,
                "--ytdlp-args",
                "--proxy 'http://proxy.test/value with spaces'",
            ])
            .env("YTSLED_CHECK_ARGS", "yes")
            .output()?,
    )?;
    assert_eq!(get_status()?, "completed");
    assert!(dir.join("transcripts/media/video-missing.es.vtt").is_file());

    fs::write(dir.join("Local file [a1].wav"), "media")?;
    check_success(
        &cli(dir)
            .args([
                "ingest",
                "Local file [a1].wav",
                "--transcribe-cmd",
                &template,
            ])
            .output()?,
    )?;
    check_success(
        &cli(dir)
            .args([
                "ingest",
                "Local file [a1].wav",
                "--transcribe-cmd",
                "missing-program {input}",
            ])
            .output()?,
    )?;
    let output = cli(dir)
        .args(["search", "testimony", "--lang", "es", "--json"])
        .output()?;
    check_success(&output)?;
    let hits: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(hits.as_array().map(Vec::len), Some(2));
    assert!(
        hits.as_array()
            .into_iter()
            .flatten()
            .any(|hit| hit["url"] == "https://vimeo.com/missing#t=4s")
    );

    let config = format!(
        "ytdlp_args = \"--proxy 'http://proxy.test/value with spaces'\"\ntranscribe_cmd = {}\n\
        [[channels]]\nurl = \"https://example.test/transcribe\"\nyt_dlp = {}\n",
        serde_json::to_string(&template)?,
        serde_json::to_string(&executable)?
    );
    fs::write(dir.join("watch.toml"), config)?;
    check_success(
        &cli(dir)
            .args(["--database", "watch.db", "watch", "--config", "watch.toml"])
            .env("YTSLED_CHECK_ARGS", "yes")
            .output()?,
    )?;
    let data = fs::read_to_string(dir.join("transcripts/watch-1/transcripts.jsonl"))?;
    let transcript: Transcript = serde_json::from_str(&data)?;
    assert_eq!(transcript.language, "es");
    Ok(())
}

#[test]
fn runs_watchlist_exports_and_tracks_videos_shared_by_sources() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let directory = sandbox.path();
    let fixture = compile_ytdlp_fixture(directory)?;
    check_success(&cli(directory).args(["watch", "--init"]).output()?)?;
    assert!(!cli(directory).args(["watch", "--init"]).status()?.success());
    let executable = serde_json::to_string(&fixture.to_string_lossy())?;
    fs::write(
        directory.join("ytsled.toml"),
        format!(
            "[[channels]]\nurl='https://example.test/one/demo'\noutput='one'\nformats=['jsonl','md','nfo','obsidian']\nchunk_words=5\nchunk_overlap=1\nyt_dlp={executable}\n\
         [[channels]]\nurl='https://example.test/two/demo'\noutput='two'\nformats=['jsonl']\nyt_dlp={executable}\n"
        ),
    )?;
    check_success(&cli(directory).arg("watch").output()?)?;
    let chunks = fs::read_to_string(directory.join("one/transcripts.jsonl"))?;
    let chunks = chunks
        .lines()
        .map(serde_json::from_str::<Chunk>)
        .collect::<Result<Vec<_>, _>>()?;
    assert!(chunks.len() >= 2);
    for path in [
        "one/video-demo.md",
        "one/video-demo.nfo",
        "one/obsidian/video-demo.md",
        "two/transcripts.jsonl",
    ] {
        assert!(directory.join(path).is_file(), "missing {path}");
    }
    let output = cli(directory)
        .args(["dedupe", "--dry-run", "--json"])
        .output()?;
    check_success(&output)?;
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["repeated_ids"], serde_json::json!([["demo", 2]]));
    Ok(())
}

#[test]
fn sync_bounds_the_catalog_and_rechecks_cached_dates_only_when_eligible() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let directory = sandbox.path();
    let fixture = compile_ytdlp_fixture(directory)?;
    let today =
        Connection::open_in_memory()?.query_row("SELECT strftime('%Y%m%d', 'now')", [], |row| {
            row.get::<_, String>(0)
        })?;
    let sync = |incremental, deny_old| {
        let mut command = cli(directory);
        command
            .args(["sync", "https://example.test/incremental", "--yt-dlp"])
            .arg(&fixture);
        command
            .env("YTSLED_SMOKE_TODAY", &today)
            .env("YTSLED_SMOKE_DENY_OLD", deny_old);
        if incremental {
            command
                .args(["--since", "7", "--max-videos", "6"])
                .env("YTSLED_SMOKE_RANGE", ":6");
        }
        command.output()
    };
    check_success(&sync(true, "no")?)?;
    let db = Connection::open(directory.join("ytsled.db"))?;
    let skip = |id| {
        db.query_row(
            "SELECT status, skip_reason FROM videos WHERE id = ?1",
            [id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
    };
    assert_eq!(
        skip("private0001")?,
        ("skipped".into(), Some("unavailable".into()))
    );
    assert_eq!(
        skip("deleted0001")?,
        ("skipped".into(), Some("unavailable".into()))
    );
    assert_eq!(
        skip("nocaption01")?,
        ("skipped".into(), Some("no_captions".into()))
    );
    assert_eq!(
        skip("olddetail01")?,
        ("skipped".into(), Some("date".into()))
    );
    assert_eq!(skip("recent00001")?, ("completed".into(), None));
    assert!(matches!(
        skip("oldflat0001"),
        Err(rusqlite::Error::QueryReturnedNoRows)
    ));
    assert!(matches!(
        skip("beyondlimit"),
        Err(rusqlite::Error::QueryReturnedNoRows)
    ));

    check_success(&sync(true, "yes")?)?;
    check_success(&sync(false, "no")?)?;
    assert_eq!(skip("oldflat0001")?, ("completed".into(), None));
    assert_eq!(skip("olddetail01")?, ("completed".into(), None));
    assert_eq!(skip("beyondlimit")?, ("completed".into(), None));
    Ok(())
}

#[test]
fn chunked_export_writes_records_and_keeps_previous_output_after_invalid_input() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let directory = sandbox.path();
    fs::create_dir(directory.join("captions"))?;
    fs::write(
        directory.join("captions/a.vtt"),
        include_str!("fixtures/rolling.vtt"),
    )?;
    let export = |overlap| {
        cli(directory)
            .args([
                "clean-subs",
                "captions",
                "--output",
                "out",
                "--format",
                "jsonl",
                "--chunk-words",
                "4",
                "--chunk-overlap",
                overlap,
            ])
            .output()
    };
    assert!(!export("4")?.status.success());
    check_success(&export("1")?)?;
    let dataset = directory.join("out/transcripts.jsonl");
    let before = fs::read_to_string(&dataset)?;
    let chunks = before
        .lines()
        .map(serde_json::from_str::<Chunk>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(chunks[0].chunk_index, 0);
    assert_eq!(chunks[1].chunk_index, 1);
    assert_eq!(chunks[0].text, "Hello world. Fish &");
    assert!(chunks[1].text.starts_with("& "));
    assert!(chunks[1].start < chunks[0].end);

    for invalid in ["", "1\nbad time --> 00:00:01,000\nbroken\n"] {
        fs::write(directory.join("captions/bad.srt"), invalid)?;
        let result = export("1")?;
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("no caption cues"));
        assert_eq!(fs::read_to_string(&dataset)?, before);
    }
    Ok(())
}

#[test]
fn ingest_normalizes_adjacent_subtitles_and_records_media_idempotently() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let directory = sandbox.path();
    let media = "Demo [demo1234567].mp4";
    let vtt = directory.join("Demo [demo1234567].en.vtt");
    let srt = directory.join("Demo [demo1234567].fr.srt");
    let empty = directory.join("Demo [demo1234567].de.vtt");
    fs::write(directory.join(media), b"media fixture")?;
    fs::write(&vtt, include_str!("fixtures/rolling.vtt"))?;
    fs::write(
        &srt,
        "1\n00:00:00,000 --> 00:00:01,000\n<i>Manual &amp; clean</i>\n",
    )?;
    fs::write(&empty, "WEBVTT\n")?;
    fs::write(directory.join("Other [unrelated].en.vtt"), "untouched\n")?;
    check_success(&cli(directory).args(["ingest", media]).output()?)?;
    let cleaned_vtt = fs::read_to_string(&vtt)?;
    assert!(!cleaned_vtt.contains("<c"));
    assert!(cleaned_vtt.contains("Fish &amp; chips &lt;3"));
    assert!(fs::read_to_string(&srt)?.contains("Manual &amp; clean"));
    assert!(!fs::read_to_string(&srt)?.contains("<i>"));
    assert_eq!(fs::read_to_string(&empty)?, "WEBVTT\n");
    assert_eq!(fs::read_to_string(directory.join(media))?, "media fixture");
    assert_eq!(
        fs::read_to_string(directory.join("Other [unrelated].en.vtt"))?,
        "untouched\n"
    );
    check_success(&cli(directory).args(["ingest", media]).output()?)?;
    assert_eq!(fs::read_to_string(&vtt)?, cleaned_vtt);

    let db = Connection::open(directory.join("ytsled.db"))?;
    let (id, status, path): (String, String, String) = db.query_row(
        "SELECT id, status, transcript_path FROM videos",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!((id.as_str(), status.as_str()), ("demo1234567", "completed"));
    let record: Transcript = serde_json::from_str(&fs::read_to_string(path)?)?;
    assert_eq!(record.video_id, id);
    assert_eq!(record.text, "Hello world. Fish & chips <3 Fish & chips <3");

    fs::write(directory.join("custom.mp4"), b"media fixture")?;
    fs::write(
        directory.join("custom.info.json"),
        r#"{"id":"metadata-id","title":"Metadata title","upload_date":"20260101"}"#,
    )?;
    check_success(&cli(directory).args(["ingest", "custom.mp4"]).output()?)?;
    let record: (String, String, Option<String>) = db.query_row(
        "SELECT title, upload_date, transcript_path FROM videos WHERE id = 'metadata-id'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(record, ("Metadata title".into(), "20260101".into(), None));
    Ok(())
}
