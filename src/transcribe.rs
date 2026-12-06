use std::{
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::{Context, Result, ensure};
use tokio::process::Command;

use crate::ingest::subtitle_paths;

pub(crate) struct Transcriber {
    executable: String,
    arguments: Vec<String>,
}

impl Transcriber {
    pub fn parse(template: &str) -> Result<Self> {
        let mut words = shlex::split(template)
            .context("invalid quoting in --transcribe-cmd")?
            .into_iter();
        let executable = words.next().context("--transcribe-cmd is empty")?;
        let arguments: Vec<_> = words.collect();
        ensure!(
            arguments.iter().any(|arg| arg.contains("{input}")),
            "--transcribe-cmd must include an {input} placeholder",
            input = "{input}"
        );
        Ok(Self {
            executable,
            arguments,
        })
    }

    pub async fn captions(&self, media: &Path) -> Result<Vec<PathBuf>> {
        let media = std::path::absolute(media)?;
        ensure!(
            media.is_file(),
            "media file does not exist at {}",
            media.display()
        );
        let paths = subtitle_paths(&media)?;
        if !paths.is_empty() {
            return Ok(paths);
        }
        let base = media.with_extension("");
        let input = media.to_str().context("media filename must be UTF-8")?;
        let output = base.to_str().context("media filename must be UTF-8")?;
        let status = Command::new(&self.executable)
            .args(
                self.arguments
                    .iter()
                    .map(|arg| arg.replace("{output}", output).replace("{input}", input)),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .status()
            .await
            .with_context(|| format!("starting transcriber {}", self.executable))?;
        ensure!(status.success(), "transcriber exited with {status}");
        let paths = subtitle_paths(&media)?;
        ensure!(
            !paths.is_empty(),
            "transcriber wrote no VTT or SRT next to {}",
            media.display()
        );
        Ok(paths)
    }
}
