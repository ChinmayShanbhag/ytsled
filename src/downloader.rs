use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result, bail, ensure};
use indicatif::{ProgressBar, ProgressStyle};
use tokio::{
    sync::Semaphore,
    task::{JoinSet, spawn_blocking},
};
use tokio_util::sync::CancellationToken;
use ytsled::transcripts::{Transcript, normalize_language};

use crate::{
    cli::SyncArgs,
    db::{self, Archive, SkipReason, Video},
    exporter,
    ingest::caption_language,
    metadata::Metadata,
    nfo,
    transcribe::Transcriber,
    ytdlp::YtDlp,
};

struct Downloader {
    yt_dlp: YtDlp,
    output: PathBuf,
    language: String,
    media: bool,
    nfo: bool,
    cutoff: Option<String>,
    transcriber: Option<Transcriber>,
}

#[derive(Default)]
struct Downloaded {
    metadata: Metadata,
    transcripts: Vec<Transcript>,
    subtitle_paths: Vec<PathBuf>,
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
    let yt_dlp = YtDlp::new(args.yt_dlp, args.ytdlp_args.as_deref())?;
    let transcriber = args
        .transcribe_cmd
        .as_deref()
        .map(Transcriber::parse)
        .transpose()?;
    let retry_no_captions = transcriber.is_some();
    let catalog = tokio::select! {
        biased;
        _ = shutdown.cancelled() => return Ok(()),
        catalog = yt_dlp.catalog(&args.url, args.max_videos.map(std::num::NonZeroUsize::get)) => catalog?,
    };
    let total = catalog.len();
    let (archive, pending, cutoff) = spawn_blocking(move || {
        let mut archive = Archive::open(&database)?;
        let cutoff = args.since.map(|days| archive.cutoff(days)).transpose()?;
        let pending = archive.stage(
            catalog,
            cutoff.as_deref(),
            Some(&args.url),
            retry_no_captions,
        )?;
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
        transcriber,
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
        let (metadata, caption) = self
            .yt_dlp
            .resolve(video, &self.language, self.transcriber.is_some())
            .await?;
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
        let needs_transcription = caption.is_none() && self.transcriber.is_some();
        let media = if self.media || needs_transcription {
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
        let mut captions = Vec::new();
        let mut subtitle_paths = Vec::new();
        if let Some(mut caption) = caption {
            let data = match caption.data.take() {
                Some(data) => data,
                None => self.yt_dlp.download_caption(&video.url, &caption).await?,
            };
            captions.push((normalize_language(&caption.language), data));
        } else if let (Some(transcriber), Some(media)) = (&self.transcriber, &media) {
            subtitle_paths = transcriber.captions(media).await?;
            for path in &subtitle_paths {
                let data = tokio::fs::read_to_string(path)
                    .await
                    .with_context(|| format!("reading transcribed subtitle {}", path.display()))?;
                captions.push((caption_language(path, media), data));
            }
        }
        let id = video.id.clone();
        let title = video.title.clone().unwrap_or_else(|| id.clone());
        let chapters = metadata.chapters();
        let transcripts = spawn_blocking(move || {
            captions
                .into_iter()
                .map(|(language, data)| {
                    let mut transcript =
                        Transcript::from_captions(id.clone(), title.clone(), &data);
                    ensure!(
                        !transcript.segments.is_empty(),
                        "subtitle track {language} contained no caption cues"
                    );
                    transcript.language = language;
                    transcript.align_chapters(&chapters);
                    Ok(transcript)
                })
                .collect::<Result<Vec<_>>>()
        })
        .await
        .context("joining the subtitle parser")??;
        let skipped = transcripts.is_empty().then_some(SkipReason::NoCaptions);
        Ok(Downloaded {
            metadata,
            transcripts,
            subtitle_paths,
            media,
            skipped,
        })
    }

    fn commit(&self, archive: &Archive, video: &Video, downloaded: Downloaded) -> Result<bool> {
        let outputs = downloaded
            .transcripts
            .iter()
            .enumerate()
            .map(|(index, transcript)| exporter::write_video(&self.output, transcript, index != 0))
            .collect::<Result<Vec<_>>>()?;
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
        for transcript in &downloaded.transcripts {
            db::index_transcript(&transaction, transcript, video.channel_id.as_deref())?;
        }
        for path in outputs
            .iter()
            .chain(&downloaded.subtitle_paths)
            .chain(downloaded.media.iter())
            .chain(nfo_path.iter())
        {
            db::record_file(&transaction, &video.id, path)?;
        }
        if let Some(reason) = downloaded.skipped {
            archive.skip(video, reason)?;
        } else {
            archive.complete(video, outputs.first().map(PathBuf::as_path))?;
        }
        transaction.commit()?;
        Ok(downloaded.skipped.is_some())
    }
}
