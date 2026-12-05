use std::{
    fs::File,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use ytsled::chapters::{self, Chapter};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Metadata {
    pub id: Option<String>,
    pub title: Option<String>,
    pub channel_id: Option<String>,
    pub channel: Option<String>,
    pub uploader: Option<String>,
    pub upload_date: Option<String>,
    pub duration: Option<f64>,
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    pub chapters: Option<Vec<Chapter>>,
    pub webpage_url: Option<String>,
}

impl Metadata {
    pub fn read(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        serde_json::from_reader(std::io::BufReader::new(file))
            .with_context(|| format!("parsing {}", path.display()))
    }

    pub fn channel_name(&self) -> Option<&str> {
        self.channel
            .as_deref()
            .or(self.uploader.as_deref())
            .or(self.channel_id.as_deref())
    }

    pub fn chapters(&self) -> Vec<Chapter> {
        let native = chapters::normalize(self.chapters.clone().unwrap_or_default());
        if native.is_empty() {
            chapters::parse_description(self.description.as_deref().unwrap_or_default())
        } else {
            native
        }
    }
}

pub(crate) fn subtitle_sidecar(path: &Path) -> Result<(Metadata, Option<PathBuf>)> {
    let direct = path.with_extension("info.json");
    let bare = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.rsplit_once('.'))
        .map(|(stem, _)| path.with_file_name(format!("{stem}.info.json")));
    for candidate in [Some(direct), bare].into_iter().flatten() {
        match candidate.metadata() {
            Ok(_) => return Ok((Metadata::read(&candidate)?, Some(candidate))),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", candidate.display()));
            }
        }
    }
    Ok((Metadata::default(), None))
}
