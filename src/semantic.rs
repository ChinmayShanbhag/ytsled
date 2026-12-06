use std::{collections::HashMap, path::Path};

use anyhow::{Context, Result};
use fastembed::{EmbeddingModel, TextEmbedding, TextInitOptions};
use rusqlite::params;

use crate::{
    db::Archive,
    library::CHANNEL,
    search::{self, CHANNEL_MATCH, Hit},
};

pub(crate) fn find(
    path: &Path,
    query: &str,
    channel: Option<&str>,
    language: Option<&str>,
    limit: usize,
) -> Result<Vec<Hit>> {
    let archive = Archive::open(path)?;
    let db = &archive.connection;
    let mut model = TextEmbedding::try_new(
        TextInitOptions::new(EmbeddingModel::AllMiniLML6V2).with_show_download_progress(false),
    )
    .context("loading the local FastEmbed model and ONNX Runtime")?;
    let query_vector = model
        .embed([query], None)?
        .pop()
        .context("query produced no embedding")?;
    let candidates = (limit * 4).min(1000);
    let mut dense = Vec::new();
    let mut cursor = 0i64;
    loop {
        let page = {
            let mut statement = db.prepare(&format!(
                "SELECT f.rowid, f.video_id, {CHANNEL}, f.title, f.chapter_title, f.start_sec, f.end_sec,
                        f.text, f.language, COALESCE(v.webpage_url,d.url), v.extractor, e.vector
                 FROM transcripts_fts f JOIN videos v ON v.id = f.video_id
                 LEFT JOIN video_details d ON d.video_id = v.id
                 LEFT JOIN embeddings e ON e.segment_id = f.rowid
                 WHERE f.rowid > ?1 AND ({CHANNEL_MATCH}) AND (?3 IS NULL OR f.language = ?3) ORDER BY f.rowid LIMIT 128"
            ))?;
            let mapped = statement.query_map(params![cursor, channel, language], |row| {
                Ok((search::hit(row)?, row.get::<_, Option<Vec<u8>>>(11)?))
            })?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?
        };
        if page.is_empty() {
            break;
        }
        let missing: Vec<_> = page
            .iter()
            .filter(|(_, vector)| {
                vector
                    .as_ref()
                    .is_none_or(|vector| vector.len() != query_vector.len() * 4)
            })
            .map(|(hit, _)| hit.snippet.as_str())
            .collect();
        let mut computed = if missing.is_empty() {
            Vec::new()
        } else {
            model.embed(missing, Some(32))?
        }
        .into_iter();
        let transaction = db.unchecked_transaction()?;
        for (mut hit, vector) in page {
            cursor = hit.row_id;
            let vector = match vector {
                Some(bytes) if bytes.len() == query_vector.len() * 4 => bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(f32::from_le_bytes)
                    .collect(),
                _ => {
                    let vector = computed.next().context("segment produced no embedding")?;
                    let bytes = vector
                        .iter()
                        .flat_map(|value| value.to_le_bytes())
                        .collect::<Vec<_>>();
                    transaction.execute(
                        "INSERT OR REPLACE INTO embeddings (segment_id, vector) VALUES (?1, ?2)",
                        params![hit.row_id, bytes],
                    )?;
                    vector
                }
            };
            let score = cosine(&query_vector, &vector);
            if hit.snippet.chars().count() > 240 {
                hit.snippet = hit.snippet.chars().take(240).collect::<String>() + "…";
            }
            dense.push((score, hit));
        }
        transaction.commit()?;
        dense
            .sort_by(|(a, hit_a), (b, hit_b)| b.total_cmp(a).then(hit_a.row_id.cmp(&hit_b.row_id)));
        dense.truncate(candidates);
    }
    let lexical = search::lexical(db, query, channel, language, candidates)?;
    let mut fused = HashMap::<i64, (f64, Hit)>::new();
    for ranking in [lexical, dense.into_iter().map(|(_, hit)| hit).collect()] {
        for (rank, hit) in ranking.into_iter().enumerate() {
            fused.entry(hit.row_id).or_insert((0.0, hit)).0 += 1.0 / (61 + rank) as f64;
        }
    }
    let mut results: Vec<_> = fused.into_values().collect();
    results.sort_by(|(a, hit_a), (b, hit_b)| b.total_cmp(a).then(hit_a.row_id.cmp(&hit_b.row_id)));
    Ok(results
        .into_iter()
        .take(limit)
        .map(|(_, hit)| hit)
        .collect())
}

fn cosine(left: &[f32], right: &[f32]) -> f32 {
    let (dot, a, b) = left
        .iter()
        .zip(right)
        .fold((0.0, 0.0, 0.0), |(dot, a, b), (left, right)| {
            (dot + left * right, a + left * left, b + right * right)
        });
    if a > 0.0 && b > 0.0 {
        dot / (a * b).sqrt()
    } else {
        0.0
    }
}
