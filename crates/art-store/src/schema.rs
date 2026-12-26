use art_core::ArtResult;
use rusqlite::{Connection, params};

use crate::db::map_db;

pub const SCHEMA_VERSION: u32 = 2;

const DDL: &str = r"
CREATE TABLE IF NOT EXISTS space_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS memories (
    id TEXT PRIMARY KEY,
    space_id TEXT NOT NULL,
    project TEXT NOT NULL DEFAULT 'global',
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    scope_json TEXT NOT NULL,
    sensitivity TEXT NOT NULL DEFAULT 'internal',
    entities_json TEXT NOT NULL DEFAULT '[]',
    anchors_json TEXT NOT NULL DEFAULT '[]',
    writer_client TEXT NOT NULL,
    observed_at TEXT NOT NULL,
    ingested_at TEXT NOT NULL,
    valid_until TEXT,
    revision INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'active',
    superseded_by TEXT,
    content_hash TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_memories_project_status
    ON memories(project, status, ingested_at DESC);

CREATE TABLE IF NOT EXISTS memory_revisions (
    memory_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    payload_json TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    writer_client TEXT NOT NULL,
    reason TEXT,
    changed_at TEXT NOT NULL,
    PRIMARY KEY (memory_id, revision)
);

CREATE TABLE IF NOT EXISTS write_receipts (
    space_id TEXT NOT NULL,
    writer_client TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    operation TEXT NOT NULL,
    target_ref TEXT NOT NULL,
    payload_hash TEXT NOT NULL,
    receipt_id TEXT NOT NULL,
    disposition TEXT NOT NULL,
    reason TEXT,
    created_at TEXT NOT NULL,
    PRIMARY KEY (space_id, writer_client, idempotency_key)
);

CREATE INDEX IF NOT EXISTS idx_write_receipts_rate
    ON write_receipts(space_id, writer_client, created_at);

CREATE TABLE IF NOT EXISTS playbook_bullets (
    id TEXT PRIMARY KEY,
    space_id TEXT NOT NULL,
    project TEXT NOT NULL DEFAULT 'global',
    category TEXT NOT NULL,
    content TEXT NOT NULL,
    helpful_count INTEGER NOT NULL DEFAULT 0,
    harmful_count INTEGER NOT NULL DEFAULT 0,
    anchors_json TEXT NOT NULL DEFAULT '[]',
    writer_client TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    last_verified_at TEXT,
    status TEXT NOT NULL DEFAULT 'active',
    content_hash TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_playbook_project_status
    ON playbook_bullets(project, status);

CREATE TABLE IF NOT EXISTS documents (
    doc_key TEXT PRIMARY KEY,
    space_id TEXT NOT NULL,
    project TEXT NOT NULL DEFAULT 'global',
    title TEXT NOT NULL,
    applicability TEXT NOT NULL,
    markdown TEXT NOT NULL,
    source_refs_json TEXT NOT NULL DEFAULT '[]',
    writer_client TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1,
    sha256 TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active'
);

CREATE INDEX IF NOT EXISTS idx_documents_project_status
    ON documents(project, status);

CREATE TABLE IF NOT EXISTS document_revisions (
    doc_key TEXT NOT NULL REFERENCES documents(doc_key) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    title TEXT NOT NULL,
    applicability TEXT NOT NULL,
    markdown TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    writer_client TEXT NOT NULL,
    changed_at TEXT NOT NULL,
    PRIMARY KEY (doc_key, revision)
);

CREATE TABLE IF NOT EXISTS vectors (
    item_kind TEXT NOT NULL,
    item_id TEXT NOT NULL,
    provider_fingerprint TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    dimensions INTEGER NOT NULL,
    embedding_blob BLOB NOT NULL,
    PRIMARY KEY (item_kind, item_id, provider_fingerprint)
);

CREATE TABLE IF NOT EXISTS relations (
    src_kind TEXT NOT NULL,
    src_id TEXT NOT NULL,
    rel_type TEXT NOT NULL,
    dst_kind TEXT NOT NULL,
    dst_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (src_kind, src_id, rel_type, dst_kind, dst_id)
);

CREATE TABLE IF NOT EXISTS feedback_events (
    id TEXT PRIMARY KEY,
    item_kind TEXT NOT NULL,
    item_id TEXT NOT NULL,
    signal TEXT NOT NULL,
    safe_note TEXT,
    writer_client TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_feedback_item
    ON feedback_events(item_kind, item_id);

CREATE VIRTUAL TABLE IF NOT EXISTS search_fts USING fts5(
    item_kind UNINDEXED,
    item_id UNINDEXED,
    project UNINDEXED,
    title,
    body,
    tokenize = 'unicode61'
);
";

pub fn init_schema(conn: &Connection, space_id: &str) -> ArtResult<()> {
    conn.execute_batch(DDL).map_err(map_db)?;
    conn.execute(
        "INSERT OR IGNORE INTO space_meta(key, value) VALUES (?1, ?2)",
        params!["schema_version", SCHEMA_VERSION.to_string()],
    )
    .map_err(map_db)?;
    conn.execute(
        "INSERT OR IGNORE INTO space_meta(key, value) VALUES (?1, ?2)",
        params!["space_id", space_id],
    )
    .map_err(map_db)?;
    conn.execute(
        "INSERT OR IGNORE INTO space_meta(key, value) VALUES (?1, ?2)",
        params!["auto_memory_enabled", "true"],
    )
    .map_err(map_db)?;
    conn.execute(
        "INSERT OR IGNORE INTO space_meta(key, value) VALUES (?1, ?2)",
        params!["governance_mode", "autonomous_local"],
    )
    .map_err(map_db)?;
    Ok(())
}
