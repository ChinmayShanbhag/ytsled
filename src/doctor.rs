use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use rusqlite::Connection;
use serde::Serialize;
use tokio::{process::Command, time::timeout};

#[derive(Serialize)]
struct Tool {
    path: Option<PathBuf>,
    available: bool,
}

#[derive(Serialize)]
struct Report {
    yt_dlp: Tool,
    yt_dlp_version: Option<String>,
    ffmpeg: Tool,
    ffprobe: Tool,
    sqlite_version: String,
    fts5: bool,
    database_path: PathBuf,
    database_size_bytes: u64,
    free_disk_bytes: Option<u64>,
    hints: Vec<&'static str>,
}

pub(crate) async fn run(database: &Path, json: bool) -> Result<()> {
    let yt_dlp = find("yt-dlp");
    let ffmpeg = find("ffmpeg");
    let ffprobe = find("ffprobe");
    let yt_dlp_version = if let Some(path) = &yt_dlp.path {
        timeout(
            Duration::from_secs(5),
            Command::new(path)
                .arg("--version")
                .kill_on_drop(true)
                .output(),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .filter(|result| result.status.success())
        .map(|result| String::from_utf8_lossy(&result.stdout).trim().to_owned())
        .filter(|version| !version.is_empty())
    } else {
        None
    };
    let database_path = std::path::absolute(database).context("resolving archive path")?;
    let database_size_bytes = fs::metadata(&database_path)
        .map(|data| data.len())
        .unwrap_or(0);
    let free_disk_bytes = database_path
        .ancestors()
        .find(|path| path.is_dir())
        .and_then(|path| fs2::available_space(path).ok());
    let sqlite = Connection::open_in_memory()?;
    let fts5 = sqlite
        .execute("CREATE VIRTUAL TABLE check_fts USING fts5(text)", [])
        .is_ok();
    let mut hints = Vec::new();
    if !yt_dlp.available {
        hints.push("Install yt-dlp and add it to PATH for sync and watch.");
    } else if yt_dlp_version.is_none() {
        hints.push("Run yt-dlp --version directly to diagnose the executable.");
    }
    if !ffmpeg.available || !ffprobe.available {
        hints.push("Install FFmpeg and add both ffmpeg and ffprobe to PATH for media processing.");
    }
    if !fts5 {
        hints.push("Install a ytsled build that uses bundled SQLite with FTS5.");
    }
    if free_disk_bytes.is_none() {
        hints.push("Check access to the filesystem containing the archive.");
    }
    let report = Report {
        yt_dlp,
        yt_dlp_version,
        ffmpeg,
        ffprobe,
        sqlite_version: rusqlite::version().into(),
        fts5,
        database_path,
        database_size_bytes,
        free_disk_bytes,
        hints,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        for (name, tool) in [
            ("yt-dlp", &report.yt_dlp),
            ("ffmpeg", &report.ffmpeg),
            ("ffprobe", &report.ffprobe),
        ] {
            println!(
                "{name}: {}",
                tool.path
                    .as_deref()
                    .map_or_else(|| "missing".into(), Path::to_string_lossy)
            );
        }
        if let Some(version) = &report.yt_dlp_version {
            println!("yt-dlp version: {version}");
        }
        println!("SQLite {} (FTS5: {})", report.sqlite_version, report.fts5);
        println!(
            "Database: {} ({} bytes)",
            report.database_path.display(),
            report.database_size_bytes
        );
        if let Some(bytes) = report.free_disk_bytes {
            println!("Available disk space: {bytes} bytes");
        }
        for hint in &report.hints {
            println!("{hint}");
        }
    }
    Ok(())
}

fn find(name: &str) -> Tool {
    #[cfg(windows)]
    let suffixes = env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into());
    #[cfg(not(windows))]
    let suffixes = "";
    let path = env::var_os("PATH")
        .and_then(|path| {
            env::split_paths(&path).find_map(|directory| {
                suffixes
                    .split(';')
                    .map(|ext| directory.join(format!("{name}{ext}")))
                    .find(|path| is_executable(path))
            })
        })
        .and_then(|path| std::path::absolute(path).ok());
    Tool {
        available: path.is_some(),
        path,
    }
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    metadata.is_file()
}
