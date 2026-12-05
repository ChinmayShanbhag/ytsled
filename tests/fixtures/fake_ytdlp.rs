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

    if has("--flat-playlist") {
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
        fs::write(
            directory.join("caption.en-US.srt"),
            "1\n00:00:00,000 --> 00:00:01,000\nFallback captions\n",
        )?;
    } else if has("--no-overwrites") {
        let directory = std::path::Path::new(output("--paths")?);
        let name = output("-o")?.replace("%(ext)s", "mp4");
        fs::create_dir_all(directory)?;
        fs::write(directory.join(name), b"test media")?;
    } else {
        let url = output("--")?;
        match url.rsplit('/').next() {
            Some("direct") => {
                let caption = env::var("YTSLED_SMOKE_CAPTION").map_err(io::Error::other)?;
                println!(
                    r#"{{"title":"Detailed title", "upload_date":"20220102", "duration":42.5,
                       "http_headers":{{"X-Caption":"root"}},
                       "subtitles":{{"en":[{{"ext":"vtt","url":"{caption}",
                                                "http_headers":{{"x-caption":"track"}}}}]}}}}"#
                );
            }
            Some("fallback") => println!(
                "{}",
                r#"{"automatic_captions":{"en-US":[{"ext":"ttml","url":"https://example.test/track"}]}}"#
            ),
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
