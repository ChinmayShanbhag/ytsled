use std::{
    collections::HashSet,
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

use anyhow::{Result, bail, ensure};
use clap::Args as ClapArgs;
use ytsled::transcripts::normalize_language;

use crate::{
    db::Archive,
    exporter::write_atomic,
    library::{self, Entry},
    search,
    wiki::md,
};

#[derive(ClapArgs)]
pub(crate) struct Args {
    #[arg(long)]
    query: Option<String>,
    #[arg(long)]
    channel: Option<String>,
    #[arg(long)]
    lang: Option<String>,
    #[arg(long, default_value = "32000")]
    max_tokens: NonZeroUsize,
    #[arg(long)]
    output: PathBuf,
}

pub(crate) fn run(database: &Path, args: Args) -> Result<()> {
    let xml = match args.output.extension().and_then(|ext| ext.to_str()) {
        Some("md") => false,
        Some("xml") => true,
        _ => bail!("pack --output must end in .md or .xml"),
    };
    let query = args.query.as_deref().map(search::expression);
    ensure!(query.as_deref() != Some(""), "pack query is empty");
    let language = args.lang.as_deref().map(normalize_language);
    let prefix = if xml {
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<archive>\n"
    } else {
        "# ytsled archive\n\n"
    };
    let suffix = if xml { "</archive>\n" } else { "" };
    let budget = args.max_tokens.get();
    ensure!(
        estimate(prefix.len() + suffix.len()) <= budget,
        "token budget is too small for the file header"
    );
    let connection = Archive::read(database)?;
    let entries = library::tracks(
        &connection,
        query.as_deref(),
        args.channel.as_deref(),
        language.as_deref(),
        false,
    )?;
    drop(connection);
    if let Ok(existing) = args.output.canonicalize() {
        ensure!(
            database.canonicalize()? != existing,
            "pack output would overwrite the archive database"
        );
    }
    let mut bytes = prefix.len() + suffix.len();
    let mut videos = HashSet::new();
    write_atomic(&args.output, |writer| {
        writer.write_all(prefix.as_bytes())?;
        for entry in &entries {
            let Some(transcript) = &entry.transcript else {
                continue;
            };
            let header = track_header(entry, &transcript.language, xml);
            let footer = if xml { "  </video>\n" } else { "" };
            let overhead = header.len() + footer.len();
            let mut written = false;
            let mut last = None;
            for segment in &transcript.segments {
                let chapter = segment.chapter_title.as_deref().unwrap_or("Transcript");
                let link = entry.link(segment.start);
                let time = search::timestamp(segment.start);
                let cue = if xml {
                    format!(
                        "    <segment start=\"{}\" end=\"{}\" timestamp=\"{time}\" chapter=\"{}\" url=\"{}\">{}</segment>\n",
                        segment.start,
                        segment.end,
                        escape(chapter),
                        escape(&link),
                        escape(&segment.text)
                    )
                } else {
                    let heading = if last != Some(chapter) {
                        format!("### {}\n\n", md(chapter))
                    } else {
                        String::new()
                    };
                    let timestamp = if link.is_empty() {
                        time
                    } else {
                        format!("[{time}]({link})")
                    };
                    format!("{heading}{timestamp} {}\n\n", md(&segment.text))
                };
                if estimate(bytes + cue.len() + if written { 0 } else { overhead }) > budget {
                    break;
                }
                if !written {
                    writer.write_all(header.as_bytes())?;
                    bytes += overhead;
                    videos.insert(entry.id.as_str());
                    written = true;
                }
                writer.write_all(cue.as_bytes())?;
                bytes += cue.len();
                last = Some(chapter);
            }
            if written {
                writer.write_all(footer.as_bytes())?;
            }
        }
        writer.write_all(suffix.as_bytes())?;
        Ok(())
    })?;
    println!(
        "Packed {} video(s), approximately {} tokens, into {}",
        videos.len(),
        estimate(bytes),
        args.output.display()
    );
    Ok(())
}

fn estimate(bytes: usize) -> usize {
    bytes.div_ceil(4)
}

fn track_header(entry: &Entry, language: &str, xml: bool) -> String {
    let channel = entry.channel.as_deref().unwrap_or("Unknown");
    let date = entry.date.as_deref().unwrap_or_default();
    let duration = entry
        .duration
        .map(|value| value.to_string())
        .unwrap_or_default();
    let tags = entry
        .metadata
        .tags
        .as_deref()
        .unwrap_or_default()
        .join(", ");
    if xml {
        format!(
            "  <video id=\"{}\" lang=\"{}\" channel=\"{}\" date=\"{}\" duration=\"{}\">\n    <title>{}</title>\n    <tags>{}</tags>\n",
            escape(&entry.id),
            escape(language),
            escape(channel),
            escape(date),
            duration,
            escape(&entry.title),
            escape(&tags)
        )
    } else {
        format!(
            "## {}\n\nID: {} | Channel: {} | Language: {} | Date: {} | Duration (s): {} | Tags: {}\n\n",
            md(&entry.title),
            md(&entry.id),
            md(channel),
            md(language),
            md(date),
            duration,
            md(&tags)
        )
    }
}

fn escape(value: &str) -> String {
    let valid: String = value.chars().filter(|ch| matches!(ch, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')).collect();
    quick_xml::escape::escape(&valid).into_owned()
}
