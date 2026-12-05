# ytsled development rules

- Keep `yt-dlp` as a subprocess for extraction. Keep archive state, job scheduling, transcript parsing, and dataset output in their own Rust modules.
- Keep the CLI, SQLite archive, downloader, caption parser, and exporter decoupled. Share typed data at their boundaries.
- Use `anyhow::Context` for fallible operations. Production code must never call `.unwrap()` or `.expect()`.
- Use transactions for archive batches and publish transcript files before recording completion.
- Keep Windows and Linux support. Use bundled SQLite and rustls.
- Run `cargo fmt --check`, `cargo test`, and `cargo clippy -- -D warnings` before delivering changes.
