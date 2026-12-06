use std::{env, fs, io, process::ExitCode};

fn main() -> io::Result<ExitCode> {
    let args: Vec<_> = env::args().skip(1).collect();
    let has = |argument: &str| args.iter().any(|value| value == argument);
    let output = |argument: &str| {
        args.windows(2)
            .find(|pair| pair[0] == argument)
            .map(|pair| &pair[1])
            .ok_or(io::Error::new(
                io::ErrorKind::InvalidInput,
                argument.to_owned(),
            ))
    };

    if has("--version") {
        println!("2026.12.05");
        return Ok(ExitCode::SUCCESS);
    }
    if has("--transcribe-test") {
        let input = std::path::Path::new(output("--transcribe-test")?);
        if !input.is_file() {
            return Err(io::Error::other(
                "transcriber did not get a single input path",
            ));
        }
        let name = output("--out-prefix")?;
        fs::write(
            format!("{name}.es.vtt"),
            "WEBVTT\n\n00:04.000 --> 00:05.000\nfallback test testimony\n",
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    if env::var("YTSLED_CHECK_ARGS").as_deref() == Ok("yes")
        && output("--proxy")? != "http://proxy.test/value with spaces"
    {
        return Err(io::Error::other("quoted yt-dlp argument was split"));
    }

    if has("--flat-playlist") && output("--")?.ends_with("/transcribe") {
        print!(
            "{}",
            r#"{"id":"fallback-set","entries":[{"id":"missing","url":"https://example.test/missing"}]}"#
        );
    } else if has("--flat-playlist") && output("--")?.ends_with("/demo") {
        print!(
            "{}",
            r#"{"id":"demo-playlist","title":"Demo playlist","entries":[{"id":"demo","title":"Demo playlist","url":"https://example.test/demo-video"}]}"#
        );
    } else if has("--flat-playlist") && output("--")?.ends_with("/incremental") {
        if let Ok(range) = env::var("YTSLED_SMOKE_RANGE")
            && output("--playlist-items")? != &range
        {
            return Err(io::Error::other("expected a bounded yt-dlp playlist range"));
        }
        let today = env::var("YTSLED_SMOKE_TODAY").map_err(io::Error::other)?;
        print!(
            "{}",
            include_str!("playlist.json").replace("FIXTURE_TODAY", &today)
        );
    } else if has("--flat-playlist") {
        print!(
            "{}",
            r#"{"channel_id":"demo", "entries":[
                {"id":"imported","url":"https://example.test/imported"},
                {"id":"direct","title":"Flat title","url":"https://example.test/direct"},
                {"id":"direct","title":"Duplicate","url":"https://example.test/direct"},
                {"id":"fallback","url":"https://example.test/fallback"},
                {"id":"recover","url":"https://example.test/recover"},
                null
            ]}"#
        );
    } else if has("--skip-download") {
        let directory = std::path::Path::new(output("--paths")?);
        if output("--")?.ends_with("/direct") {
            if output("--retries")? != "3" {
                return Err(io::Error::other("expected yt-dlp retry options"));
            }
            fs::write(
                directory.join("caption.en.vtt"),
                include_str!("rolling.vtt"),
            )?;
        } else {
            fs::write(
                directory.join("caption.en-US.srt"),
                "1\n00:00:00,000 --> 00:00:01,000\nFallback captions\n",
            )?;
        }
    } else if has("--no-overwrites") {
        let directory = std::path::Path::new(output("--paths")?);
        let name = output("-o")?.replace("%(ext)s", "mp4");
        fs::create_dir_all(directory)?;
        let media = directory.join(name);
        fs::write(&media, b"test media")?;
        let escaped = media
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        println!("\"{escaped}\"");
    } else {
        let url = output("--")?;
        match url.rsplit(['/', '=']).next() {
            Some("demo-video") => print!(
                "{}",
                r#"{"title":"Demo playlist","subtitles":{"en":[{"ext":"vtt","data":"WEBVTT\n\n00:00.000 --> 00:02.000\nStart with the project settings\n\n00:02.000 --> 00:04.000\nStart with the project settings.\n<00:02.500><c>Open the audio panel.</c>\n"}]}}"#
            ),
            Some("direct") => {
                println!(
                    "{}",
                    r#"{"title":"Detailed title", "upload_date":"20220102", "duration":42.5,
                       "description":"00:00 Intro\n00:02 Caption examples",
                       "subtitles":{"en":[{"ext":"vtt","url":"https://example.test/captions"}]}}"#
                );
            }
            Some("fallback") => println!(
                "{}",
                r#"{"automatic_captions":{"en-US":[{"ext":"ttml","url":"https://example.test/track"}]}}"#
            ),
            Some("recent00001" | "nocaption01") => {
                let date = env::var("YTSLED_SMOKE_TODAY").map_err(io::Error::other)?;
                let subtitles = if url.ends_with("recent00001") {
                    r#"{"en":[{"ext":"vtt","data":"WEBVTT\n\n00:00.000 --> 00:01.000\nRecent captions\n"}]}"#
                } else {
                    "{}"
                };
                println!(r#"{{"upload_date":"{date}","subtitles":{subtitles}}}"#);
            }
            Some("oldflat0001" | "olddetail01" | "beyondlimit") => {
                if env::var("YTSLED_SMOKE_DENY_OLD").as_deref() == Ok("yes") {
                    return Err(io::Error::other(
                        "unexpected extraction outside the date filter",
                    ));
                }
                print!(
                    "{}",
                    r#"{"upload_date":"20000101","subtitles":{"en":[{"ext":"vtt","data":"WEBVTT\n\n00:00.000 --> 00:01.000\nOld captions\n"}]}}"#
                );
            }
            Some("missing") => {
                print!(
                    "{}",
                    r#"{"id":"missing","title":"No subtitles","extractor":"vimeo","webpage_url":"https://vimeo.com/missing"}"#
                );
            }
            Some("recover") => {
                if env::var("YTSLED_SMOKE_FAIL").as_deref() == Ok("yes") {
                    eprintln!("simulated extractor failure");
                    return Ok(ExitCode::FAILURE);
                }
                print!("{{}}");
            }
            _ => return Ok(ExitCode::FAILURE),
        }
    }
    Ok(ExitCode::SUCCESS)
}
