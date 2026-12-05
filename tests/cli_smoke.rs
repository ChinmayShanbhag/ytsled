use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use ytsled::transcripts::Transcript;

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
fn sync_retries_transient_errors_and_resumes_failed_videos() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let directory = sandbox.path();
    let fixture = directory.join(format!("yt-dlp-fixture{}", std::env::consts::EXE_SUFFIX));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_ytdlp.rs");
    let rustc =
        Path::new(env!("CARGO")).with_file_name(format!("rustc{}", std::env::consts::EXE_SUFFIX));
    check_success(
        &Command::new(rustc)
            .arg(source)
            .arg("-o")
            .arg(&fixture)
            .output()?,
    )?;

    fs::write(directory.join("archive.txt"), "youtube imported\n")?;
    check_success(
        &cli(directory)
            .args(["import-archive", "archive.txt"])
            .output()?,
    )?;

    let server = TcpListener::bind(("127.0.0.1", 0))?;
    let caption_url = format!("http://{}/captions", server.local_addr()?);
    let server = thread::spawn(move || serve_captions(server));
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
            .env("YTSLED_SMOKE_CAPTION", &caption_url)
            .env("YTSLED_SMOKE_FAIL", fail)
            .output()
    };
    let first = sync("yes")?;
    assert!(!first.status.success());
    assert!(String::from_utf8_lossy(&first.stderr).contains("simulated extractor failure"));
    server
        .join()
        .map_err(|_| anyhow::anyhow!("caption fixture panicked"))??;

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
    assert_eq!(get_status("recover")?, "completed");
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

fn serve_captions(listener: TcpListener) -> Result<()> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let captions = include_str!("fixtures/rolling.vtt");
    for (status, body) in [("503 Service Unavailable", ""), ("200 OK", captions)] {
        let mut connection = loop {
            match listener.accept() {
                Ok((connection, _)) => break connection,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error).context("waiting for a caption request"),
            }
        };
        connection.set_nonblocking(false)?;
        connection.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut reader = BufReader::new(&connection);
        let mut headers = String::new();
        loop {
            let length = headers.len();
            let read = reader.read_line(&mut headers)?;
            if read == 0 || &headers[length..] == "\r\n" {
                break;
            }
        }
        assert!(headers.starts_with("GET /captions "));
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("\r\nx-caption: track\r\n")
        );
        write!(
            connection,
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )?;
    }
    Ok(())
}
