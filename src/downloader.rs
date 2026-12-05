use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use indicatif::{ProgressBar, ProgressStyle};
use reqwest::{Client, StatusCode, header::ACCEPT_ENCODING};
use tokio::{
    sync::Semaphore,
    task::{JoinSet, spawn_blocking},
    time::sleep,
};
use tokio_util::sync::CancellationToken;
use ytsled::transcripts::Transcript;

use crate::{
    cli::SyncArgs,
    db::{Archive, SkipReason, Video},
    exporter,
    ytdlp::{Caption, YtDlp},
};

struct Downloader {
    client: Client,
    yt_dlp: YtDlp,
    output: PathBuf,
    language: String,
    media: bool,
    cutoff: Option<String>,
}

enum Outcome<T> {
    Completed(T),
    Skipped(SkipReason),
}

pub(crate) async fn sync(
    database: PathBuf,
    args: SyncArgs,
    shutdown: CancellationToken,
) -> Result<()> {
    let concurrency = args.concurrency.get();
    ensure!(
        concurrency <= Semaphore::MAX_PERMITS,
        "concurrency is too high"
    );
    let language = args.language.trim();
    ensure!(!language.is_empty(), "caption language cannot be empty");
    let output = std::path::absolute(&args.output).context("resolving the output directory")?;
    ensure!(
        output.to_str().is_some(),
        "output path must be UTF-8 for the SQLite archive"
    );
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(45))
        .build()
        .context("building the subtitle HTTP client")?;
    let yt_dlp = YtDlp::new(args.yt_dlp);

    let catalog = tokio::select! {
        biased;
        _ = shutdown.cancelled() => return Ok(()),
        catalog = yt_dlp.catalog(&args.url, args.max_videos.map(std::num::NonZeroUsize::get)) => catalog?,
    };
    let total = catalog.len();
    let (archive, pending, cutoff) = spawn_blocking(move || {
        let mut archive = Archive::open(&database)?;
        let cutoff = args.since.map(|days| archive.cutoff(days)).transpose()?;
        let pending = archive.stage(catalog, cutoff.as_deref())?;
        Ok::<_, anyhow::Error>((archive, pending, cutoff))
    })
    .await
    .context("joining the catalog transaction")??;
    let downloader = Arc::new(Downloader {
        client,
        yt_dlp,
        output,
        language: language.to_owned(),
        media: args.media,
        cutoff,
    });
    tracing::info!(
        total,
        pending = pending.len(),
        excluded = total - pending.len(),
        "indexed catalog"
    );

    let progress = ProgressBar::new(pending.len() as u64);
    progress.set_style(ProgressStyle::with_template(
        "{elapsed_precise} [{wide_bar:.cyan/blue}] {pos}/{len} videos",
    )?);
    let semaphore = Arc::new(Semaphore::new(concurrency));
    let mut jobs = JoinSet::new();
    let mut pending = pending.into_iter();
    let mut completed = 0;
    let mut failed = 0;
    let mut skipped = 0;

    loop {
        while !shutdown.is_cancelled()
            && let Ok(permit) = semaphore.clone().try_acquire_owned()
            && let Some(mut video) = pending.next()
        {
            let downloader = downloader.clone();
            let shutdown = shutdown.clone();
            jobs.spawn(async move {
                let result = tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => return (permit, video, None),
                    result = downloader.fetch(&mut video) => result,
                };
                let result = match result {
                    Ok(Outcome::Completed(transcript)) => {
                        let output = downloader.output.clone();
                        spawn_blocking(move || exporter::write_video(&output, &transcript))
                            .await
                            .context("joining the transcript writer")
                            .flatten()
                            .map(Outcome::Completed)
                    }
                    Ok(Outcome::Skipped(reason)) => Ok(Outcome::Skipped(reason)),
                    Err(error) => Err(error),
                };
                // Hold the permit until the outcome has been received by the archive writer.
                (permit, video, Some(result))
            });
        }

        let Some(outcome) = jobs.join_next().await else {
            break;
        };
        let (_permit, video, result) = outcome.context("joining a download worker")?;
        match result {
            Some(Ok(Outcome::Completed(path))) => {
                archive.complete(&video, Some(&path))?;
                completed += 1;
            }
            Some(Ok(Outcome::Skipped(reason))) => {
                archive.skip(&video, reason)?;
                skipped += 1;
            }
            Some(Err(error)) => {
                archive.fail(&video)?;
                failed += 1;
                progress.suspend(|| tracing::warn!(video_id = %video.id, "{error:#}"));
            }
            None => continue,
        }
        progress.inc(1);
    }

    progress.finish_and_clear();
    tracing::info!(completed, skipped, failed, "finished sync");
    if failed > 0 {
        bail!("{failed} video(s) failed; rerun sync to retry");
    }
    Ok(())
}

