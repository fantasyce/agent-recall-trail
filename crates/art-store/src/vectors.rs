//! Incremental per-item vector synchronization keyed by
//! `(item_kind, item_id, provider_fingerprint)` + `content_hash`.
//!
//! No global `source_epoch` invalidation: inserting 1 new memory never marks
//! existing vectors stale.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

use art_core::{ArtError, ArtResult, normalize_project_slug};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::{
    db::{map_db, with_write_tx},
    embedding::{EmbeddingProvider, MAX_EMBED_BATCH, encode_f32_le},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VectorReindexResult {
    pub provider_fingerprint: String,
    pub scanned: usize,
    pub embedded: usize,
    pub skipped_fresh: usize,
    pub pruned_orphans: usize,
    pub failed: usize,
}

#[derive(Debug)]
struct IndexableItem {
    kind: &'static str,
    id: String,
    content_hash: String,
    text: String,
}

/// Compute embedding strictly outside any SQLite lock/transaction, then upsert
/// in a short write transaction.
pub fn sync_single_item(
    conn: &Arc<Mutex<Connection>>,
    provider: &dyn EmbeddingProvider,
    item_kind: &str,
    item_id: &str,
    content_hash: &str,
    text: &str,
) -> ArtResult<()> {
    let fp = provider.fingerprint();
    let trimmed: String = text.chars().take(4_000).collect();
    if trimmed.trim().is_empty() {
        return Ok(());
    }
    // CRITICAL: HTTP embedding runs OUTSIDE the mutex and write transaction.
    let vecs = provider.embed(&[trimmed])?;
    let Some(vec) = vecs.into_iter().next() else {
        return Ok(());
    };
    let blob = encode_f32_le(&vec);
    let dims = i64::try_from(vec.len())
        .map_err(|_| ArtError::InvalidInput("vector dims overflow".into()))?;

    let mut guard = conn
        .lock()
        .map_err(|_| ArtError::Internal("store connection mutex poisoned".into()))?;
    with_write_tx(&mut guard, |tx| {
        tx.execute(
            "INSERT INTO vectors(item_kind, item_id, provider_fingerprint, content_hash, dimensions, embedding_blob)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(item_kind, item_id, provider_fingerprint) DO UPDATE SET
               content_hash = excluded.content_hash,
               dimensions = excluded.dimensions,
               embedding_blob = excluded.embedding_blob",
            params![item_kind, item_id, fp.value, content_hash, dims, blob],
        )
        .map_err(map_db)?;
        Ok(())
    })
}

/// Incrementally reindex all missing or changed active items.
pub fn reindex_vectors(
    conn: &Arc<Mutex<Connection>>,
    provider: &dyn EmbeddingProvider,
    project_filter: Option<&str>,
) -> ArtResult<VectorReindexResult> {
    let fp = provider.fingerprint();
    let proj_norm = project_filter.map(normalize_project_slug);

    let (items, existing_hashes, all_active_keys) = {
        let guard = conn
            .lock()
            .map_err(|_| ArtError::Internal("store connection mutex poisoned".into()))?;
        let items = load_active_items(&guard, proj_norm.as_deref())?;
        let all_keys = load_all_active_keys(&guard)?;
        let existing = load_existing_vector_hashes(&guard, &fp.value)?;
        (items, existing, all_keys)
    };

    let scanned = items.len();
    let mut to_embed = Vec::new();
    let mut skipped_fresh = 0usize;
    for item in items {
        if existing_hashes.contains(&(
            item.kind.to_owned(),
            item.id.clone(),
            item.content_hash.clone(),
        )) {
            skipped_fresh += 1;
        } else {
            to_embed.push(item);
        }
    }

    let mut embedded = 0usize;
    let mut failed = 0usize;
    for chunk in to_embed.chunks(MAX_EMBED_BATCH) {
        let texts: Vec<String> = chunk.iter().map(|i| i.text.clone()).collect();
        // CRITICAL: batch embedding runs OUTSIDE any DB lock/transaction.
        let Ok(vecs) = provider.embed(&texts) else {
            failed += chunk.len();
            continue;
        };
        let mut guard = conn
            .lock()
            .map_err(|_| ArtError::Internal("store connection mutex poisoned".into()))?;
        with_write_tx(&mut guard, |tx| {
            for (item, vec) in chunk.iter().zip(vecs.iter()) {
                let blob = encode_f32_le(vec);
                let dims = i64::try_from(vec.len())
                    .map_err(|_| ArtError::InvalidInput("vector dims overflow".into()))?;
                tx.execute(
                    "INSERT INTO vectors(item_kind, item_id, provider_fingerprint, content_hash, dimensions, embedding_blob)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(item_kind, item_id, provider_fingerprint) DO UPDATE SET
                       content_hash = excluded.content_hash,
                       dimensions = excluded.dimensions,
                       embedding_blob = excluded.embedding_blob",
                    params![item.kind, item.id, fp.value, item.content_hash, dims, blob],
                )
                .map_err(map_db)?;
                embedded += 1;
            }
            Ok(())
        })?;
    }

    let pruned_orphans = {
        let mut guard = conn
            .lock()
            .map_err(|_| ArtError::Internal("store connection mutex poisoned".into()))?;
        prune_orphan_vectors(&mut guard, &fp.value, &all_active_keys)?
    };

    Ok(VectorReindexResult {
        provider_fingerprint: fp.value,
        scanned,
        embedded,
        skipped_fresh,
        pruned_orphans,
        failed,
    })
}

/// Report lightweight vector availability for `art_health` / `art_recall`.
pub fn vector_status(conn: &Connection, provider: Option<&dyn EmbeddingProvider>) -> String {
    let Some(provider) = provider else {
        return "unavailable".into();
    };
    let fp = provider.fingerprint();
    let active_total: i64 = (conn
        .query_row(
            "SELECT COUNT(*) FROM memories WHERE status='active'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0))
        + (conn
            .query_row(
                "SELECT COUNT(*) FROM playbook_bullets WHERE status='active'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0))
        + (conn
            .query_row(
                "SELECT COUNT(*) FROM documents WHERE status='active'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0));
    if active_total == 0 {
        return "ready".into();
    }
    let matched: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM vectors WHERE provider_fingerprint = ?1",
            params![fp.value],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if matched > 0 {
        "ready".into()
    } else {
        "needs_reindex".into()
    }
}

fn load_active_items(
    conn: &Connection,
    project_filter: Option<&str>,
) -> ArtResult<Vec<IndexableItem>> {
    let mut items = Vec::new();
    let match_proj = |p: &str| project_filter.is_none_or(|f| f == p);

    {
        let mut stmt = conn
            .prepare("SELECT id, project, title, summary, payload_json, content_hash FROM memories WHERE status='active'")
            .map_err(map_db)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .map_err(map_db)?;
        for row in rows {
            let (id, proj, title, summary, payload_json, hash) = row.map_err(map_db)?;
            if match_proj(&proj) {
                let text: String = format!("{title}\n{summary}\n{payload_json}")
                    .chars()
                    .take(4_000)
                    .collect();
                items.push(IndexableItem {
                    kind: "memory",
                    id,
                    content_hash: hash,
                    text,
                });
            }
        }
    }

    {
        let mut stmt = conn
            .prepare("SELECT id, project, category, content, content_hash FROM playbook_bullets WHERE status='active'")
            .map_err(map_db)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(map_db)?;
        for row in rows {
            let (id, proj, cat, content, hash) = row.map_err(map_db)?;
            if match_proj(&proj) {
                items.push(IndexableItem {
                    kind: "bullet",
                    id,
                    content_hash: hash,
                    text: format!("[{cat}] {content}"),
                });
            }
        }
    }

    {
        let mut stmt = conn
            .prepare("SELECT doc_key, project, title, applicability, markdown, sha256 FROM documents WHERE status='active'")
            .map_err(map_db)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .map_err(map_db)?;
        for row in rows {
            let (id, proj, title, app, md, hash) = row.map_err(map_db)?;
            if match_proj(&proj) {
                let text: String = format!("{title}\n{app}\n{md}")
                    .chars()
                    .take(4_000)
                    .collect();
                items.push(IndexableItem {
                    kind: "doc",
                    id,
                    content_hash: hash,
                    text,
                });
            }
        }
    }

    Ok(items)
}

fn load_all_active_keys(conn: &Connection) -> ArtResult<HashSet<(String, String)>> {
    let mut keys = HashSet::new();
    for (kind, sql) in [
        ("memory", "SELECT id FROM memories WHERE status='active'"),
        (
            "bullet",
            "SELECT id FROM playbook_bullets WHERE status='active'",
        ),
        ("doc", "SELECT doc_key FROM documents WHERE status='active'"),
    ] {
        let mut stmt = conn.prepare(sql).map_err(map_db)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(map_db)?;
        for r in rows {
            keys.insert((kind.to_owned(), r.map_err(map_db)?));
        }
    }
    Ok(keys)
}

fn load_existing_vector_hashes(
    conn: &Connection,
    fp: &str,
) -> ArtResult<HashSet<(String, String, String)>> {
    let mut set = HashSet::new();
    let mut stmt = conn
        .prepare(
            "SELECT item_kind, item_id, content_hash FROM vectors WHERE provider_fingerprint=?1",
        )
        .map_err(map_db)?;
    let rows = stmt
        .query_map(params![fp], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(map_db)?;
    for r in rows {
        set.insert(r.map_err(map_db)?);
    }
    Ok(set)
}

fn prune_orphan_vectors(
    conn: &mut Connection,
    fp: &str,
    active_keys: &HashSet<(String, String)>,
) -> ArtResult<usize> {
    let existing: Vec<(String, String)> = {
        let mut stmt = conn
            .prepare("SELECT item_kind, item_id FROM vectors WHERE provider_fingerprint=?1")
            .map_err(map_db)?;
        stmt.query_map(params![fp], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(map_db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_db)?
    };
    let orphans: Vec<(String, String)> = existing
        .into_iter()
        .filter(|pair| !active_keys.contains(pair))
        .collect();
    if orphans.is_empty() {
        return Ok(0);
    }
    let count = orphans.len();
    with_write_tx(conn, |tx| {
        for (k, id) in &orphans {
            tx.execute(
                "DELETE FROM vectors WHERE item_kind=?1 AND item_id=?2 AND provider_fingerprint=?3",
                params![k, id, fp],
            )
            .map_err(map_db)?;
        }
        Ok(())
    })?;
    Ok(count)
}
