# ytsled

<!-- badges:start -->
[![Crates.io](https://img.shields.io/crates/v/ytsled)](https://crates.io/crates/ytsled)
[![GitHub Release](https://img.shields.io/github/v/release/ChinmayShanbhag/ytsled)](https://github.com/ChinmayShanbhag/ytsled/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/ChinmayShanbhag/ytsled/ci.yml?branch=main)](https://github.com/ChinmayShanbhag/ytsled/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)
<!-- badges:end -->

`ytsled` is a Rust command-line companion to `yt-dlp` for archiving channels and building searchable transcript datasets. yt-dlp extracts and downloads media and subtitles. ytsled cleans captions, aligns chapters, indexes transcripts in SQLite, and exposes the local archive through search, MCP, and a terminal interface.

## Installation

### From crates.io

```sh
cargo install ytsled --locked
```

### With cargo-binstall

```sh
cargo binstall ytsled
```

### Prebuilt binaries

Download the archive for your operating system and CPU from [GitHub Releases](https://github.com/ChinmayShanbhag/ytsled/releases).

| Platform | Archive | Executable |
| --- | --- | --- |
| Windows x86-64 | `ytsled-x86_64-pc-windows-msvc.zip` | `ytsled.exe` |
| Linux x86-64 | `ytsled-x86_64-unknown-linux-gnu.tar.gz` | `ytsled` |
| macOS Apple silicon | `ytsled-aarch64-apple-darwin.tar.gz` | `ytsled` |
| macOS Intel | `ytsled-x86_64-apple-darwin.tar.gz` | `ytsled` |

Extract the archive and put the executable in a directory on your `PATH`.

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
ytsled sync "https://www.youtube.com/@RustVideos/videos" --concurrency 8
```

`sync` writes one JSONL file per captioned video to `transcripts/` by default. Use `--output DIR` to change the destination and `--language CODE` to change the preferred caption language from English. It prefers manual subtitles and checks regional variants. yt-dlp handles subtitle downloads and retries, and may use FFmpeg to convert a track to SRT.

For scheduled runs, cap the playlist scan and restrict the upload dates.

```sh
ytsled sync "https://www.youtube.com/@RustVideos/videos" --since 7 --max-videos 50
```

`--max-videos` limits the first playlist entries inspected by yt-dlp, including IDs already archived. `--since` uses an inclusive UTC date cutoff. ytsled resolves missing dates and caches those it finds. Videos with unknown dates are filtered when `--since` is set.

Private or unavailable entries and videos without a matching caption track are recorded as `skipped`. Extraction or download errors become `failed`, and the batch continues. Failed and interrupted videos are retried on the next sync. Date-filtered entries can be picked up by a wider or unfiltered sync. Use a separate archive for different caption output settings.

Add `--media` on the initial sync to also download video or audio to the output directory's `media/` folder. Some formats require FFmpeg.

Add `--nfo` to write media-server metadata during sync. When media is requested, the NFO sits beside the downloaded file.

### Import a yt-dlp archive

```sh
ytsled import-archive ./archive.txt
```

Import a file created by `yt-dlp --download-archive` to mark its video IDs as completed before running `sync`.

### Ingest a yt-dlp download

```sh
yt-dlp --write-subs --write-info-json --exec "ytsled ingest {}" "VIDEO_URL"
ytsled ingest "./Example video [dQw4w9WgXcQ].mp4" --nfo
```

The hook reads the video ID from the matching `.info.json` or yt-dlp's default `Title [ID]` filename. It cleans matching adjacent VTT and SRT files in place, writes a `.jsonl` transcript next to each, and records the downloaded ID in SQLite. Use `--write-info-json` with custom filenames.

### Clean existing subtitles

Put your VTT or SRT files under `captions/`, then choose an output format.

```sh
ytsled clean-subs ./captions --output ./dataset --format jsonl
ytsled clean-subs ./captions --output ./markdown --format md --timestamps
ytsled clean-subs ./captions --output ./text --format txt
```

`--format jsonl` combines all inputs into `transcripts.jsonl` with one record per source file. Each record has a video ID, title, full text, and deduplicated segments with start and end times in seconds. For `Title [ID].en.vtt` names, the title and ID come from the filename. Other files use the filename stem for both fields.

`--format txt` and `--format md` mirror the source directory structure and append the output extension to each filename, so `clip.srt` and `clip.vtt` produce distinct files. Add `--timestamps` to include segment start times.

### Export chunks for retrieval

```sh
ytsled clean-subs ./captions --output ./chunks --format jsonl --chunk-words 250 --chunk-overlap 30
```

Chunk mode writes one JSONL record per overlapping window with `video_id`, `title`, a zero-based `chunk_index`, `start` and `end` in seconds, `text`, and `chapter_title`. Word counts use whitespace boundaries. The overlap defaults to 30 words and must be smaller than the chunk size. Timing uses inline WebVTT timestamps where available and estimates word boundaries within untimed cues. Native chapters take precedence over timestamp lines in the video description. Local cleanup reads chapters from an adjacent `.info.json` file when present.

### Search the archive

```sh
ytsled search "async rust" --channel "Rust" --limit 10
ytsled search "memory safety" --json
```

SQLite FTS5 ranks transcript matches and returns snippets, chapter titles, and timestamped video links. `sync`, `clean-subs`, and `ingest` maintain the search index. The index keeps a canonical transcript for each video ID. Opening an older archive indexes its available transcript files during migration.

#### Optional semantic search

```sh
cargo install ytsled --locked --features semantic
ytsled search "how tasks run concurrently" --semantic
```

Semantic builds use FastEmbed with the AllMiniLM-L6-v2 model and fuse cosine similarity with FTS5 rankings. Install a compatible ONNX Runtime 1.24 or newer and point `ORT_DYLIB_PATH` to its shared library. FastEmbed retrieves the model on first use and can use the cached model offline afterward. Set `FASTEMBED_CACHE_DIR` to select the model cache directory. The default build uses FTS5 without model or ONNX dependencies.

### Connect an MCP client

`ytsled mcp` serves the archive over local stdio. Paste this `mcpServers` configuration into Claude Code, Cursor, or Windsurf. Replace the database path with your absolute path and place `ytsled` on the client's `PATH`.

```json
{
  "mcpServers": {
    "ytsled": {
      "command": "ytsled",
      "args": ["--database", "/absolute/path/to/ytsled.db", "mcp"]
    }
  }
}
```

The server exposes `search_archive`, `get_transcript`, `list_channels`, and `archive_stats`.

### Run a watchlist

```sh
ytsled watch --init
ytsled watch --config ytsled.toml
```

Add one `[[channels]]` block per source. Paths are relative to the configuration file. The watchlist syncs each source in order and can export `jsonl`, `md`, `nfo`, and `obsidian`.

```toml
[[channels]]
url = "https://www.youtube.com/@RustVideos/videos"
since = 7
max_videos = 20
output = "transcripts/rust"
formats = ["jsonl", "md", "nfo", "obsidian"]
chunk_words = 250
chunk_overlap = 30
```

### Export metadata and a wiki

```sh
ytsled export-nfo ./downloads
ytsled export-wiki --output ./vault --format obsidian
ytsled export-wiki --output ./wiki --format html
```

NFO export writes XML sidecars beside existing `.info.json` files for media-library readers that support local NFO metadata. The Obsidian export creates video and channel notes with frontmatter, backlinks, chapters, and timestamp links. The HTML export creates a single searchable `index.html` that opens offline.

### Inspect the archive

```sh
ytsled stats
ytsled dedupe --dry-run --input ./downloads
ytsled tui
```

`stats` reports archive duration, storage, transcript coverage, and top channels. `dedupe` reports repeated IDs across sources, title-and-duration matches, and orphaned sidecars. It leaves source files intact. In the TUI, use `Tab` to switch views, `j`/`k` or arrows to navigate, `/` to search, `r` to retry the selected failed item, and `q` to quit.

## Terminal demo

Run `vhs assets/demo.tape` from the repository root to record a local playlist sync and chunked JSONL export. The demo uses a fixture and works without network access once the Rust dependencies are cached.

## Architecture

- `sync` reads the flat playlist from `yt-dlp` and stages unprocessed IDs in a single SQLite transaction. It runs bounded yt-dlp download jobs, then records each result and indexes its captions.
- `import-archive` imports the IDs in a `yt-dlp` download archive in a single transaction. Imported entries count as completed.
- `clean-subs` reads VTT and SRT files recursively with Rayon and writes JSONL, plain text, or Markdown.

## Tests

CI runs formatting, Clippy with warnings denied, and the Rust tests on Windows, Linux, and Apple silicon macOS. The suite covers transactional archive import, rolling-caption deduplication, subtitle export, chunk timing, incremental sync, and the ingest hook. [CI results](https://github.com/ChinmayShanbhag/ytsled/actions/workflows/ci.yml)

## Benchmarks

Build in release mode, then run the standard-library benchmark with Python 3.10 or newer. It generates local fixtures in a temporary directory and prints a Markdown table.

```sh
cargo build --release --locked
python scripts/bench.py
```

The archive baseline scans the yt-dlp archive text once for 10,000 lookup requests. The subtitle baseline is a single-threaded Python cleaner that writes the same JSONL records for the generated fixtures. Times include process startup. The combined archive row adds import and lookup times for each trial, and archive peak RAM is the larger of the two process peaks.

The Windows 11 x86-64 run used Python 3.13.3 and three trials. Times are medians, and peak RAM is the maximum across the trials. The Linux x86-64 run used WSL2, Python 3.11.2, and one trial. Both runs reported 20 logical CPUs, used the v0.1.0 release build, and produced matching archive lookup counts and JSONL records.

| Workload | Windows baseline | Windows ytsled | Linux baseline | Linux ytsled |
| --- | ---: | ---: | ---: | ---: |
| One-time import of 10,000 archive IDs | n/a | 0.254 s | n/a | 0.068 s |
| Lookup time for 10,000 archive IDs | 0.306 s | 0.331 s | 0.081 s | 0.085 s |
| Import and lookup time | 0.306 s | 0.578 s | 0.081 s | 0.153 s |
| Peak RAM for archive workload | 23.89 MiB | 24.96 MiB | 17.79 MiB | 18.18 MiB |
| Subtitle cleaning time for 5,000 VTT files | 5.460 s | 1.084 s | 2.950 s | 0.267 s |
| Subtitle cleaning speed | 916 files/s | 4,614 files/s | 1,695 files/s | 18,718 files/s |
| Peak RAM for subtitle cleaning | 31.77 MiB | 13.52 MiB | 18.74 MiB | 17.72 MiB |

## Attribution

`ytsled` relies on the separate [yt-dlp project](https://github.com/yt-dlp/yt-dlp) and its extractor maintainers. See [yt-dlp's license](https://github.com/yt-dlp/yt-dlp/blob/master/LICENSE) for its distribution terms. This project is licensed under [Apache 2.0](LICENSE).
