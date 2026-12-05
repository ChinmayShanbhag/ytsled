use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Transcript {
    pub video_id: String,
    pub title: String,
    pub text: String,
    pub segments: Vec<Segment>,
}

impl Transcript {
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
            text,
            segments,
        }
    }
}

/// Parse WebVTT and SubRip cues and remove words repeated by rolling captions.
pub fn parse(input: &str) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut previous = None;
    let mut block = Vec::new();
    for line in input.trim_start_matches('\u{feff}').lines().chain([""]) {
        if line.trim().is_empty() {
            if let Some(cue) = parse_block(&block) {
                merge_cue(cue, &mut previous, &mut segments);
            }
            block.clear();
        } else {
            block.push(line);
        }
    }
    segments
}

fn parse_block(block: &[&str]) -> Option<Segment> {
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
    let text = strip_markup(&payload.join(" "));
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(Segment { start, end, text })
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

fn strip_markup(mut input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    while let Some((before, after)) = input.split_once('<') {
        output.push_str(before);
        if let Some((tag, rest)) = after.split_once('>')
            && !tag.contains('<')
            && (tag
                .trim_start_matches('/')
                .starts_with(|c: char| c.is_ascii_alphabetic())
                || parse_timestamp(tag).is_some())
        {
            if matches!(tag.to_ascii_lowercase().as_str(), "br" | "br/" | "br /") {
                output.push(' ');
            }
            input = rest;
        } else {
            output.push('<');
            input = after;
        }
    }
    output.push_str(input);
    html_escape::decode_html_entities(&output).into_owned()
}

fn merge_cue(cue: Segment, previous: &mut Option<Segment>, segments: &mut Vec<Segment>) {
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
    }

    if overlap == words.len() {
        if let Some(last) = segments.last_mut() {
            last.end = last.end.max(cue.end);
        }
        if let Some(prior) = previous {
            prior.end = prior.end.max(cue.end);
        }
    } else {
        segments.push(Segment {
            start: cue.start,
            end: cue.end,
            text: words[overlap..].join(" "),
        });
        *previous = Some(cue);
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
