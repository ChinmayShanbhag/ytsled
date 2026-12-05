use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use quick_xml::{
    Writer,
    events::{BytesDecl, BytesStart, BytesText, Event},
};
use rayon::prelude::*;
use walkdir::WalkDir;

use crate::{exporter::write_atomic, metadata::Metadata};

pub(crate) fn export_directory(directory: &Path) -> Result<usize> {
    ensure!(
        directory.is_dir(),
        "{} is not a directory",
        directory.display()
    );
    let mut inputs = Vec::new();
    for entry in WalkDir::new(directory) {
        let entry = entry?;
        if entry.file_type().is_file()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".info.json"))
        {
            inputs.push(entry.into_path());
        }
    }
    inputs.par_iter().try_for_each(|input| {
        let output = sibling(input)?;
        let metadata = Metadata::read(input)?;
        let fallback = input
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("Untitled video");
        write(&output, &metadata, fallback)
    })?;
    Ok(inputs.len())
}

fn sibling(input: &Path) -> Result<PathBuf> {
    let name = input
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".info.json"))
        .context("invalid .info.json filename")?;
    Ok(input.with_file_name(format!("{name}.nfo")))
}

pub(crate) fn write(path: &Path, metadata: &Metadata, title: &str) -> Result<()> {
    write_atomic(path, |output| {
        let mut writer = Writer::new_with_indent(output, b' ', 2);
        writer.write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))?;
        writer.write_event(Event::Start(BytesStart::new("movie")))?;
        let date = metadata.upload_date.as_deref().and_then(iso_date);
        field(
            &mut writer,
            "title",
            metadata.title.as_deref().or(Some(title)),
        )?;
        field(&mut writer, "plot", metadata.description.as_deref())?;
        field(&mut writer, "studio", metadata.channel_name())?;
        field(&mut writer, "aired", date.as_deref())?;
        field(&mut writer, "premiered", date.as_deref())?;
        for tag in metadata.tags.iter().flatten() {
            field(&mut writer, "tag", Some(tag))?;
        }
        let chapters = metadata.chapters();
        if !chapters.is_empty() {
            writer.write_event(Event::Start(BytesStart::new("chapters")))?;
            for chapter in chapters {
                writer.write_event(Event::Start(BytesStart::new("chapter")))?;
                field(&mut writer, "title", Some(&chapter.title))?;
                field(&mut writer, "start", Some(&chapter.start_time.to_string()))?;
                if let Some(end) = chapter.end_time {
                    field(&mut writer, "end", Some(&end.to_string()))?;
                }
                writer.write_event(Event::End(BytesStart::new("chapter").to_end()))?;
            }
            writer.write_event(Event::End(BytesStart::new("chapters").to_end()))?;
        }
        writer.write_event(Event::End(BytesStart::new("movie").to_end()))?;
        Ok(())
    })
}

fn field(
    writer: &mut Writer<&mut dyn std::io::Write>,
    name: &str,
    text: Option<&str>,
) -> Result<()> {
    if let Some(text) = text {
        let xml_text: String = text.chars().filter(|&character| {
            matches!(character, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
        }).collect();
        writer
            .create_element(name)
            .write_text_content(BytesText::new(&xml_text))?;
    }
    Ok(())
}

pub(crate) fn iso_date(date: &str) -> Option<String> {
    crate::ytdlp::valid_upload_date(date)
        .then(|| format!("{}-{}-{}", &date[..4], &date[4..6], &date[6..]))
}