impl Downloader {
    async fn fetch(&self, video: &mut Video) -> Result<Outcome<Transcript>> {
        if video.unavailable {
            return Ok(Outcome::Skipped(SkipReason::Unavailable));
        }
        let caption = self.yt_dlp.resolve(video, &self.language).await?;
        if video.unavailable {
            return Ok(Outcome::Skipped(SkipReason::Unavailable));
        }
        if let Some(cutoff) = self.cutoff.as_deref()
            && video
                .upload_date
                .as_deref()
                .is_none_or(|date| date < cutoff)
        {
            return Ok(Outcome::Skipped(SkipReason::Date));
        }
        let transcript = match caption {
            Some(caption) => Outcome::Completed(self.fetch_caption(video, caption).await?),
            None => Outcome::Skipped(SkipReason::NoCaptions),
        };
        if self.media {
            self.yt_dlp
                .download_media(
                    &video.url,
                    &self.output.join("media"),
                    &exporter::video_file_stem(&video.id),
                )
                .await?;
        }
        Ok(transcript)
    }

    async fn fetch_caption(&self, video: &Video, mut caption: Caption) -> Result<Transcript> {
        let direct = if let Some(data) = caption.data.take() {
            Some(Ok(data))
        } else if caption.url.is_some() {
            Some(self.fetch_direct(&caption).await)
        } else {
            None
        };
        if let Some(result) = direct {
            match result {
                Ok(data) => {
                    if let Some(transcript) = parse_caption(video, data).await? {
                        return Ok(transcript);
                    }
                    tracing::debug!(video_id = %video.id, "direct subtitle contained no caption cues");
                }
                Err(error) => {
                    tracing::debug!(video_id = %video.id, "trying yt-dlp after a direct subtitle error: {error:#}");
                }
            }
        }
        let data = self.yt_dlp.download_caption(&video.url, &caption).await?;
        parse_caption(video, data)
            .await?
            .context("downloaded subtitle contained no caption cues")
    }

    async fn fetch_direct(&self, caption: &Caption) -> Result<String> {
        let url = caption.url.as_deref().context("subtitle has no URL")?;
        let mut result = self.fetch_once(url, caption).await;
        for delay in [250, 500, 1_000] {
            if !result.as_ref().is_err_and(retryable) {
                break;
            }
            sleep(Duration::from_millis(delay)).await;
            result = self.fetch_once(url, caption).await;
        }
        result.context("fetching the direct subtitle")
    }

    async fn fetch_once(&self, url: &str, caption: &Caption) -> Result<String> {
        const MAX_CAPTION_BYTES: usize = 64 * 1024 * 1024;
        let mut request = self.client.get(url);
        for (name, value) in &caption.headers {
            if !name.eq_ignore_ascii_case(ACCEPT_ENCODING.as_str()) {
                request = request.header(name, value);
            }
        }
        let mut response = request
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(reqwest::Error::without_url)?;
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)?
        {
            ensure!(
                body.len() + chunk.len() <= MAX_CAPTION_BYTES,
                "direct subtitle exceeds 64 MiB"
            );
            body.extend_from_slice(&chunk);
        }
        String::from_utf8(body).context("subtitle is not UTF-8")
    }
}

fn retryable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<reqwest::Error>().is_some_and(|error| {
        error.is_timeout()
            || error.is_connect()
            || error.is_body()
            || error.status().is_some_and(|status| {
                status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
            })
    })
}

async fn parse_caption(video: &Video, captions: String) -> Result<Option<Transcript>> {
    let id = video.id.clone();
    let title = video.title.clone().unwrap_or_else(|| id.clone());
    spawn_blocking(move || {
        let transcript = Transcript::from_captions(id, title, &captions);
        (!transcript.segments.is_empty()).then_some(transcript)
    })
    .await
    .context("joining the subtitle parser")
}
