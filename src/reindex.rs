use std::path::Path;

use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use tokio_util::sync::CancellationToken;
use walkdir::WalkDir;

use crate::{
    db::{self, Archive},
    exporter::{self, Document, filename_metadata},
    metadata::Metadata,
};

enum Record {
    Subtitle(Document),
    Metadata(Metadata, String),
}

pub(crate) fn run(database: &Path, directory: &Path, shutdown: &CancellationToken) -> Result<()> {
    ensure!(
        directory.is_dir(),
        "{} is not a directory",
        directory.display()
    );
    let mut paths = Vec::new();
    for entry in WalkDir::new(directory).min_depth(1) {
        if shutdown.is_cancelled() {
            return Ok(());
        }
        let entry = entry.with_context(|| format!("walking {}", directory.display()))?;
        if entry.file_type().is_file()
            && (exporter::is_subtitle(entry.path())
                || entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.ends_with(".info.json")))
        {
            paths.push(entry.into_path());
        }
    }
    paths.sort_unstable();
    let archive = Archive::open(database)?;
    let mut indexed = 0;
    let mut skipped = 0;
    for batch in paths.chunks(128) {
        if shutdown.is_cancelled() {
            break;
        }
        let records: Vec<_> = batch.par_iter().map(|path| read(path)).collect();
        let transaction = archive.connection.unchecked_transaction()?;
        for (path, record) in batch.iter().zip(records) {
            match record {
                Ok(Record::Subtitle(document)) => document.index(&archive, path)?,
                Ok(Record::Metadata(metadata, id)) => {
                    let video = metadata.video(id, None);
                    archive.record_download(&video, None)?;
                    db::save_metadata(&transaction, &video.id, &metadata)?;
                    db::record_file(&transaction, &video.id, path)?;
                }
                Err(error) => {
                    skipped += 1;
                    tracing::warn!(path = %path.display(), "{error:#}");
                    continue;
                }
            }
            indexed += 1;
        }
        transaction.commit()?;
    }
    tracing::info!(indexed, skipped, "reindexed local archive files");
    Ok(())
}

fn read(path: &Path) -> Result<Record> {
    if exporter::is_subtitle(path) {
        return Ok(Record::Subtitle(exporter::read_document(path, None)?));
    }
    let metadata = Metadata::read(path)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".info.json"))
        .context("invalid metadata filename")?;
    let id = metadata
        .id
        .as_deref()
        .filter(|id| !id.is_empty())
        .or_else(|| filename_metadata(name).map(|(id, _)| id))
        .unwrap_or(name)
        .to_owned();
    Ok(Record::Metadata(metadata, id))
}
