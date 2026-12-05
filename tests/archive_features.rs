use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};

fn cli(directory: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ytsled"));
    command.current_dir(directory);
    command
}

fn run(directory: &Path, args: &[&str]) -> Result<String> {
    let output = cli(directory).args(args).output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn ingest(directory: &Path, stem: &str, id: &str, channel: &str, text: &str) -> Result<()> {
    let metadata = json!({
        "id":id, "title":"Archive & primer", "channel":channel, "channel_id":channel,
        "upload_date":"20251204", "duration":120, "tags":["rust & data"],
        "description":"<untrusted> & example\n00:00 Ignored description chapter",
        "chapters":[
            {"start_time":0,"end_time":2,"title":"Intro"},
            {"start_time":2,"end_time":120,"title":"Benchmarks & results"}
        ]
    });
    fs::write(directory.join(format!("{stem}.mp4")), b"media fixture")?;
    fs::write(
        directory.join(format!("{stem}.info.json")),
        metadata.to_string(),
    )?;
    fs::write(
        directory.join(format!("{stem}.en.vtt")),
        format!(
            "WEBVTT\n\n00:00.000 --> 00:02.000\nhello archive\n\n00:02.000 --> 00:08.000\n{text}\n",
        ),
    )?;
    run(directory, &["ingest", &format!("{stem}.mp4"), "--nfo"])?;
    Ok(())
}

#[test]
fn indexes_ranks_and_exports_archived_metadata() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let dir = sandbox.path();
    ingest(
        dir,
        "alpha",
        "alpha-id",
        "Studio & Crew",
        "quantum quantum quantum metrics",
    )?;
    ingest(
        dir,
        "beta",
        "beta-id",
        "Other channel",
        "baseline quantum well metrics",
    )?;
    let hits: Value =
        serde_json::from_str(&run(dir, &["search", "quantum", "--json", "--limit", "1"])?)?;
    assert_eq!(hits[0]["video_id"], "alpha-id");
    assert_eq!(hits[0]["chapter_title"], "Benchmarks & results");
    assert_eq!(hits[0]["timestamp"], "00:00:02");
    assert_eq!(hits[0]["url"], "https://youtu.be/alpha-id?t=2");
    assert!(
        hits[0]["snippet"]
            .as_str()
            .context("snippet missing")?
            .contains("[quantum]")
    );
    let filtered: Value = serde_json::from_str(&run(
        dir,
        &["search", "quantum", "--channel", "other channel", "--json"],
    )?)?;
    assert_eq!(filtered[0]["video_id"], "beta-id");

    run(dir, &["export-nfo", "."])?;
    let nfo = fs::read_to_string(dir.join("alpha.nfo"))?;
    for value in [
        "<movie>",
        "&lt;untrusted&gt; &amp; example",
        "<studio>Studio &amp; Crew</studio>",
        "<aired>2025-12-04</aired>",
        "<tag>rust &amp; data</tag>",
        "<chapters>",
    ] {
        assert!(nfo.contains(value), "{value}");
    }
    run(dir, &["export-wiki", "--output", "vault"])?;
    let note = fs::read_to_string(dir.join("vault/video-alpha-id.md"))?;
    assert!(note.contains("channel: \"Studio & Crew\""));
    assert!(note.contains("[[channel-"));
    assert!(note.contains("## Benchmarks &amp; results"));
    assert!(note.contains("[00:02](https://youtu.be/alpha-id?t=2)"));
    run(
        dir,
        &["export-wiki", "--output", "website", "--format", "html"],
    )?;
    let html = fs::read_to_string(dir.join("website/index.html"))?;
    assert!(html.contains("query.addEventListener"));
    assert!(html.contains("Benchmarks &amp; results"));
    assert!(html.contains("https://youtu.be/alpha-id?t=2"));

    let stats: Value = serde_json::from_str(&run(dir, &["stats", "--json"])?)?;
    assert_eq!(stats["videos"], 2);
    assert_eq!(stats["transcripts"], 2);
    assert!(
        stats["storage_bytes"]
            .as_u64()
            .is_some_and(|bytes| bytes > 0)
    );
    fs::write(dir.join("orphan.en.vtt"), "WEBVTT\n")?;
    fs::write(dir.join("orphan.info.json"), "{}")?;
    let report: Value = serde_json::from_str(&run(dir, &["dedupe", "--dry-run", "--json"])?)?;
    assert_eq!(
        report["matching_titles_and_durations"],
        json!([["alpha-id", "beta-id"]])
    );
    assert_eq!(
        report["orphaned_files"]
            .as_array()
            .context("orphan report missing")?
            .len(),
        2
    );
    assert!(dir.join("orphan.en.vtt").exists());
    Ok(())
}

