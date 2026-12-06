use std::{
    fs::File,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use ytsled::chapters::{self, Chapter};
use ytsled::transcripts::subtitle_name;

use crate::{db::Video, ytdlp::valid_upload_date};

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
    pub extractor: Option<String>,
    #[serde(skip_serializing)]
    pub extractor_key: Option<String>,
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

    pub fn video(&self, id: String, title: Option<String>) -> Video {
        Video {
            id,
            title: self.title.clone().or(title),
            channel_id: self.channel_id.clone(),
            upload_date: self
                .upload_date
                .clone()
                .filter(|date| valid_upload_date(date)),
            duration: self.duration.map(|seconds| seconds.round() as i64),
            url: self.webpage_url.clone().unwrap_or_default(),
            unavailable: false,
        }
    }
}

pub(crate) fn subtitle_sidecar(path: &Path) -> Result<(Metadata, Option<PathBuf>)> {
    let direct = path.with_extension("info.json");
    let name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    let (stem, _) = subtitle_name(name);
    let bare = (name != stem).then(|| path.with_file_name(format!("{stem}.info.json")));
    let media_name = Path::new(stem);
    let media_sidecar = crate::library::is_media(media_name)
        .then(|| path.with_file_name(media_name.with_extension("info.json")));
    for candidate in [Some(direct), bare, media_sidecar].into_iter().flatten() {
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
