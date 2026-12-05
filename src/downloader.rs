use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result, bail, ensure};
use indicatif::{ProgressBar, ProgressStyle};
use tokio::{
    sync::Semaphore,
    task::{JoinSet, spawn_blocking},
};
use tokio_util::sync::CancellationToken;
use ytsled::transcripts::Transcript;

use crate::{
    cli::SyncArgs,
    db::{self, Archive, SkipReason, Video},
    exporter,
    metadata::Metadata,
    nfo,
    ytdlp::YtDlp,
};

struct Downloader {
    yt_dlp: YtDlp,
    output: PathBuf,
    language: String,
    media: bool,
    nfo: bool,
    cutoff: Option<String>,
}

#[derive(Default)]
struct Downloaded {
    metadata: Metadata,
    transcript: Option<Transcript>,
    media: Option<PathBuf>,
    skipped: Option<SkipReason>,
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
        let pending = archive.stage(catalog, cutoff.as_deref(), Some(&args.url))?;
        Ok::<_, anyhow::Error>((archive, pending, cutoff))
    })
    .await
    .context("joining the catalog transaction")??;
    let downloader = Arc::new(Downloader {
        yt_dlp,
        output,
        language: language.to_owned(),
        media: args.media,
        nfo: args.nfo,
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
                // Hold the permit until the archive writer receives the outcome.
                (permit, video, Some(result))
            });
        }

        let Some(outcome) = jobs.join_next().await else {
            break;
        };
        let (_permit, video, result) = outcome.context("joining a download worker")?;
        let Some(result) = result else { continue };
        match result.and_then(|downloaded| downloader.commit(&archive, &video, downloaded)) {
            Ok(true) => skipped += 1,
            Ok(false) => completed += 1,
            Err(error) => {
                archive.fail(&video)?;
                failed += 1;
                progress.suspend(|| tracing::warn!(video_id = %video.id, "{error:#}"));
            }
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
    async fn fetch(&self, video: &mut Video) -> Result<Downloaded> {
        if video.unavailable {
            return Ok(Downloaded {
                skipped: Some(SkipReason::Unavailable),
                ..Downloaded::default()
            });
        }
        let (metadata, caption) = self.yt_dlp.resolve(video, &self.language).await?;
        let skipped = if video.unavailable {
            Some(SkipReason::Unavailable)
        } else if self.cutoff.as_deref().is_some_and(|cutoff| {
            video
                .upload_date
                .as_deref()
                .is_none_or(|date| date < cutoff)
        }) {
            Some(SkipReason::Date)
        } else {
            None
        };
        if skipped.is_some() {
            return Ok(Downloaded {
                metadata,
                skipped,
                ..Downloaded::default()
            });
        }
        let transcript = if let Some(mut caption) = caption {
            let data = match caption.data.take() {
                Some(data) => data,
                None => self.yt_dlp.download_caption(&video.url, &caption).await?,
            };
            let id = video.id.clone();
            let title = video.title.clone().unwrap_or_else(|| id.clone());
            let chapters = metadata.chapters();
            Some(
                spawn_blocking(move || {
                    let mut transcript = Transcript::from_captions(id, title, &data);
                    ensure!(
                        !transcript.segments.is_empty(),
                        "downloaded subtitle contained no caption cues"
                    );
                    transcript.align_chapters(&chapters);
                    Ok::<_, anyhow::Error>(transcript)
                })
                .await
                .context("joining the subtitle parser")??,
            )
        } else {
            None
        };
        let media = if self.media {
            Some(
                self.yt_dlp
                    .download_media(
                        &video.url,
                        &self.output.join("media"),
                        &exporter::video_file_stem(&video.id),
                    )
                    .await?,
            )
        } else {
            None
        };
        let skipped = transcript.is_none().then_some(SkipReason::NoCaptions);
        Ok(Downloaded {
            metadata,
            transcript,
            media,
            skipped,
        })
    }

    fn commit(&self, archive: &Archive, video: &Video, downloaded: Downloaded) -> Result<bool> {
        let output = downloaded
            .transcript
            .as_ref()
            .map(|transcript| exporter::write_video(&self.output, transcript))
            .transpose()?;
        let nfo_path = if self.nfo
            && !matches!(
                downloaded.skipped,
                Some(SkipReason::Unavailable | SkipReason::Date)
            ) {
            let path = downloaded.media.as_ref().map_or_else(
                || {
                    self.output
                        .join(format!("{}.nfo", exporter::video_file_stem(&video.id)))
                },
                |media| media.with_extension("nfo"),
            );
            nfo::write(
                &path,
                &downloaded.metadata,
                video.title.as_deref().unwrap_or(&video.id),
            )?;
            Some(path)
        } else {
            None
        };
        let transaction = archive.connection.unchecked_transaction()?;
        db::save_metadata(&transaction, &video.id, &downloaded.metadata)?;
        if let Some(transcript) = &downloaded.transcript {
            db::index_transcript(&transaction, transcript, video.channel_id.as_deref())?;
        }
        for path in [&output, &downloaded.media, &nfo_path]
            .into_iter()
            .flatten()
        {
            db::record_file(&transaction, &video.id, path)?;
        }
        if let Some(reason) = downloaded.skipped {
            archive.skip(video, reason)?;
        } else {
            archive.complete(video, output.as_deref())?;
        }
        transaction.commit()?;
        Ok(downloaded.skipped.is_some())
    }
}
