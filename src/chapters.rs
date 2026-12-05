use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

static DESCRIPTION_CHAPTER: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?m)^[ \t]*(?:[-*][ \t]+)?\[?((?:[0-9]+:)?[0-9]{1,2}:[0-9]{2})\]?[ \t]+(?:[-–—|][ \t]*)?([^\r\n]+)").ok()
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chapter {
    pub start_time: f64,
    #[serde(default)]
    pub end_time: Option<f64>,
    pub title: String,
}

pub fn parse_description(description: &str) -> Vec<Chapter> {
    let chapters = DESCRIPTION_CHAPTER
        .iter()
        .flat_map(|pattern| pattern.captures_iter(description))
        .filter_map(|capture| {
            let parts = capture[1]
                .split(':')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            let seconds = match parts.as_slice() {
                [minutes, seconds] if *seconds < 60 => {
                    u64::from(*minutes) * 60 + u64::from(*seconds)
                }
                [hours, minutes, seconds] if *minutes < 60 && *seconds < 60 => {
                    u64::from(*hours) * 3600 + u64::from(*minutes) * 60 + u64::from(*seconds)
                }
                _ => return None,
            };
            Some(Chapter {
                start_time: seconds as f64,
                end_time: None,
                title: capture[2].trim().to_owned(),
            })
        })
        .collect();
    normalize(chapters)
}

pub fn normalize(mut chapters: Vec<Chapter>) -> Vec<Chapter> {
    chapters.retain(|chapter| {
        chapter.start_time.is_finite()
            && chapter.start_time >= 0.0
            && !chapter.title.trim().is_empty()
    });
    chapters.sort_by(|a, b| a.start_time.total_cmp(&b.start_time));
    chapters.dedup_by(|a, b| a.start_time == b.start_time);
    for index in 0..chapters.len() {
        let next = chapters.get(index + 1).map(|chapter| chapter.start_time);
        let chapter = &mut chapters[index];
        chapter.end_time = match chapter
            .end_time
            .filter(|end| end.is_finite() && *end > chapter.start_time)
        {
            Some(end) => Some(next.map_or(end, |next| end.min(next))),
            None => next,
        };
    }
    chapters
}

pub fn title_at(chapters: &[Chapter], seconds: f64) -> Option<&str> {
    let index = chapters.partition_point(|chapter| chapter.start_time <= seconds);
    let chapter = chapters.get(index.checked_sub(1)?)?;
    chapter
        .end_time
        .is_none_or(|end| seconds < end)
        .then_some(chapter.title.as_str())
}
