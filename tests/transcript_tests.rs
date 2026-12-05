use std::num::NonZeroUsize;

use ytsled::transcripts::{Chunking, Segment, Transcript, parse};

#[test]
fn parses_description_timestamps_and_aligns_segments_to_chapters() {
    use ytsled::chapters::{parse_description, title_at};

    let chapters = parse_description(
        "A description\n00:00 Intro\n[0:02] - Examples\ninvalid timestamp\n1:04:22 Benchmarks\n1:70:00 Invalid",
    );
    assert_eq!(chapters.len(), 3);
    assert_eq!(chapters[0].end_time, Some(2.0));
    assert_eq!(chapters[2].start_time, 3862.0);
    assert_eq!(title_at(&chapters, 2.0), Some("Examples"));
    let mut transcript = Transcript::from_captions(
        "video".into(),
        "Title".into(),
        include_str!("fixtures/rolling.vtt"),
    );
    transcript.align_chapters(&chapters);
    assert_eq!(
        transcript.segments[0].chapter_title.as_deref(),
        Some("Intro")
    );
    assert_eq!(
        transcript.segments[1].chapter_title.as_deref(),
        Some("Examples")
    );
}

#[test]
fn strips_vtt_tags_and_entities_and_merges_rolling_cues() {
    let transcript = Transcript::from_captions(
        "demo".to_owned(),
        "Demo".to_owned(),
        include_str!("fixtures/rolling.vtt"),
    );

    assert_eq!(
        transcript.text,
        "Hello world. Fish & chips <3 Fish & chips <3"
    );
    assert_eq!(
        transcript.segments,
        [
            Segment {
                start: 0.0,
                end: 2.0,
                text: "Hello world.".to_owned(),
                chapter_title: None,
            },
            Segment {
                start: 2.0,
                end: 5.0,
                text: "Fish & chips <3".to_owned(),
                chapter_title: None,
            },
            Segment {
                start: 7.0,
                end: 9.0,
                text: "Fish & chips <3".to_owned(),
                chapter_title: None,
            },
        ]
    );
}

#[test]
fn merges_a_rolling_suffix_without_dropping_new_words() {
    let segments = parse(
        "WEBVTT\n\n00:00.000 --> 00:02.000\nWe will go home\n\n\
         00:01.900 --> 00:04.000\ngo home and rest\n\n\
         00:04.001 --> 00:05.000\nAND REST tonight\n\n",
    );
    let text: Vec<_> = segments
        .iter()
        .map(|segment| segment.text.as_str())
        .collect();
    assert_eq!(text, ["We will go home", "and rest", "tonight"]);
}

#[test]
fn parses_srt_indexes_comma_timestamps_bom_and_crlf() {
    let segments = parse(concat!(
        "\u{feff}1\r\n01:02:03,250 --> 01:02:04,500\r\n",
        "<i>One</i><br />two &#x1f44b;\r\n\r\n2\r\n",
        "01:02:06,000 --> 01:02:07,000\r\nOne two\r\n",
    ));
    assert_eq!(segments[0].start, 3723.25);
    assert_eq!(segments[0].end, 3724.5);
    assert_eq!(segments[0].text, "One two 👋");
    assert_eq!(segments[1].text, "One two");
}

#[test]
fn chunks_use_inline_word_times_and_keep_the_exact_overlap() {
    let captions = concat!(
        "WEBVTT\n\n00:00.000 --> 00:02.000\n<00:00.000><c>alpha</c><00:01.000><c> beta</c>\n\n",
        "00:02.000 --> 00:04.000\nalpha beta\n<00:02.500><c>gamma</c><00:03.000><c> delta</c>\n\n",
        "00:04.000 --> 00:05.000\ngamma delta\n\n",
        "00:06.000 --> 00:08.000\nepsilon zeta\n",
    );
    let chunking = Chunking::new(NonZeroUsize::new(3).unwrap(), 1).unwrap();
    let chunks = chunking.split("video", "Title", captions);
    let actual: Vec<_> = chunks
        .iter()
        .map(|chunk| {
            assert_eq!(chunk.video_id, "video");
            assert_eq!(chunk.title, "Title");
            (
                chunk.chunk_index,
                chunk.start,
                chunk.end,
                chunk.text.as_str(),
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            (0, 0.0, 3.0, "alpha beta gamma"),
            (1, 2.5, 7.0, "gamma delta epsilon"),
            (2, 6.0, 8.0, "epsilon zeta")
        ]
    );
}

#[test]
fn chunks_interpolate_manual_srt_and_drop_empty_or_malformed_cues() {
    let captions = concat!(
        "1\n00:00:02,000 --> 00:00:06,000\none two three four\n\n",
        "2\n00:00:06,000 --> 00:00:07,000\n<i></i>\n\n",
        "3\ninvalid --> 00:00:08,000\nignored\n",
    );
    let chunking = Chunking::new(NonZeroUsize::new(2).unwrap(), 0).unwrap();
    let chunks = chunking.split("manual", "Manual", captions);
    assert_eq!(chunks.len(), 2);
    assert_eq!(
        (chunks[0].start, chunks[0].end, chunks[0].text.as_str()),
        (2.0, 4.0, "one two")
    );
    assert_eq!(
        (chunks[1].start, chunks[1].end, chunks[1].text.as_str()),
        (4.0, 6.0, "three four")
    );
    assert!(chunking.split("empty", "Empty", "WEBVTT\n").is_empty());
}
