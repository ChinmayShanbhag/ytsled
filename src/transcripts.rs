use std::num::NonZeroUsize;

use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
    #[serde(default)]
    pub chapter_title: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Transcript {
    pub video_id: String,
    pub title: String,
    #[serde(default = "undefined_language")]
    pub language: String,
    pub text: String,
    pub segments: Vec<Segment>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Chunk {
    pub video_id: String,
    pub title: String,
    #[serde(default = "undefined_language")]
    pub language: String,
    pub chunk_index: usize,
    pub start: f64,
    pub end: f64,
    pub text: String,
    #[serde(default)]
    pub chapter_title: Option<String>,
}

#[derive(Clone, Copy)]
pub struct Chunking {
    words: usize,
    overlap: usize,
}

struct TimedWord {
    start: f64,
    end: f64,
    text: String,
}

impl Chunking {
    pub fn new(words: NonZeroUsize, overlap: usize) -> Option<Self> {
        (overlap < words.get()).then_some(Self {
            words: words.get(),
            overlap,
        })
    }

    pub fn split(self, video_id: &str, title: &str, captions: &str) -> Vec<Chunk> {
        let mut words = Vec::new();
        parse_captions(captions, Some(&mut words));
        self.windows(video_id, title, &words)
    }

    pub fn split_transcript(self, transcript: &Transcript) -> Vec<Chunk> {
        let mut words = Vec::new();
        for segment in &transcript.segments {
            let cue_words = segment.text.split_whitespace().collect::<Vec<_>>();
            extend_timed_words(&mut words, segment, &cue_words, 0, &[]);
        }
        let mut chunks = self.windows(&transcript.video_id, &transcript.title, &words);
        for chunk in &mut chunks {
            chunk.language.clone_from(&transcript.language);
            chunk.chapter_title = transcript
                .segments
                .iter()
                .rfind(|segment| segment.start <= chunk.start && segment.end >= chunk.start)
                .and_then(|segment| segment.chapter_title.clone());
        }
        chunks
    }

    fn windows(self, video_id: &str, title: &str, words: &[TimedWord]) -> Vec<Chunk> {
        let mut chunks = Vec::new();
        let mut offset = 0;
        let stride = self.words - self.overlap;
        while offset < words.len() {
            let stop = offset.saturating_add(self.words).min(words.len());
            let window = &words[offset..stop];
            chunks.push(Chunk {
                video_id: video_id.to_owned(),
                title: title.to_owned(),
                language: undefined_language(),
                chunk_index: chunks.len(),
                start: window
                    .iter()
                    .map(|word| word.start)
                    .fold(f64::INFINITY, f64::min),
                end: window.iter().map(|word| word.end).fold(0.0, f64::max),
                text: window
                    .iter()
                    .map(|word| word.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                chapter_title: None,
            });
            if stop == words.len() {
                break;
            }
            offset += stride;
        }
        chunks
    }
}

impl Transcript {
    pub fn align_chapters(&mut self, chapters: &[crate::chapters::Chapter]) {
        for segment in &mut self.segments {
            segment.chapter_title =
                crate::chapters::title_at(chapters, segment.start).map(str::to_owned);
        }
    }
    pub fn from_captions(video_id: String, title: String, captions: &str) -> Self {
        let segments = parse(captions);
        let text = segments
            .iter()
            .map(|segment| segment.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        Self {
            video_id,
            title,
            language: undefined_language(),
            text,
            segments,
        }
    }
}

fn undefined_language() -> String {
    "und".into()
}

/// Split a subtitle stem into its video name and optional language suffix.
pub fn subtitle_name(stem: &str) -> (&str, &str) {
    stem.rsplit_once('.')
        .filter(|(name, code)| !name.is_empty() && is_language_code(code))
        .unwrap_or((stem, "und"))
}

fn is_language_code(code: &str) -> bool {
    let mut parts = code.split(['-', '_']);
    let Some(primary) = parts.next() else {
        return false;
    };
    (2..=3).contains(&primary.len())
        && primary.bytes().all(|byte| byte.is_ascii_alphabetic())
        && parts.all(|part| {
            (1..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

pub fn normalize_language(code: &str) -> String {
    code.trim().replace('_', "-").to_ascii_lowercase()
}

/// Parse WebVTT and SubRip cues and remove words repeated by rolling captions.
pub fn parse(input: &str) -> Vec<Segment> {
    parse_captions(input, None)
}

fn parse_captions(input: &str, mut timed: Option<&mut Vec<TimedWord>>) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut previous = None;
    let mut block = Vec::new();
    let mut anchors = Vec::new();
    for line in input.trim_start_matches('\u{feff}').lines().chain([""]) {
        if line.trim().is_empty() {
            if let Some(cue) = parse_block(&block, timed.is_some().then_some(&mut anchors)) {
                merge_cue(
                    cue,
                    &mut previous,
                    &mut segments,
                    timed.as_deref_mut(),
                    &anchors,
                );
            }
            block.clear();
            anchors.clear();
        } else {
            block.push(line);
        }
    }
    segments
}

fn parse_block(block: &[&str], anchors: Option<&mut Vec<(usize, f64)>>) -> Option<Segment> {
    let (first, rest) = block.split_first()?;
    match first.split_whitespace().next()? {
        "WEBVTT" | "NOTE" | "STYLE" | "REGION" => return None,
        _ => {}
    }
    let ((start, end), payload) = if let Some(timing) = parse_timing(first) {
        (timing, rest)
    } else {
        let (timing, payload) = rest.split_first()?;
        (parse_timing(timing)?, payload)
    };
    let text = strip_markup(&payload.join(" "), anchors);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(Segment {
        start,
        end,
        text,
        chapter_title: None,
    })
}

fn parse_timing(line: &str) -> Option<(f64, f64)> {
    let (start, end) = line.split_once("-->")?;
    let start = parse_timestamp(start.trim())?;
    let end = parse_timestamp(end.split_whitespace().next()?)?;
    (start <= end).then_some((start, end))
}

fn parse_timestamp(value: &str) -> Option<f64> {
    let (clock, fraction) = value.split_once(['.', ','])?;
    if fraction.is_empty() || fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (minutes, seconds) = clock.rsplit_once(':')?;
    let (hours, minutes) = minutes.split_once(':').unwrap_or(("0", minutes));
    let hours = hours.parse::<u32>().ok()?;
    let minutes = minutes.parse::<u32>().ok()?;
    let seconds = seconds.parse::<u32>().ok()?;
    if minutes >= 60 || seconds >= 60 {
        return None;
    }
    let fraction = format!("0.{fraction}").parse::<f64>().ok()?;
    Some(f64::from(hours) * 3600.0 + f64::from(minutes * 60 + seconds) + fraction)
}

fn strip_markup(mut input: &str, mut anchors: Option<&mut Vec<(usize, f64)>>) -> String {
    let mut output = String::with_capacity(input.len());
    while let Some((before, after)) = input.split_once('<') {
        output.push_str(before);
        if let Some((tag, rest)) = after.split_once('>')
            && !tag.contains('<')
        {
            if tag
                .trim_start_matches('/')
                .starts_with(|c: char| c.is_ascii_alphabetic())
            {
                if matches!(tag.to_ascii_lowercase().as_str(), "br" | "br/" | "br /") {
                    output.push(' ');
                }
                input = rest;
                continue;
            }
            if let Some(time) = parse_timestamp(tag) {
                if let Some(anchors) = anchors.as_deref_mut() {
                    let words = html_escape::decode_html_entities(&output)
                        .split_whitespace()
                        .count();
                    anchors.push((words, time));
                }
                input = rest;
                continue;
            }
        }
        output.push('<');
        input = after;
    }
    output.push_str(input);
    html_escape::decode_html_entities(&output).into_owned()
}

fn merge_cue(
    cue: Segment,
    previous: &mut Option<Segment>,
    segments: &mut Vec<Segment>,
    mut timed: Option<&mut Vec<TimedWord>>,
    anchors: &[(usize, f64)],
) {
    let words: Vec<_> = cue.text.split_whitespace().collect();
    let overlap = previous
        .as_ref()
        .filter(|prior| cue.start >= prior.start && cue.start <= prior.end + 0.001)
        .map_or(0, |prior| {
            let before: Vec<_> = prior.text.split_whitespace().map(comparison_word).collect();
            let after: Vec<_> = words.iter().map(|word| comparison_word(word)).collect();
            (1..=before.len().min(after.len()))
                .rev()
                .find(|&length| before[before.len() - length..] == after[..length])
                .unwrap_or(0)
        });

    if overlap > 0
        && let Some(last) = segments.last_mut()
        && let Some(punctuation) = words[overlap - 1]
            .chars()
            .last()
            .filter(|c| is_terminal(*c))
        && !last.text.ends_with(is_terminal)
    {
        last.text.push(punctuation);
        if let Some(word) = timed.as_deref_mut().and_then(|words| words.last_mut()) {
            word.text.push(punctuation);
        }
    }

    if overlap == words.len() {
        if let Some(last) = segments.last_mut() {
            last.end = last.end.max(cue.end);
        }
        if let Some(prior) = previous {
            prior.end = prior.end.max(cue.end);
        }
    } else {
        if let Some(timed) = timed {
            extend_timed_words(timed, &cue, &words, overlap, anchors);
        }
        segments.push(Segment {
            start: cue.start,
            end: cue.end,
            text: words[overlap..].join(" "),
            chapter_title: None,
        });
        *previous = Some(cue);
    }
}

fn extend_timed_words(
    timed: &mut Vec<TimedWord>,
    cue: &Segment,
    words: &[&str],
    overlap: usize,
    anchors: &[(usize, f64)],
) {
    let mut index = 0;
    let mut start = cue.start;
    for (next, end) in anchors.iter().copied().chain([(words.len(), cue.end)]) {
        if next < index || next > words.len() || end < start || end > cue.end {
            continue;
        }
        if next > index {
            let duration = (end - start) / (next - index) as f64;
            for (word_index, word) in words.iter().enumerate().take(next).skip(index.max(overlap)) {
                timed.push(TimedWord {
                    start: start + duration * (word_index - index) as f64,
                    end: if word_index + 1 == next {
                        end
                    } else {
                        start + duration * (word_index + 1 - index) as f64
                    },
                    text: (*word).to_owned(),
                });
            }
        }
        index = next;
        start = end;
    }
}
fn comparison_word(word: &str) -> String {
    let trimmed = word.trim_matches(|c: char| c.is_ascii_punctuation() || is_terminal(c));
    if trimmed.is_empty() {
        word.to_lowercase()
    } else {
        trimmed.to_lowercase()
    }
}

fn is_terminal(character: char) -> bool {
    matches!(
        character,
        '.' | '?' | '!' | ',' | ':' | ';' | '。' | '？' | '！' | '，'
    )
}
