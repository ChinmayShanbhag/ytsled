use std::{collections::BTreeMap, io::Write, path::Path};

use anyhow::Result;
use clap::ValueEnum;

use crate::{
    exporter::{video_file_stem, write_atomic},
    library::Entry,
    nfo::iso_date,
    search::timestamp,
};

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum WikiFormat {
    Obsidian,
    Html,
}

pub(crate) fn export(entries: &[Entry], output: &Path, format: WikiFormat) -> Result<()> {
    match format {
        WikiFormat::Obsidian => obsidian(entries, output),
        WikiFormat::Html => {
            write_atomic(&output.join("index.html"), |writer| html(entries, writer))
        }
    }
}

fn obsidian(entries: &[Entry], output: &Path) -> Result<()> {
    let mut channels = BTreeMap::<&str, Vec<&Entry>>::new();
    for tracks in entries.chunk_by(|a, b| a.id == b.id) {
        let entry = &tracks[0];
        let channel = entry.channel.as_deref().unwrap_or("Unknown");
        channels.entry(channel).or_default().push(entry);
        let path = output.join(format!("{}.md", video_file_stem(&entry.id)));
        write_atomic(&path, |writer| {
            let tags = entry.metadata.tags.as_deref().unwrap_or_default();
            let date = entry.date.as_deref().and_then(iso_date);
            writeln!(writer, "---")?;
            writeln!(writer, "video_id: {}", serde_json::to_string(&entry.id)?)?;
            writeln!(writer, "channel: {}", serde_json::to_string(channel)?)?;
            writeln!(writer, "date: {}", serde_json::to_string(&date)?)?;
            writeln!(
                writer,
                "duration: {}",
                serde_json::to_string(&entry.duration)?
            )?;
            writeln!(writer, "tags: {}\n---\n", serde_json::to_string(tags)?)?;
            writeln!(writer, "# {}\n", md(&entry.title))?;
            writeln!(
                writer,
                "[[{}|{}]]\n",
                channel_key(channel),
                md(channel).replace('|', "&#124;")
            )?;
            for track in tracks {
                if tracks.len() > 1
                    && let Some(transcript) = &track.transcript
                {
                    writeln!(writer, "**Language:** {}\n", md(&transcript.language))?;
                }
                markdown_transcript(writer, track)?;
            }
            Ok(())
        })?;
    }
    for (channel, entries) in channels {
        write_atomic(
            &output.join(format!("{}.md", channel_key(channel))),
            |writer| {
                writeln!(writer, "# {}\n", md(channel))?;
                for entry in entries {
                    writeln!(
                        writer,
                        "- [[{}|{}]]",
                        video_file_stem(&entry.id),
                        md(&entry.title).replace('|', "&#124;")
                    )?;
                }
                Ok(())
            },
        )?;
    }
    Ok(())
}

fn channel_key(channel: &str) -> String {
    format!("channel-{}", video_file_stem(channel))
}

pub(crate) fn md(text: &str) -> String {
    html_escape::encode_text(text)
        .replace(['\r', '\n'], " ")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

pub(crate) fn markdown_transcript(writer: &mut dyn Write, entry: &Entry) -> Result<()> {
    if let Some(transcript) = &entry.transcript {
        let mut last = None;
        for segment in &transcript.segments {
            let chapter = segment.chapter_title.as_deref().unwrap_or("Transcript");
            if Some(chapter) != last {
                writeln!(writer, "## {}\n", md(chapter))?;
                last = Some(chapter);
            }
            let time = timestamp(segment.start);
            let label = time.strip_prefix("00:").unwrap_or(&time);
            let link = entry.link(segment.start);
            if link.is_empty() {
                writeln!(writer, "{label} {}\n", md(&segment.text))?;
            } else {
                writeln!(writer, "[{label}]({link}) {}\n", md(&segment.text))?;
            }
        }
    }
    Ok(())
}

fn html(entries: &[Entry], writer: &mut dyn Write) -> Result<()> {
    writer.write_all(br#"<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width">
<title>ytsled archive</title>
<style>
body { font: 1rem system-ui; max-width: 55rem; margin: 2rem auto; padding: 0 1rem; line-height: 1.6; color-scheme: light dark; }
input { width: min(100%, 32rem); font: inherit; padding: .5rem; box-sizing: border-box; }
details { border-bottom: 1px solid #8886; padding: .75rem 0; }
summary { cursor: pointer; font-weight: 600; }
</style>
<main><h1>Video archive</h1><label for="query">Search titles and transcripts</label>
<br><input type="search" id="query" autocomplete="off">
<p id="count" aria-live="polite"></p><section id="archive">
"#)?;
    for tracks in entries.chunk_by(|a, b| a.id == b.id) {
        let entry = &tracks[0];
        writeln!(
            writer,
            "<details><summary>{}</summary>",
            html_escape::encode_text(&entry.title)
        )?;
        if let Some(channel) = &entry.channel {
            writeln!(writer, "<p>{}</p>", html_escape::encode_text(channel))?;
        }
        for track in tracks {
            if let Some(transcript) = &track.transcript {
                writeln!(
                    writer,
                    "<p>Language: {}</p>",
                    html_escape::encode_text(&transcript.language)
                )?;
                let mut last = None;
                for segment in &transcript.segments {
                    let chapter = segment.chapter_title.as_deref().unwrap_or("Transcript");
                    if Some(chapter) != last {
                        writeln!(writer, "<h2>{}</h2>", html_escape::encode_text(chapter))?;
                        last = Some(chapter);
                    }
                    let link = track.link(segment.start);
                    let time = timestamp(segment.start);
                    let text = html_escape::encode_text(&segment.text);
                    if link.is_empty() {
                        writeln!(writer, "<p>{time} {text}</p>")?;
                    } else {
                        writeln!(
                            writer,
                            "<p><a href=\"{}\">{time}</a> {text}</p>",
                            html_escape::encode_double_quoted_attribute(&link)
                        )?;
                    }
                }
            }
        }
        writeln!(writer, "</details>")?;
    }
    writer.write_all(br##"</section></main>
<script>
const query = document.getElementById("query");
const count = document.getElementById("count");
const entries = Array.from(document.querySelectorAll("#archive details"), el => [el, el.textContent.toLowerCase()]);
function filter() {
  const words = query.value.toLowerCase().trim().split(/\s+/);
  let matches = 0;
  for (const [entry, text] of entries) {
    entry.hidden = !words.every(word => text.includes(word));
    if (!entry.hidden) matches++;
  }
  count.textContent = matches + (matches === 1 ? " video" : " videos");
}
query.addEventListener("input", filter);
filter();
</script></html>
"##)?;
    Ok(())
}
