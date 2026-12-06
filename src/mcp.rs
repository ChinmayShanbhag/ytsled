use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use ytsled::transcripts::normalize_language;

use crate::{db::Archive, library, metadata::Metadata, search};

const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub(crate) async fn serve(database: &Path) -> Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut output = tokio::io::stdout();
    let mut initialized = false;
    while let Some(line) = lines.next_line().await.context("reading MCP stdin")? {
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(request) => dispatch(database, &request, &mut initialized),
            Err(_) => Some(error(Value::Null, -32700, "Parse error")),
        };
        if let Some(response) = response {
            let mut wire = serde_json::to_vec(&response)?;
            wire.push(b'\n');
            output.write_all(&wire).await?;
            output.flush().await?;
        }
    }
    Ok(())
}

fn dispatch(database: &Path, request: &Value, initialized: &mut bool) -> Option<Value> {
    let id = request.get("id").cloned();
    let method = request.get("method").and_then(Value::as_str);
    if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || method.is_none()
        || id
            .as_ref()
            .is_some_and(|id| !(id.is_string() || id.is_number() || id.is_null()))
    {
        return Some(error(Value::Null, -32600, "Invalid Request"));
    }
    let id = id?;
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    let result = match method? {
        "initialize" => {
            let Some(requested) = params.get("protocolVersion").and_then(Value::as_str) else {
                return Some(error(id, -32602, "Missing protocolVersion"));
            };
            let version = if PROTOCOLS.contains(&requested) {
                requested
            } else {
                PROTOCOLS[0]
            };
            *initialized = true;
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "ytsled", "version": env!("CARGO_PKG_VERSION")}
            })
        }
        "ping" => json!({}),
        _ if !*initialized => return Some(error(id, -32002, "Server not initialized")),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(error(id, -32602, "Missing tool name"));
            };
            if !matches!(
                name,
                "search_archive" | "get_transcript" | "list_channels" | "archive_stats"
            ) {
                return Some(error(id, -32602, "Unknown tool"));
            }
            match call(
                database,
                name,
                params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({})),
            ) {
                Ok(value) => json!({
                    "content": [{"type": "text", "text": value.to_string()}],
                    "structuredContent": value
                }),
                Err(error) => {
                    json!({"content": [{"type": "text", "text": format!("{error:#}")}], "isError": true})
                }
            }
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0", "id":id, "result":result}))
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "error":{"code":code, "message":message}})
}

fn tools() -> Vec<Value> {
    vec![
        json!({
            "name":"search_archive","description":"Search indexed transcript segments",
            "inputSchema":{"type":"object","required":["query"],"properties":{
                "query":{"type":"string"}, "channel":{"type":"string"}, "lang":{"type":"string"},
                "limit":{"type":"integer","minimum":1,"maximum":1000},
                "semantic":{"type":"boolean","description":"Use hybrid embeddings when the server is built with semantic support"}
            }}
        }),
        json!({
            "name":"get_transcript","description":"Get a video's cleaned transcript and chapters",
            "inputSchema":{"type":"object","required":["video_id"],"properties":{
                "video_id":{"type":"string"}, "lang":{"type":"string"}, "include_timestamps":{"type":"boolean","default":true}
            }}
        }),
        json!({
            "name":"list_channels","description":"List archived channels and video counts",
            "inputSchema":{"type":"object","properties":{}}
        }),
        json!({
            "name":"archive_stats","description":"Get archive duration, coverage, and storage totals",
            "inputSchema":{"type":"object","properties":{}}
        }),
    ]
}

#[derive(Deserialize)]
struct SearchArgs {
    query: String,
    channel: Option<String>,
    lang: Option<String>,
    limit: Option<usize>,
    #[serde(default)]
    semantic: bool,
}

#[derive(Deserialize)]
struct TranscriptArgs {
    video_id: String,
    lang: Option<String>,
    include_timestamps: Option<bool>,
}

fn arguments<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).context("invalid tool arguments")
}

fn call(database: &Path, name: &str, args: Value) -> Result<Value> {
    match name {
        "search_archive" => {
            let args: SearchArgs = arguments(args)?;
            Ok(
                json!({"matches":search::find(database, &args.query, args.channel.as_deref(), args.lang.as_deref().map(normalize_language).as_deref(), args.limit.unwrap_or(20), args.semantic)?}),
            )
        }
        "get_transcript" => {
            let args: TranscriptArgs = arguments(args)?;
            ensure!(!args.video_id.trim().is_empty(), "video_id is empty");
            let db = Archive::read(database)?;
            let transcript = library::transcript(
                &db,
                &args.video_id,
                args.lang.as_deref().map(normalize_language).as_deref(),
            )?
            .context("video has no indexed transcript")?;
            let raw: Option<String> = db.query_row(
                "SELECT (SELECT metadata FROM video_details WHERE video_id = ?1)",
                [&args.video_id],
                |row| row.get(0),
            )?;
            let metadata: Metadata = raw
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?
                .unwrap_or_default();
            let chapters = metadata.chapters();
            if args.include_timestamps.unwrap_or(true) {
                Ok(json!({
                    "video_id": transcript.video_id, "title": transcript.title, "text": transcript.text,
                    "language": transcript.language, "segments": transcript.segments, "chapters": chapters,
                }))
            } else {
                Ok(json!({
                    "video_id": transcript.video_id,
                    "title": transcript.title,
                    "text": transcript.text,
                    "language": transcript.language,
                    "chapters": chapters.into_iter().map(|chapter| chapter.title).collect::<Vec<_>>(),
                    "segments": transcript.segments.into_iter().map(|segment| {
                        json!({"chapter_title":segment.chapter_title,"text":segment.text})
                    }).collect::<Vec<_>>()
                }))
            }
        }
        "list_channels" => Ok(json!({"channels":library::channels(&Archive::read(database)?)?})),
        "archive_stats" => Ok(serde_json::to_value(library::stats(
            &Archive::read(database)?,
            database,
        )?)?),
        _ => anyhow::bail!("unknown MCP tool"),
    }
}
