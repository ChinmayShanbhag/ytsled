use std::{
    collections::{BTreeMap, HashSet},
    io::BufReader,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use tokio::{
    io::AsyncReadExt,
    process::Command,
    time::{Duration, timeout},
};
use tokio_util::io::SyncIoBridge;

use crate::{db::Video, metadata::Metadata};

pub(crate) struct YtDlp {
    executable: PathBuf,
    extra: Vec<String>,
}

#[derive(Deserialize)]
struct Catalog {
    id: Option<String>,
    webpage_url: Option<String>,
    url: Option<String>,
    channel_id: Option<String>,
    title: Option<String>,
    upload_date: Option<String>,
    availability: Option<String>,
    duration: Option<f64>,
    entries: Option<Vec<Option<Catalog>>>,
}

impl Catalog {
    fn collect(
        self,
        inherited_channel: Option<&str>,
        input_url: Option<&str>,
        seen: &mut HashSet<String>,
        videos: &mut Vec<Video>,
    ) {
        if let Some(entries) = self.entries {
            let channel = self.channel_id.as_deref().or(inherited_channel);
            for entry in entries.into_iter().flatten() {
                entry.collect(channel, None, seen, videos);
            }
        } else if let Some(id) = self.id
            && !id.is_empty()
            && seen.insert(id.clone())
        {
            let url = self
                .webpage_url
                .filter(|url| !url.is_empty())
                .or(self.url)
                .or_else(|| input_url.map(str::to_owned))
                .unwrap_or_default();
            let unavailable =
                url.is_empty() || unavailable(self.availability.as_deref(), self.title.as_deref());
            videos.push(Video {
                id,
                url,
                channel_id: self
                    .channel_id
                    .or_else(|| inherited_channel.map(str::to_owned)),
                title: self.title,
                upload_date: self.upload_date.filter(|date| valid_upload_date(date)),
                duration: self.duration.map(|seconds| seconds.round() as i64),
                unavailable,
            });
        }
    }
}

#[derive(Deserialize)]
struct VideoDetails {
    channel_id: Option<String>,
    title: Option<String>,
    upload_date: Option<String>,
    availability: Option<String>,
    duration: Option<f64>,
    subtitles: Option<BTreeMap<String, Vec<Track>>>,
    automatic_captions: Option<BTreeMap<String, Vec<Track>>>,
    channel: Option<String>,
    uploader: Option<String>,
    description: Option<String>,
    tags: Option<Vec<String>>,
    chapters: Option<Vec<ytsled::chapters::Chapter>>,
    webpage_url: Option<String>,
    extractor: Option<String>,
    extractor_key: Option<String>,
}

#[derive(Deserialize)]
struct Track {
    ext: Option<String>,
    data: Option<String>,
}

impl Track {
    fn native(&self) -> bool {
        matches!(self.ext.as_deref(), Some("vtt" | "srt"))
    }
}

pub(crate) struct Caption {
    pub language: String,
    automatic: bool,
    native: bool,
    pub data: Option<String>,
}

impl YtDlp {
    pub fn new(executable: PathBuf, extra: Option<&str>) -> Result<Self> {
        let extra = extra
            .map(|args| shlex::split(args).context("invalid quoting in --ytdlp-args"))
            .transpose()?
            .unwrap_or_default();
        Ok(Self { executable, extra })
    }

    pub async fn catalog(&self, url: &str, max: Option<usize>) -> Result<Vec<Video>> {
        let range = max.map(|max| format!(":{max}"));
        let mut arguments = vec!["--flat-playlist", "--ignore-errors", "--dump-single-json"];
        if let Some(range) = range.as_deref() {
            arguments.extend(["--playlist-items", range]);
        }
        let catalog: Catalog = self
            .read_json(&arguments, url)
            .await
            .context("extracting the flat playlist")?;
        let mut videos = Vec::new();
        catalog.collect(None, Some(url), &mut HashSet::new(), &mut videos);
        if let Some(max) = max {
            videos.truncate(max);
        }
        Ok(videos)
    }

    pub async fn resolve(
        &self,
        video: &mut Video,
        language: &str,
        prefer_any_track_to_transcribing: bool,
    ) -> Result<(Metadata, Option<Caption>)> {
        ensure!(!video.url.is_empty(), "playlist entry has no video URL");
        let details: VideoDetails = timeout(
            Duration::from_secs(90),
            self.read_json(
                &[
                    "--no-playlist",
                    "--ignore-no-formats-error",
                    "--dump-single-json",
                ],
                &video.url,
            ),
        )
        .await
        .context("timed out resolving video details")?
        .context("resolving video details")?;
        video.channel_id = details.channel_id.or(video.channel_id.take());
        video.unavailable = unavailable(details.availability.as_deref(), details.title.as_deref());
        video.title = details.title.or(video.title.take());
        video.upload_date = details
            .upload_date
            .filter(|date| valid_upload_date(date))
            .or(video.upload_date.take());
        video.duration = details
            .duration
            .map(|seconds| seconds.round() as i64)
            .or(video.duration);
        let metadata = Metadata {
            id: Some(video.id.clone()),
            title: video.title.clone(),
            channel_id: video.channel_id.clone(),
            channel: details.channel,
            uploader: details.uploader,
            upload_date: video.upload_date.clone(),
            duration: video.duration.map(|duration| duration as f64),
            description: details.description,
            tags: details.tags,
            chapters: details.chapters,
            webpage_url: details
                .webpage_url
                .or_else(|| Some(video.url.clone()).filter(|url| !url.is_empty())),
            extractor: details.extractor,
            extractor_key: details.extractor_key,
        };

        let sets = [
            (false, details.subtitles),
            (true, details.automatic_captions),
        ];
        for preferred in [true, false] {
            if !preferred && !prefer_any_track_to_transcribing {
                break;
            }
            for (automatic, tracks) in &sets {
                let selected = tracks
                    .iter()
                    .flat_map(|tracks| tracks.iter())
                    .filter(|(code, tracks)| {
                        !tracks.is_empty()
                            && (!preferred
                                || code.eq_ignore_ascii_case(language)
                                || code.get(..language.len()).is_some_and(|prefix| {
                                    prefix.eq_ignore_ascii_case(language)
                                        && matches!(
                                            code.as_bytes().get(language.len()),
                                            Some(b'-' | b'_')
                                        )
                                }))
                    })
                    .min_by_key(|(code, _)| !code.eq_ignore_ascii_case(language));
                if let Some((language, tracks)) = selected {
                    let track = ["vtt", "srt"]
                        .into_iter()
                        .find_map(|extension| {
                            tracks
                                .iter()
                                .rfind(|track| track.ext.as_deref() == Some(extension))
                        })
                        .or_else(|| tracks.last())
                        .context("caption track has no formats")?;
                    let native = track.native();
                    return Ok((
                        metadata,
                        Some(Caption {
                            language: language.clone(),
                            automatic: *automatic,
                            native,
                            data: track.data.clone().filter(|_| native),
                        }),
                    ));
                }
            }
        }
        Ok((metadata, None))
    }

    pub async fn download_caption(&self, url: &str, caption: &Caption) -> Result<String> {
        let temporary = tempfile::tempdir().context("creating subtitle download directory")?;
        let mut language = String::new();
        for character in caption.language.chars() {
            if r"\.^$|?*+()[]{}-".contains(character) {
                language.push('\\');
            }
            language.push(character);
        }
        let mut command = self.command();
        command.args([
            "--no-playlist",
            "--skip-download",
            "--ignore-no-formats-error",
            "--retries",
            "3",
            "--retry-sleep",
            "http:exp=0.25:1",
        ]);
        command.arg(if caption.automatic {
            "--write-auto-subs"
        } else {
            "--write-subs"
        });
        command.args(["--sub-langs", &language, "--sub-format", "vtt/srt/best"]);
        if !caption.native {
            command.args(["--convert-subs", "srt"]);
        }
        command
            .arg("--paths")
            .arg(temporary.path())
            .args(["-o", "caption.%(ext)s"]);
        timeout(Duration::from_secs(120), self.download(command, url))
            .await
            .context("timed out downloading subtitles with yt-dlp")??;

        let mut files = tokio::fs::read_dir(temporary.path()).await?;
        while let Some(file) = files.next_entry().await? {
            let path = file.path();
            if matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("vtt" | "srt")
            ) {
                return tokio::fs::read_to_string(&path)
                    .await
                    .with_context(|| format!("reading downloaded subtitle {}", path.display()));
            }
        }
        bail!(
            "yt-dlp produced no VTT or SRT file for {}",
            caption.language
        );
    }

    pub async fn download_media(&self, url: &str, output: &Path, stem: &str) -> Result<PathBuf> {
        let mut command = self.command();
        let result = command
            .args([
                "--no-playlist",
                "--no-overwrites",
                "--no-simulate",
                "--print",
                "after_move:%(filepath)j",
                "--paths",
            ])
            .arg(output)
            .arg("-o")
            .arg(format!("{stem}.%(ext)s"))
            .args(["--", url])
            .output()
            .await
            .context("downloading media")?;
        check_exit(result.status, &result.stderr)?;
        let path: PathBuf =
            serde_json::from_slice(&result.stdout).context("reading the media path from yt-dlp")?;
        ensure!(
            path.is_file(),
            "downloaded media is missing at {}",
            path.display()
        );
        Ok(path)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.executable);
        command
            .args([
                "--ignore-config",
                "--no-cache-dir",
                "--socket-timeout",
                "30",
            ])
            .args(&self.extra)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }

    async fn read_json<T: DeserializeOwned + Send + 'static>(
        &self,
        arguments: &[&str],
        url: &str,
    ) -> Result<T> {
        let mut child = self
            .command()
            .args(arguments)
            .args(["--", url])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting {}", self.executable.display()))?;
        let stdout = child.stdout.take().context("opening yt-dlp stdout")?;
        let mut stderr = child.stderr.take().context("opening yt-dlp stderr")?;
        let pipe = SyncIoBridge::new(stdout);
        let parser =
            tokio::task::spawn_blocking(move || serde_json::from_reader(BufReader::new(pipe)));
        let mut diagnostics = Vec::new();
        let (status, errors, parsed) =
            tokio::join!(child.wait(), stderr.read_to_end(&mut diagnostics), parser);
        errors.context("reading yt-dlp stderr")?;
        check_exit(status.context("waiting for yt-dlp")?, &diagnostics)?;
        parsed
            .context("joining the yt-dlp JSON parser")?
            .context("parsing yt-dlp JSON")
    }

    async fn download(&self, mut command: Command, url: &str) -> Result<()> {
        let output = command
            .args(["--", url])
            .stdout(Stdio::null())
            .output()
            .await
            .with_context(|| format!("running {}", self.executable.display()))?;
        check_exit(output.status, &output.stderr)
    }
}

fn check_exit(status: ExitStatus, diagnostics: &[u8]) -> Result<()> {
    ensure!(
        status.success(),
        "yt-dlp exited with {status}: {}",
        String::from_utf8_lossy(diagnostics).trim()
    );
    Ok(())
}

pub(crate) fn valid_upload_date(date: &str) -> bool {
    date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit())
}

fn unavailable(availability: Option<&str>, title: Option<&str>) -> bool {
    matches!(
        availability,
        Some("private" | "unavailable" | "needs_auth" | "subscriber_only" | "premium_only")
    ) || matches!(
        title,
        Some("[Private video]" | "[Deleted video]" | "[Unavailable video]")
    )
}
