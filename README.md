# ytsled

`ytsled` is a Rust command-line companion to `yt-dlp` for archiving channels and building transcript datasets. It uses `yt-dlp`'s extractors for playlist and caption discovery, then speeds up local processing with SQLite archive lookups, concurrent caption downloads, and parallel subtitle cleanup.

## Installation

### From crates.io

```sh
cargo install ytsled --locked
```

### Prebuilt binaries

Download the archive for your operating system and CPU from [GitHub Releases](https://github.com/ChinmayShanbhag/ytsled/releases).

| Platform | Archive | Executable |
| --- | --- | --- |
| Windows x86-64 | `ytsled-windows-x86_64.zip` | `ytsled-windows-x86_64.exe` |
| Linux x86-64 | `ytsled-linux-x86_64.tar.gz` | `ytsled-linux-x86_64` |
| macOS Apple silicon | `ytsled-macos-arm64.tar.gz` | `ytsled-macos-arm64` |
| macOS Intel | `ytsled-macos-x86_64.tar.gz` | `ytsled-macos-x86_64` |

Extract the archive, rename the executable to `ytsled` or `ytsled.exe`, and put it in a directory on your `PATH`.

### Build from source

Source builds and `cargo install` require a current stable Rust toolchain and the platform's C build tools for bundled SQLite and rustls's cryptography backend.

```sh
git clone https://github.com/ChinmayShanbhag/ytsled.git
cd ytsled
cargo install --path . --locked
```

Install [yt-dlp](https://github.com/yt-dlp/yt-dlp#installation) for `sync` and put it on your `PATH`, or pass its location with `--yt-dlp`. Import and cleanup work with local files.

## Usage

The default archive is `ytsled.db` in the working directory. Use `--database PATH` to choose a different archive.

### Sync a channel or playlist

```sh
ytsled sync "https://www.youtube.com/@rustlang/videos" --concurrency 8
```

`sync` writes one JSONL file per captioned video to `transcripts/` by default. Use `--output DIR` to change the destination and `--language CODE` to change the preferred caption language from English. It prefers manual subtitles and checks regional variants. Direct caption requests retry transient errors with exponential backoff. If needed, `yt-dlp` downloads the selected track and may use FFmpeg to convert it to SRT.

Videos that resolve successfully without a matching caption track are recorded as completed with an empty transcript path. Failed and interrupted videos are retried on the next sync. Use a separate archive if you want to process the same IDs with different output settings.

Add `--media` on the initial sync to also download video or audio to the output directory's `media/` folder. Some formats require FFmpeg.

### Import a yt-dlp archive

```sh
ytsled import-archive ./archive.txt
```

Import a file created by `yt-dlp --download-archive` to mark its video IDs as completed before running `sync`.

### Clean existing subtitles

Put your VTT or SRT files under `captions/`, then choose an output format.

```sh
ytsled clean-subs ./captions --output ./dataset --format jsonl
ytsled clean-subs ./captions --output ./markdown --format md --timestamps
ytsled clean-subs ./captions --output ./text --format txt
```

`--format jsonl` combines all inputs into `transcripts.jsonl` with one record per source file. Each record has a video ID, title, full text, and deduplicated segments with start and end times in seconds. For `Title [ID].en.vtt` names, the title and ID come from the filename. Other files use the filename stem for both fields.

`--format txt` and `--format md` mirror the source directory structure and append the output extension to each filename, so `clip.srt` and `clip.vtt` produce distinct files. Add `--timestamps` to include segment start times.

## Architecture

- `sync` reads the flat playlist from `yt-dlp` and stages unprocessed IDs in a single SQLite transaction. It resolves and fetches subtitles with bounded concurrency, then records each result.
- `import-archive` imports the IDs in a `yt-dlp` download archive in a single transaction. Imported entries count as completed.
- `clean-subs` reads VTT and SRT files recursively with Rayon and writes JSONL, plain text, or Markdown.

## Benchmarks

Build in release mode, then run the standard-library benchmark with Python 3.10 or newer. It generates local fixtures in a temporary directory and prints a Markdown table.

```sh
cargo build --release --locked
python scripts/bench.py
```

The archive baseline scans the yt-dlp archive text once for 10,000 lookup requests. The subtitle baseline is a single-threaded Python cleaner that writes the same JSONL records for the generated fixtures. Peak RAM is the highest resident memory of a measured process. The combined archive row adds import and lookup times and takes the larger of the two memory peaks.

| Workload | yt-dlp / Python baseline | ytsled |
| --- | ---: | ---: |
| One-time import of 10,000 archive IDs | — | TBD |
| Lookup time for 10,000 archive IDs | TBD | TBD |
| Import and lookup time | TBD | TBD |
| Peak RAM for archive workload | TBD | TBD |
| Subtitle cleaning time for 5,000 VTT files | TBD | TBD |
| Subtitle cleaning speed | TBD | TBD |
| Peak RAM for subtitle cleaning | TBD | TBD |

## Attribution

`ytsled` relies on the separate [yt-dlp project](https://github.com/yt-dlp/yt-dlp) and its extractor maintainers. See [yt-dlp's license](https://github.com/yt-dlp/yt-dlp/blob/master/LICENSE) for its distribution terms. This project is licensed under [Apache 2.0](LICENSE).
