use ytsled::transcripts::{Segment, Transcript, parse};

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
                text: "Hello world.".to_owned()
            },
            Segment {
                start: 2.0,
                end: 5.0,
                text: "Fish & chips <3".to_owned()
            },
            Segment {
                start: 7.0,
                end: 9.0,
                text: "Fish & chips <3".to_owned()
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