#[test]
fn serves_archive_tools_over_stdio() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let dir = sandbox.path();
    ingest(dir, "alpha", "alpha-id", "Studio", "quantum metrics")?;
    let mut child = cli(dir)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":"search","method":"tools/call","params":{"name":"search_archive","arguments":{"query":"quantum","channel":"Studio","limit":1}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_transcript","arguments":{"video_id":"alpha-id","include_timestamps":false}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"list_channels"}}),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"archive_stats"}}),
    ];
    let mut input = child.stdin.take().context("MCP stdin missing")?;
    for request in requests {
        writeln!(input, "{request}")?;
    }
    drop(input);
    let output = child.wait_with_output()?;
    assert!(output.status.success());
    let responses = String::from_utf8(output.stdout)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(responses.len(), 6);
    assert_eq!(responses[0]["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(
        responses[1]["result"]["tools"]
            .as_array()
            .context("tools missing")?
            .len(),
        4
    );
    assert_eq!(responses[2]["id"], "search");
    assert_eq!(
        responses[2]["result"]["structuredContent"]["matches"][0]["start"],
        2.0
    );
    let transcript = &responses[3]["result"]["structuredContent"];
    assert_eq!(transcript["chapters"][1], "Benchmarks & results");
    assert_eq!(
        transcript["segments"][1]["chapter_title"],
        "Benchmarks & results"
    );
    assert!(transcript["segments"][1].get("start").is_none());
    assert_eq!(
        responses[4]["result"]["structuredContent"]["channels"][0]["name"],
        "Studio"
    );
    assert_eq!(
        responses[5]["result"]["structuredContent"]["transcripts"],
        1
    );
    Ok(())
}

#[test]
fn indexes_cleaned_captions_with_sidecar_chapters() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let dir = sandbox.path();
    fs::create_dir(dir.join("captions"))?;
    fs::write(
        dir.join("captions/video.en.vtt"),
        include_str!("fixtures/rolling.vtt"),
    )?;
    fs::write(
        dir.join("captions/video.info.json"),
        r#"{"id":"clean-id","title":"Cleaned","description":"00:00 Intro\n00:02 Fish examples"}"#,
    )?;
    run(
        dir,
        &[
            "clean-subs",
            "captions",
            "--output",
            "dataset",
            "--format",
            "jsonl",
            "--chunk-words",
            "4",
            "--chunk-overlap",
            "1",
        ],
    )?;
    let records: Vec<Value> = fs::read_to_string(dir.join("dataset/transcripts.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(records[0]["video_id"], "clean-id");
    assert_eq!(records[0]["chapter_title"], "Intro");
    let hits: Value = serde_json::from_str(&run(dir, &["search", "fish", "--json"])?)?;
    assert_eq!(hits[0]["chapter_title"], "Fish examples");
    Ok(())
}

#[test]
fn upgrades_a_v02_archive_and_indexes_its_existing_transcript() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let dir = sandbox.path();
    let saved = dir.join("old.jsonl");
    fs::write(
        &saved,
        r#"{"video_id":"legacy","title":"Legacy archive","text":"restored captions","segments":[{"start":4,"end":5,"text":"restored captions"}]}"#,
    )?;
    let old = Connection::open(dir.join("ytsled.db"))?;
    old.execute_batch(
        "CREATE TABLE videos(id TEXT PRIMARY KEY, channel_id TEXT, title TEXT, upload_date TEXT,
        duration INTEGER, status TEXT, transcript_path TEXT, created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, skip_reason TEXT);
        PRAGMA user_version = 2;"
    )?;
    old.execute("INSERT INTO videos (id, status, title, transcript_path) VALUES ('legacy','completed','Legacy archive',?1)",
        [saved.to_str().context("test path not UTF-8")?])?;
    drop(old);
    let hits: Value = serde_json::from_str(&run(dir, &["search", "restored", "--json"])?)?;
    assert_eq!(hits[0]["url"], "https://youtu.be/legacy?t=4");
    assert!(hits[0]["chapter_title"].is_null());
    Ok(())
}
