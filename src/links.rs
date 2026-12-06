use url::{Url, form_urlencoded};

/// Build a timestamp link from a video's site and original HTTP(S) URL.
pub fn format_timestamp_url(
    webpage_url: Option<&str>,
    extractor: Option<&str>,
    video_id: &str,
    start_secs: f64,
) -> String {
    let seconds = start_secs.floor() as u64;
    let url = webpage_url
        .and_then(|value| Url::parse(value).ok())
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some());
    let extractor = extractor.unwrap_or_default().to_ascii_lowercase();
    let host = url.as_ref().and_then(Url::host_str).unwrap_or_default();
    let youtube = extractor.starts_with("youtube")
        || host == "youtu.be"
        || host == "youtube.com"
        || host.ends_with(".youtube.com");
    let twitch =
        extractor.starts_with("twitch") || host == "twitch.tv" || host.ends_with(".twitch.tv");
    let Some(mut url) = url else {
        if youtube || extractor.is_empty() {
            let id = form_urlencoded::byte_serialize(video_id.as_bytes()).collect::<String>();
            return format!("https://youtu.be/{id}?t={seconds}");
        }
        return String::new();
    };
    if youtube || twitch {
        let time = if twitch {
            format!("{}h{}m{}s", seconds / 3600, seconds / 60 % 60, seconds % 60)
        } else {
            seconds.to_string()
        };
        if url.query_pairs().any(|(key, _)| key == "t") {
            let params: Vec<_> = url
                .query_pairs()
                .filter(|(key, _)| key != "t")
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect();
            url.query_pairs_mut().clear().extend_pairs(params);
        }
        url.query_pairs_mut().append_pair("t", &time);
    } else {
        url.set_fragment(Some(&format!("t={seconds}s")));
    }
    url.as_str().replace('(', "%28").replace(')', "%29")
}
