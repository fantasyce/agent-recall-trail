use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex},
};

use art_core::{
    ArtError, ArtPaths, ArtResult, ClientKind, DocKey, FeedbackSignal, MemoryArtifact,
    MemoryPayload, MemoryScope, PlaybookBullet, PlaybookCategory, PlaybookStatus, ProjectSlug,
    RelationType, Sensitivity, SourceAnchor, SpaceId, canonical_json_hash, check_content_safety,
    models::sha256_hex, normalize_entities, normalize_project_slug,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ulid::Ulid;

use crate::{
    db::{check_burst_write_limit, init_database, map_db, with_write_tx},
    embedding::{EmbeddingProvider, OpenAiCompatibleEmbeddingProvider},
    recall::{self, RecallRequest, RecallResponse},
    vectors::{self, VectorReindexResult},
    wiki::sync_wiki,
};

const PLAYBOOK_SOFT_CAP: i64 = 50;

#[derive(Debug, Clone)]
pub struct SpaceStore {
    space_id: SpaceId,
    db_path: PathBuf,
    wiki_dir: PathBuf,
    wiki_lock: PathBuf,
    conn: Arc<Mutex<Connection>>,
    aliases: BTreeMap<String, String>,
    embedding_provider: Option<Arc<dyn EmbeddingProvider>>,
}

#[derive(Debug, Clone)]
pub struct RememberRequest {
    pub title: String,
    pub summary: String,
    pub project: String,
    pub payload: MemoryPayload,
    pub scope: MemoryScope,
    pub sensitivity: Sensitivity,
    pub entities: Vec<String>,
    pub anchors: Vec<SourceAnchor>,
    pub writer_client: ClientKind,
    pub observed_at: Option<DateTime<Utc>>,
    pub valid_until: Option<DateTime<Utc>>,
    pub memory_id: Option<String>,
    pub expected_revision: Option<u32>,
    pub idempotency_key: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RememberResult {
    pub memory_id: String,
    pub memory_ref: String,
    pub revision: u32,
    pub disposition: String,
    pub reason: String,
    pub replayed: bool,
    pub receipt_id: String,
    pub content_hash: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybookOp {
    Add,
    Refine,
    Deprecate,
    Reactivate,
}

#[derive(Debug, Clone)]
pub struct PlaybookMutateRequest {
    pub op: PlaybookOp,
    pub project: String,
    pub bullet_id: Option<String>,
    pub category: Option<PlaybookCategory>,
    pub content: Option<String>,
    pub anchors: Vec<SourceAnchor>,
    pub expected_revision: Option<u32>,
    pub writer_client: ClientKind,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybookMutateResult {
    pub bullet_id: String,
    pub revision: u32,
    pub status: String,
    pub project: String,
    pub replayed: bool,
    pub receipt_id: String,
    pub consolidation_recommended: bool,
}

#[derive(Debug, Clone)]
pub struct DocPublishRequest {
    pub doc_key: String,
    pub project: String,
    pub title: String,
    pub applicability: String,
    pub markdown: String,
    pub source_refs: Vec<String>,
    pub expected_revision: Option<u32>,
    pub writer_client: ClientKind,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocPublishResult {
    pub doc_key: String,
    pub revision: u32,
    pub sha256: String,
    pub replayed: bool,
    pub receipt_id: String,
}

#[derive(Debug, Clone)]
pub struct FeedbackRequest {
    pub subject_ref: String,
    pub signal: FeedbackSignal,
    pub safe_note: Option<String>,
    pub writer_client: ClientKind,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedbackResult {
    pub feedback_id: String,
    pub subject_ref: String,
    pub signal: String,
    pub replayed: bool,
    pub receipt_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelationInput {
    pub from_memory_id: String,
    pub relation_type: RelationType,
    pub to_memory_id: String,
}

#[derive(Debug, Clone)]
pub struct ConsolidateRequest {
    pub project: Option<String>,
    pub apply: bool,
    pub add_relations: Vec<RelationInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsolidateResult {
    pub apply: bool,
    pub deduplicated_memories: usize,
    pub archived_expired_memories: usize,
    pub deprecated_bullets: usize,
    pub relations_added: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadResult {
    pub subject_ref: String,
    pub item_kind: String,
    pub data: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceHealth {
    pub space_id: String,
    pub integrity_ok: bool,
    pub memory_count: i64,
    pub bullet_count: i64,
    pub doc_count: i64,
    pub vector_status: String,
    pub auto_memory_enabled: bool,
    pub governance_mode: String,
}

impl SpaceStore {
    pub fn open(paths: &ArtPaths, space_id: SpaceId) -> ArtResult<Self> {
        let db_path = paths.space_db(&space_id);
        let wiki_dir = paths.space_wiki_dir(&space_id);
        let wiki_lock = paths.space_wiki_lock(&space_id);
        let conn = init_database(&db_path, space_id.as_str())?;
        let aliases = load_project_aliases(&paths.config_file());
        let embedding_provider = OpenAiCompatibleEmbeddingProvider::load(&paths.embedding_config())
            .ok()
            .map(|p| Arc::new(p) as Arc<dyn EmbeddingProvider>);
        Ok(Self {
            space_id,
            db_path,
            wiki_dir,
            wiki_lock,
            conn: Arc::new(Mutex::new(conn)),
            aliases,
            embedding_provider,
        })
    }

    #[must_use]
    pub fn with_aliases(mut self, aliases: BTreeMap<String, String>) -> Self {
        self.aliases = aliases;
        self
    }

    #[must_use]
    pub fn with_embedding_provider(mut self, provider: Arc<dyn EmbeddingProvider>) -> Self {
        self.embedding_provider = Some(provider);
        self
    }

    pub fn has_embedding_provider(&self) -> bool {
        self.embedding_provider.is_some()
    }

    pub fn reindex_vectors(&self, project: Option<&str>) -> ArtResult<VectorReindexResult> {
        let Some(provider) = self.embedding_provider.as_deref() else {
            return Err(ArtError::InvalidInput(
                "embedding_endpoint_not_configured".into(),
            ));
        };
        vectors::reindex_vectors(&self.conn, provider, project)
    }

    pub fn space_id(&self) -> &SpaceId {
        &self.space_id
    }

    pub fn db_path(&self) -> &PathBuf {
        &self.db_path
    }

    pub fn wiki_dir(&self) -> &PathBuf {
        &self.wiki_dir
    }

    pub fn recall(&self, req: &RecallRequest<'_>) -> ArtResult<RecallResponse> {
        let guard = self.lock_conn()?;
        recall::recall(&guard, req, self.embedding_provider.as_deref())
    }

    pub fn aliases(&self) -> &BTreeMap<String, String> {
        &self.aliases
    }

    pub fn remember(&self, req: RememberRequest) -> ArtResult<RememberResult> {
        check_content_safety(&req.title)?;
        check_content_safety(&req.summary)?;
        req.payload.validate()?;
        if (req.memory_id.is_some()) != (req.expected_revision.is_some()) {
            return Err(ArtError::InvalidInput(
                "memory_id and expected_revision must be provided together".into(),
            ));
        }
        if req.idempotency_key.trim().is_empty() {
            return Err(ArtError::InvalidInput("idempotency_key is required".into()));
        }
        let project = normalize_project_slug(&req.project);
        let project_slug = ProjectSlug::parse(&project)?;
        let payload_json =
            serde_json::to_string(&req.payload).map_err(|e| ArtError::Internal(e.to_string()))?;
        let scope_json =
            serde_json::to_string(&req.scope).map_err(|e| ArtError::Internal(e.to_string()))?;
        let anchors_json =
            serde_json::to_string(&req.anchors).map_err(|e| ArtError::Internal(e.to_string()))?;
        let entities = normalize_entities(req.entities, &format!("{} {}", req.title, req.summary));
        let entities_json =
            serde_json::to_string(&entities).map_err(|e| ArtError::Internal(e.to_string()))?;
        let content_hash = canonical_json_hash(
            &serde_json::to_value(&req.payload).map_err(|e| ArtError::Internal(e.to_string()))?,
        );
        let payload_hash = canonical_json_hash(&json!({
            "title": req.title,
            "summary": req.summary,
            "project": project_slug.as_str(),
            "payload_hash": content_hash,
            "memory_id": req.memory_id,
            "expected_revision": req.expected_revision,
        }));
        let now = Utc::now();
        let observed = req.observed_at.unwrap_or(now);

        let embed_text = format!("{}\n{}\n{}", req.title, req.summary, payload_json);
        let result = {
            let mut guard = self.lock_conn()?;
            with_write_tx(&mut guard, |tx| {
                if let Some(replayed) = lookup_receipt(
                    tx,
                    self.space_id.as_str(),
                    req.writer_client.as_str(),
                    &req.idempotency_key,
                    &payload_hash,
                )? {
                    let (mid, rev) = parse_memory_ref(&replayed.target_ref)?;
                    return Ok(RememberResult {
                        memory_id: mid,
                        memory_ref: replayed.target_ref,
                        revision: rev,
                        disposition: "duplicate".into(),
                        reason: "idempotency_replay".into(),
                        replayed: true,
                        receipt_id: replayed.receipt_id,
                        content_hash: content_hash.clone(),
                    });
                }

                let since = (now - ChronoDuration::seconds(60)).to_rfc3339();
                check_burst_write_limit(
                    tx,
                    self.space_id.as_str(),
                    req.writer_client.as_str(),
                    &since,
                )?;

                let receipt_id = format!("artr_{}", Ulid::new());
                if let (Some(mid), Some(exp_rev)) =
                    (req.memory_id.as_deref(), req.expected_revision)
                {
                    let current_rev: Option<u32> = tx
                        .query_row(
                            "SELECT revision FROM memories WHERE id = ?1",
                            params![mid],
                            |row| row.get(0),
                        )
                        .optional()
                        .map_err(map_db)?;
                    let Some(cur) = current_rev else {
                        return Err(ArtError::NotFound);
                    };
                    if cur != exp_rev {
                        return Err(ArtError::RevisionConflict(format!(
                            "expected revision {exp_rev} for {mid}, found {cur}"
                        )));
                    }
                    let next_rev = cur + 1;
                    tx.execute(
                    "UPDATE memories SET title=?1, summary=?2, payload_json=?3, entities_json=?4, anchors_json=?5,
                     writer_client=?6, ingested_at=?7, revision=?8, content_hash=?9, status='active'
                     WHERE id=?10",
                    params![
                        req.title,
                        req.summary,
                        payload_json,
                        entities_json,
                        anchors_json,
                        req.writer_client.as_str(),
                        now.to_rfc3339(),
                        next_rev,
                        content_hash,
                        mid,
                    ],
                )
                .map_err(map_db)?;
                    tx.execute(
                    "INSERT INTO memory_revisions(memory_id, revision, payload_json, content_hash, writer_client, reason, changed_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![
                        mid,
                        next_rev,
                        payload_json,
                        content_hash,
                        req.writer_client.as_str(),
                        req.reason.as_deref().unwrap_or("revision"),
                        now.to_rfc3339(),
                    ],
                )
                .map_err(map_db)?;
                    update_fts(
                        tx,
                        "memory",
                        mid,
                        project_slug.as_str(),
                        &req.title,
                        &req.summary,
                    )?;
                    let mref = format!("memory:{mid}@{next_rev}");
                    insert_receipt(
                        tx,
                        self.space_id.as_str(),
                        req.writer_client.as_str(),
                        &req.idempotency_key,
                        "revision",
                        &mref,
                        &payload_hash,
                        &receipt_id,
                        "activated",
                        "revised",
                        &now.to_rfc3339(),
                    )?;
                    return Ok(RememberResult {
                        memory_id: mid.to_owned(),
                        memory_ref: mref,
                        revision: next_rev,
                        disposition: "activated".into(),
                        reason: "revised".into(),
                        replayed: false,
                        receipt_id,
                        content_hash: content_hash.clone(),
                    });
                }

                // New memory (auto-supersede exact same title + project).
                let memory_id = MemoryArtifact::new_id();
                let old_ids: Vec<String> = {
                    let mut stmt = tx
                    .prepare(
                        "SELECT id FROM memories WHERE project = ?1 AND lower(title) = lower(?2) AND status = 'active'",
                    )
                    .map_err(map_db)?;
                    stmt.query_map(params![project_slug.as_str(), req.title], |r| r.get(0))
                        .map_err(map_db)?
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(map_db)?
                };
                for old in &old_ids {
                    tx.execute(
                        "UPDATE memories SET status='superseded', superseded_by=?1 WHERE id=?2",
                        params![memory_id, old],
                    )
                    .map_err(map_db)?;
                    delete_fts(tx, "memory", old)?;
                    tx.execute(
                    "INSERT OR IGNORE INTO relations(src_kind, src_id, rel_type, dst_kind, dst_id, created_at)
                     VALUES ('memory', ?1, 'supersedes', 'memory', ?2, ?3)",
                    params![memory_id, old, now.to_rfc3339()],
                )
                .map_err(map_db)?;
                }

                tx.execute(
                "INSERT INTO memories(id, space_id, project, kind, title, summary, payload_json, scope_json, sensitivity,
                 entities_json, anchors_json, writer_client, observed_at, ingested_at, valid_until, revision, status, content_hash)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,1,'active',?16)",
                params![
                    memory_id,
                    self.space_id.as_str(),
                    project_slug.as_str(),
                    req.payload.kind_name(),
                    req.title,
                    req.summary,
                    payload_json,
                    scope_json,
                    match req.sensitivity {
                        Sensitivity::Private => "private",
                        Sensitivity::Internal => "internal",
                        Sensitivity::Public => "public",
                    },
                    entities_json,
                    anchors_json,
                    req.writer_client.as_str(),
                    observed.to_rfc3339(),
                    now.to_rfc3339(),
                    req.valid_until.map(|d| d.to_rfc3339()),
                    content_hash,
                ],
            )
            .map_err(map_db)?;
                tx.execute(
                "INSERT INTO memory_revisions(memory_id, revision, payload_json, content_hash, writer_client, reason, changed_at)
                 VALUES (?1,1,?2,?3,?4,'capture',?5)",
                params![
                    memory_id,
                    payload_json,
                    content_hash,
                    req.writer_client.as_str(),
                    now.to_rfc3339(),
                ],
            )
            .map_err(map_db)?;
                update_fts(
                    tx,
                    "memory",
                    &memory_id,
                    project_slug.as_str(),
                    &req.title,
                    &req.summary,
                )?;
                let mref = format!("memory:{memory_id}@1");
                insert_receipt(
                    tx,
                    self.space_id.as_str(),
                    req.writer_client.as_str(),
                    &req.idempotency_key,
                    "capture",
                    &mref,
                    &payload_hash,
                    &receipt_id,
                    "activated",
                    "autonomous_local_activated",
                    &now.to_rfc3339(),
                )?;
                Ok(RememberResult {
                    memory_id,
                    memory_ref: mref,
                    revision: 1,
                    disposition: "activated".into(),
                    reason: "autonomous_local_activated".into(),
                    replayed: false,
                    receipt_id,
                    content_hash: content_hash.clone(),
                })
            })
        }?;

        // Best-effort post-commit incremental embedding strictly OUTSIDE write tx.
        if !result.replayed
            && let Some(provider) = self.embedding_provider.as_deref()
        {
            let _ = vectors::sync_single_item(
                &self.conn,
                provider,
                "memory",
                &result.memory_id,
                &result.content_hash,
                &embed_text,
            );
        }
        Ok(result)
    }

    #[allow(clippy::needless_pass_by_value)]
    pub fn playbook_mutate(&self, req: PlaybookMutateRequest) -> ArtResult<PlaybookMutateResult> {
        if let Some(text) = req.content.as_deref() {
            check_content_safety(text)?;
            if text.trim().is_empty() || text.chars().count() > 300 {
                return Err(ArtError::InvalidInput(
                    "playbook bullet content must be 1..=300 chars".into(),
                ));
            }
        }
        if req.idempotency_key.trim().is_empty() {
            return Err(ArtError::InvalidInput("idempotency_key is required".into()));
        }
        let project = ProjectSlug::parse(&normalize_project_slug(&req.project))?;
        let anchors_json =
            serde_json::to_string(&req.anchors).map_err(|e| ArtError::Internal(e.to_string()))?;
        let payload_hash = canonical_json_hash(&json!({
            "op": req.op,
            "project": project.as_str(),
            "bullet_id": req.bullet_id,
            "category": req.category.map(PlaybookCategory::as_str),
            "content": req.content,
            "expected_revision": req.expected_revision,
        }));
        let now = Utc::now().to_rfc3339();

        let (result, should_sync) = {
            let mut guard = self.lock_conn()?;
            with_write_tx(&mut guard, |tx| {
                if let Some(replayed) = lookup_receipt(
                    tx,
                    self.space_id.as_str(),
                    req.writer_client.as_str(),
                    &req.idempotency_key,
                    &payload_hash,
                )? {
                    let bid = replayed
                        .target_ref
                        .strip_prefix("bullet:")
                        .unwrap_or(&replayed.target_ref)
                        .to_owned();
                    let active_count = count_active_bullets(tx, project.as_str())?;
                    return Ok((
                        PlaybookMutateResult {
                            bullet_id: bid,
                            revision: 0,
                            status: replayed.disposition,
                            project: project.as_str().to_owned(),
                            replayed: true,
                            receipt_id: replayed.receipt_id,
                            consolidation_recommended: active_count > PLAYBOOK_SOFT_CAP,
                        },
                        false,
                    ));
                }

                let since = (Utc::now() - ChronoDuration::seconds(60)).to_rfc3339();
                check_burst_write_limit(
                    tx,
                    self.space_id.as_str(),
                    req.writer_client.as_str(),
                    &since,
                )?;
                let receipt_id = format!("artr_{}", Ulid::new());

                let (bid, rev, status_str) = match req.op {
                    PlaybookOp::Add => {
                        let cat = req.category.unwrap_or(PlaybookCategory::Rule);
                        let content = req.content.clone().ok_or_else(|| {
                            ArtError::InvalidInput("content is required for add".into())
                        })?;
                        let bid = PlaybookBullet::new_id();
                        let chash = sha256_hex(&content);
                        tx.execute(
                            "INSERT INTO playbook_bullets(id, space_id, project, category, content, helpful_count, harmful_count,
                             anchors_json, writer_client, revision, created_at, updated_at, last_verified_at, status, content_hash)
                             VALUES (?1,?2,?3,?4,?5,0,0,?6,?7,1,?8,?8,?8,'active',?9)",
                            params![
                                bid,
                                self.space_id.as_str(),
                                project.as_str(),
                                cat.as_str(),
                                content,
                                anchors_json,
                                req.writer_client.as_str(),
                                now,
                                chash,
                            ],
                        )
                        .map_err(map_db)?;
                        update_fts(tx, "bullet", &bid, project.as_str(), cat.as_str(), &content)?;
                        (bid, 1u32, "active".to_owned())
                    }
                    PlaybookOp::Refine | PlaybookOp::Deprecate | PlaybookOp::Reactivate => {
                        let bid = req.bullet_id.clone().ok_or_else(|| {
                            ArtError::InvalidInput("bullet_id is required".into())
                        })?;
                        let exp = req.expected_revision.ok_or_else(|| {
                            ArtError::InvalidInput(
                                "expected_revision is required for CAS update".into(),
                            )
                        })?;
                        let row: Option<(u32, String, String, String)> = tx
                            .query_row(
                                "SELECT revision, project, category, content FROM playbook_bullets WHERE id = ?1",
                                params![bid],
                                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                            )
                            .optional()
                            .map_err(map_db)?;
                        let Some((cur_rev, cur_proj, cur_cat, cur_content)) = row else {
                            return Err(ArtError::NotFound);
                        };
                        if cur_rev != exp {
                            return Err(ArtError::RevisionConflict(format!(
                                "expected revision {exp} for {bid}, found {cur_rev}"
                            )));
                        }
                        let next_rev = cur_rev + 1;
                        let new_content = req.content.clone().unwrap_or(cur_content);
                        let new_cat = req.category.map_or(cur_cat, |c| c.as_str().to_owned());
                        let new_status = match req.op {
                            PlaybookOp::Deprecate => PlaybookStatus::Deprecated.as_str(),
                            _ => PlaybookStatus::Active.as_str(),
                        };
                        let chash = sha256_hex(&new_content);
                        tx.execute(
                            "UPDATE playbook_bullets SET category=?1, content=?2, anchors_json=?3, writer_client=?4,
                             revision=?5, updated_at=?6, status=?7, content_hash=?8 WHERE id=?9",
                            params![
                                new_cat,
                                new_content,
                                anchors_json,
                                req.writer_client.as_str(),
                                next_rev,
                                now,
                                new_status,
                                chash,
                                bid,
                            ],
                        )
                        .map_err(map_db)?;
                        if new_status == "active" {
                            update_fts(tx, "bullet", &bid, &cur_proj, &new_cat, &new_content)?;
                        } else {
                            delete_fts(tx, "bullet", &bid)?;
                        }
                        (bid, next_rev, new_status.to_owned())
                    }
                };

                insert_receipt(
                    tx,
                    self.space_id.as_str(),
                    req.writer_client.as_str(),
                    &req.idempotency_key,
                    "playbook",
                    &format!("bullet:{bid}"),
                    &payload_hash,
                    &receipt_id,
                    &status_str,
                    "ok",
                    &now,
                )?;
                let active_count = count_active_bullets(tx, project.as_str())?;
                Ok((
                    PlaybookMutateResult {
                        bullet_id: bid,
                        revision: rev,
                        status: status_str,
                        project: project.as_str().to_owned(),
                        replayed: false,
                        receipt_id,
                        consolidation_recommended: active_count > PLAYBOOK_SOFT_CAP,
                    },
                    true,
                ))
            })?
        };

        if should_sync {
            {
                let guard = self.lock_conn()?;
                sync_wiki(&guard, &self.wiki_dir, &self.wiki_lock)?;
            }
            if let Some(provider) = self.embedding_provider.as_deref()
                && let Some(content) = req.content.as_deref()
            {
                let cat = req.category.map_or("rule", PlaybookCategory::as_str);
                let _ = vectors::sync_single_item(
                    &self.conn,
                    provider,
                    "bullet",
                    &result.bullet_id,
                    &sha256_hex(content),
                    &format!("[{cat}] {content}"),
                );
            }
        }
        Ok(result)
    }

    #[allow(clippy::needless_pass_by_value)]
    pub fn publish_document(&self, req: DocPublishRequest) -> ArtResult<DocPublishResult> {
        check_content_safety(&req.title)?;
        check_content_safety(&req.applicability)?;
        check_content_safety(&req.markdown)?;
        if req.idempotency_key.trim().is_empty() {
            return Err(ArtError::InvalidInput("idempotency_key is required".into()));
        }
        let doc_key = DocKey::parse(&req.doc_key)?;
        let project = ProjectSlug::parse(&normalize_project_slug(&req.project))?;
        let sha256 = sha256_hex(&req.markdown);
        let refs_json = serde_json::to_string(&req.source_refs)
            .map_err(|e| ArtError::Internal(e.to_string()))?;
        let payload_hash = canonical_json_hash(&json!({
            "doc_key": doc_key.as_str(),
            "project": project.as_str(),
            "title": req.title,
            "sha256": sha256,
            "expected_revision": req.expected_revision,
        }));
        let now = Utc::now().to_rfc3339();

        let (result, should_sync) = {
            let mut guard = self.lock_conn()?;
            with_write_tx(&mut guard, |tx| {
                if let Some(replayed) = lookup_receipt(
                    tx,
                    self.space_id.as_str(),
                    req.writer_client.as_str(),
                    &req.idempotency_key,
                    &payload_hash,
                )? {
                    return Ok((
                        DocPublishResult {
                            doc_key: doc_key.as_str().to_owned(),
                            revision: 0,
                            sha256: sha256.clone(),
                            replayed: true,
                            receipt_id: replayed.receipt_id,
                        },
                        false,
                    ));
                }

                let since = (Utc::now() - ChronoDuration::seconds(60)).to_rfc3339();
                check_burst_write_limit(
                    tx,
                    self.space_id.as_str(),
                    req.writer_client.as_str(),
                    &since,
                )?;
                let current_rev: Option<u32> = tx
                    .query_row(
                        "SELECT revision FROM documents WHERE doc_key = ?1",
                        params![doc_key.as_str()],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(map_db)?;
                if let (Some(exp), Some(cur)) = (req.expected_revision, current_rev)
                    && exp != cur
                {
                    return Err(ArtError::RevisionConflict(format!(
                        "expected revision {exp} for doc {}, found {cur}",
                        doc_key.as_str()
                    )));
                }
                let next_rev = current_rev.unwrap_or(0) + 1;
                if current_rev.is_some() {
                    tx.execute(
                        "UPDATE documents SET project=?1, title=?2, applicability=?3, markdown=?4, source_refs_json=?5,
                         writer_client=?6, revision=?7, sha256=?8, updated_at=?9, status='active' WHERE doc_key=?10",
                        params![
                            project.as_str(),
                            req.title,
                            req.applicability,
                            req.markdown,
                            refs_json,
                            req.writer_client.as_str(),
                            next_rev,
                            sha256,
                            now,
                            doc_key.as_str(),
                        ],
                    )
                    .map_err(map_db)?;
                } else {
                    tx.execute(
                        "INSERT INTO documents(doc_key, space_id, project, title, applicability, markdown, source_refs_json,
                         writer_client, revision, sha256, updated_at, status)
                         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,1,?9,?10,'active')",
                        params![
                            doc_key.as_str(),
                            self.space_id.as_str(),
                            project.as_str(),
                            req.title,
                            req.applicability,
                            req.markdown,
                            refs_json,
                            req.writer_client.as_str(),
                            sha256,
                            now,
                        ],
                    )
                    .map_err(map_db)?;
                }
                tx.execute(
                    "INSERT INTO document_revisions(doc_key, revision, title, applicability, markdown, sha256, writer_client, changed_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                    params![
                        doc_key.as_str(),
                        next_rev,
                        req.title,
                        req.applicability,
                        req.markdown,
                        sha256,
                        req.writer_client.as_str(),
                        now,
                    ],
                )
                .map_err(map_db)?;
                let body = format!("{}\n{}", req.applicability, req.markdown);
                update_fts(
                    tx,
                    "doc",
                    doc_key.as_str(),
                    project.as_str(),
                    &req.title,
                    &body,
                )?;
                let receipt_id = format!("artr_{}", Ulid::new());
                insert_receipt(
                    tx,
                    self.space_id.as_str(),
                    req.writer_client.as_str(),
                    &req.idempotency_key,
                    "doc_publish",
                    &format!("doc:{}", doc_key.as_str()),
                    &payload_hash,
                    &receipt_id,
                    "published",
                    "ok",
                    &now,
                )?;
                Ok((
                    DocPublishResult {
                        doc_key: doc_key.as_str().to_owned(),
                        revision: next_rev,
                        sha256: sha256.clone(),
                        replayed: false,
                        receipt_id,
                    },
                    true,
                ))
            })?
        };

        if should_sync {
            {
                let guard = self.lock_conn()?;
                sync_wiki(&guard, &self.wiki_dir, &self.wiki_lock)?;
            }
            if let Some(provider) = self.embedding_provider.as_deref() {
                let text = format!("{}\n{}\n{}", req.title, req.applicability, req.markdown);
                let _ = vectors::sync_single_item(
                    &self.conn,
                    provider,
                    "doc",
                    &result.doc_key,
                    &result.sha256,
                    &text,
                );
            }
        }
        Ok(result)
    }

    #[allow(clippy::needless_pass_by_value)]
    pub fn record_feedback(&self, req: FeedbackRequest) -> ArtResult<FeedbackResult> {
        if let Some(note) = req.safe_note.as_deref() {
            check_content_safety(note)?;
        }
        if req.idempotency_key.trim().is_empty() {
            return Err(ArtError::InvalidInput("idempotency_key is required".into()));
        }
        let (item_kind, item_id) = parse_subject_ref_for_feedback(&req.subject_ref)?;
        let payload_hash = canonical_json_hash(&json!({
            "subject_ref": req.subject_ref,
            "signal": req.signal.as_str(),
            "safe_note": req.safe_note,
        }));
        let now = Utc::now().to_rfc3339();

        let (result, sync_needed) = {
            let mut guard = self.lock_conn()?;
            with_write_tx(&mut guard, |tx| {
                if let Some(replayed) = lookup_receipt(
                    tx,
                    self.space_id.as_str(),
                    req.writer_client.as_str(),
                    &req.idempotency_key,
                    &payload_hash,
                )? {
                    return Ok((
                        FeedbackResult {
                            feedback_id: replayed.receipt_id.clone(),
                            subject_ref: req.subject_ref.clone(),
                            signal: req.signal.as_str().to_owned(),
                            replayed: true,
                            receipt_id: replayed.receipt_id,
                        },
                        false,
                    ));
                }
                let fb_id = format!("artf_{}", Ulid::new());
                tx.execute(
                    "INSERT INTO feedback_events(id, item_kind, item_id, signal, safe_note, writer_client, idempotency_key, created_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                    params![
                        fb_id,
                        item_kind,
                        item_id,
                        req.signal.as_str(),
                        req.safe_note,
                        req.writer_client.as_str(),
                        req.idempotency_key,
                        now,
                    ],
                )
                .map_err(map_db)?;

                let mut bullet_touched = false;
                if item_kind == "bullet" {
                    if req.signal.is_positive() {
                        tx.execute(
                            "UPDATE playbook_bullets SET helpful_count = helpful_count + 1, last_verified_at = ?1 WHERE id = ?2",
                            params![now, item_id],
                        )
                        .map_err(map_db)?;
                        bullet_touched = true;
                    } else if req.signal.is_negative() {
                        tx.execute(
                            "UPDATE playbook_bullets SET harmful_count = harmful_count + 1,
                             status = CASE WHEN harmful_count + 1 >= helpful_count + 2 THEN 'deprecated' ELSE status END
                             WHERE id = ?1",
                            params![item_id],
                        )
                        .map_err(map_db)?;
                        let new_status: Option<String> = tx
                            .query_row(
                                "SELECT status FROM playbook_bullets WHERE id = ?1",
                                params![item_id],
                                |r| r.get(0),
                            )
                            .optional()
                            .map_err(map_db)?;
                        if new_status.as_deref() == Some("deprecated") {
                            delete_fts(tx, "bullet", &item_id)?;
                        }
                        bullet_touched = true;
                    }
                }

                insert_receipt(
                    tx,
                    self.space_id.as_str(),
                    req.writer_client.as_str(),
                    &req.idempotency_key,
                    "feedback",
                    &req.subject_ref,
                    &payload_hash,
                    &fb_id,
                    "recorded",
                    "ok",
                    &now,
                )?;
                Ok((
                    FeedbackResult {
                        feedback_id: fb_id.clone(),
                        subject_ref: req.subject_ref.clone(),
                        signal: req.signal.as_str().to_owned(),
                        replayed: false,
                        receipt_id: fb_id,
                    },
                    bullet_touched,
                ))
            })?
        };

        if sync_needed {
            let guard = self.lock_conn()?;
            sync_wiki(&guard, &self.wiki_dir, &self.wiki_lock)?;
        }
        Ok(result)
    }

    #[allow(clippy::type_complexity)]
    pub fn read_subject(&self, subject_ref: &str, include_anchors: bool) -> ArtResult<ReadResult> {
        let guard = self.lock_conn()?;
        if let Some(rest) = subject_ref.strip_prefix("memory:") {
            let (id, rev_str) = rest.rsplit_once('@').ok_or_else(|| {
                ArtError::InvalidInput("memory reference must include @<revision>".into())
            })?;
            let rev: u32 = rev_str
                .parse()
                .map_err(|_| ArtError::InvalidInput("invalid memory revision".into()))?;
            let row: Option<(String, String, String, String, String, String, String, String, String, u32, String, Option<String>)> = guard
                .query_row(
                    "SELECT project, kind, title, summary, payload_json, entities_json, anchors_json, writer_client, ingested_at, revision, status, superseded_by
                     FROM memories WHERE id = ?1",
                    params![id],
                    |r| {
                        Ok((
                            r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?,
                            r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?,
                        ))
                    },
                )
                .optional()
                .map_err(map_db)?;
            let Some((
                proj,
                kind,
                title,
                summary,
                payload_json,
                ent_json,
                anc_json,
                client,
                ingested,
                cur_rev,
                status,
                superseded_by,
            )) = row
            else {
                return Err(ArtError::NotFound);
            };
            let rev_payload: Option<(String, String)> = guard
                .query_row(
                    "SELECT payload_json, content_hash FROM memory_revisions WHERE memory_id = ?1 AND revision = ?2",
                    params![id, rev],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(map_db)?;
            let (use_payload, content_hash) = match rev_payload {
                Some(pair) => pair,
                None if rev == cur_rev => (payload_json, String::new()),
                None => return Err(ArtError::NotFound),
            };
            let payload_val: Value = serde_json::from_str(&use_payload).unwrap_or(Value::Null);
            let entities: Value = serde_json::from_str(&ent_json).unwrap_or_else(|_| json!([]));
            let mut data = json!({
                "id": id,
                "project": proj,
                "kind": kind,
                "title": title,
                "summary": summary,
                "payload": payload_val,
                "entities": entities,
                "writer_client": client,
                "ingested_at": ingested,
                "revision": rev,
                "current_revision": cur_rev,
                "content_hash": content_hash,
                "status": status,
                "superseded_by": superseded_by,
            });
            if include_anchors {
                data["anchors"] = serde_json::from_str(&anc_json).unwrap_or_else(|_| json!([]));
            }
            return Ok(ReadResult {
                subject_ref: subject_ref.to_owned(),
                item_kind: "memory".into(),
                data,
            });
        }
        if let Some(id) = subject_ref.strip_prefix("bullet:") {
            let row: Option<(String, String, String, i64, i64, String, String, u32, String)> = guard
                .query_row(
                    "SELECT project, category, content, helpful_count, harmful_count, anchors_json, writer_client, revision, status
                     FROM playbook_bullets WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
                )
                .optional()
                .map_err(map_db)?;
            let Some((proj, cat, content, helpful, harmful, anc_json, client, rev, status)) = row
            else {
                return Err(ArtError::NotFound);
            };
            let mut data = json!({
                "id": id,
                "project": proj,
                "category": cat,
                "content": content,
                "helpful_count": helpful,
                "harmful_count": harmful,
                "writer_client": client,
                "revision": rev,
                "status": status,
            });
            if include_anchors {
                data["anchors"] = serde_json::from_str(&anc_json).unwrap_or_else(|_| json!([]));
            }
            return Ok(ReadResult {
                subject_ref: subject_ref.to_owned(),
                item_kind: "bullet".into(),
                data,
            });
        }
        if let Some(key) = subject_ref
            .strip_prefix("doc:")
            .or_else(|| subject_ref.strip_prefix("knowledge:"))
        {
            let row: Option<(String, String, String, String, String, u32, String, String, String)> = guard
                .query_row(
                    "SELECT project, title, applicability, markdown, source_refs_json, revision, sha256, updated_at, status
                     FROM documents WHERE doc_key = ?1",
                    params![key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
                )
                .optional()
                .map_err(map_db)?;
            let Some((proj, title, app, md, refs_json, rev, sha, updated, status)) = row else {
                return Err(ArtError::NotFound);
            };
            return Ok(ReadResult {
                subject_ref: subject_ref.to_owned(),
                item_kind: "doc".into(),
                data: json!({
                    "doc_key": key,
                    "project": proj,
                    "title": title,
                    "applicability": app,
                    "markdown": md,
                    "source_refs": serde_json::from_str::<Value>(&refs_json).unwrap_or_else(|_| json!([])),
                    "revision": rev,
                    "sha256": sha,
                    "updated_at": updated,
                    "status": status,
                }),
            });
        }
        Err(ArtError::InvalidInput(
            "subject_ref must start with memory:, bullet:, doc:, or knowledge:".into(),
        ))
    }

    /// Single deterministic consolidation kernel shared by MCP `art_consolidate`,
    /// Legacy `art_memory_consolidate`, and CLI `art dream`.
    #[allow(clippy::needless_pass_by_value)]
    pub fn consolidate(&self, req: ConsolidateRequest) -> ArtResult<ConsolidateResult> {
        let now = Utc::now().to_rfc3339();
        let proj_filter = req.project.as_deref().map(normalize_project_slug);
        let (result, should_sync) = {
            let mut guard = self.lock_conn()?;
            with_write_tx(&mut guard, |tx| {
                let mut archived = 0usize;
                let mut deduped = 0usize;
                let mut deprecated = 0usize;
                let mut rels_added = 0usize;

                // 1. Archive expired memories.
                let expired: Vec<String> = {
                    let mut stmt = tx
                        .prepare("SELECT id FROM memories WHERE status='active' AND valid_until IS NOT NULL AND valid_until < ?1")
                        .map_err(map_db)?;
                    stmt.query_map(params![now], |r| r.get(0))
                        .map_err(map_db)?
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(map_db)?
                };
                archived += expired.len();
                if req.apply {
                    for id in expired {
                        tx.execute(
                            "UPDATE memories SET status='archived' WHERE id=?1",
                            params![id],
                        )
                        .map_err(map_db)?;
                        delete_fts(tx, "memory", &id)?;
                    }
                }

                // 2. Deduplicate active memories sharing (project, lower(title)).
                let mut seen: HashMap<(String, String), String> = HashMap::new();
                let mems: Vec<(String, String, String)> = {
                    let mut stmt = tx
                        .prepare("SELECT id, project, lower(title) FROM memories WHERE status='active' ORDER BY ingested_at DESC")
                        .map_err(map_db)?;
                    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                        .map_err(map_db)?
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(map_db)?
                };
                for (id, proj, title_l) in mems {
                    if proj_filter.as_deref().is_some_and(|p| p != proj) {
                        continue;
                    }
                    if let Some(keeper) = seen.get(&(proj.clone(), title_l.clone())) {
                        deduped += 1;
                        if req.apply {
                            tx.execute(
                                "UPDATE memories SET status='superseded', superseded_by=?1 WHERE id=?2",
                                params![keeper, id],
                            )
                            .map_err(map_db)?;
                            delete_fts(tx, "memory", &id)?;
                        }
                    } else {
                        seen.insert((proj, title_l), id);
                    }
                }

                // 3. Auto-deprecate low-utility playbook bullets.
                let bad_bullets: Vec<String> = {
                    let mut stmt = tx
                        .prepare(
                            "SELECT id FROM playbook_bullets WHERE status='active' AND harmful_count >= helpful_count + 2",
                        )
                        .map_err(map_db)?;
                    stmt.query_map([], |r| r.get(0))
                        .map_err(map_db)?
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(map_db)?
                };
                deprecated += bad_bullets.len();
                if req.apply {
                    for bid in bad_bullets {
                        tx.execute(
                            "UPDATE playbook_bullets SET status='deprecated', updated_at=?1 WHERE id=?2",
                            params![now, bid],
                        )
                        .map_err(map_db)?;
                        delete_fts(tx, "bullet", &bid)?;
                    }
                }

                // 4. Add requested relations.
                for rel in &req.add_relations {
                    rels_added += 1;
                    if req.apply {
                        tx.execute(
                            "INSERT OR IGNORE INTO relations(src_kind, src_id, rel_type, dst_kind, dst_id, created_at)
                             VALUES ('memory', ?1, ?2, 'memory', ?3, ?4)",
                            params![rel.from_memory_id, rel.relation_type.as_str(), rel.to_memory_id, now],
                        )
                        .map_err(map_db)?;
                    }
                }

                Ok((
                    ConsolidateResult {
                        apply: req.apply,
                        deduplicated_memories: deduped,
                        archived_expired_memories: archived,
                        deprecated_bullets: deprecated,
                        relations_added: rels_added,
                    },
                    req.apply && (deprecated > 0),
                ))
            })?
        };

        if should_sync {
            let guard = self.lock_conn()?;
            sync_wiki(&guard, &self.wiki_dir, &self.wiki_lock)?;
        }
        Ok(result)
    }

    pub fn health(&self) -> ArtResult<SpaceHealth> {
        let guard = self.lock_conn()?;
        let ok: String = guard
            .query_row("PRAGMA quick_check", [], |r| r.get(0))
            .map_err(map_db)?;
        let memory_count: i64 = guard
            .query_row(
                "SELECT COUNT(*) FROM memories WHERE status='active'",
                [],
                |r| r.get(0),
            )
            .map_err(map_db)?;
        let bullet_count: i64 = guard
            .query_row(
                "SELECT COUNT(*) FROM playbook_bullets WHERE status='active'",
                [],
                |r| r.get(0),
            )
            .map_err(map_db)?;
        let doc_count: i64 = guard
            .query_row(
                "SELECT COUNT(*) FROM documents WHERE status='active'",
                [],
                |r| r.get(0),
            )
            .map_err(map_db)?;
        let auto_enabled: String = guard
            .query_row(
                "SELECT value FROM space_meta WHERE key='auto_memory_enabled'",
                [],
                |r| r.get(0),
            )
            .unwrap_or_else(|_| "true".into());
        let gov_mode: String = guard
            .query_row(
                "SELECT value FROM space_meta WHERE key='governance_mode'",
                [],
                |r| r.get(0),
            )
            .unwrap_or_else(|_| "autonomous_local".into());
        Ok(SpaceHealth {
            space_id: self.space_id.as_str().to_owned(),
            integrity_ok: ok == "ok",
            memory_count,
            bullet_count,
            doc_count,
            vector_status: vectors::vector_status(&guard, self.embedding_provider.as_deref()),
            auto_memory_enabled: auto_enabled == "true",
            governance_mode: gov_mode,
        })
    }

    pub fn raw_conn(&self) -> Arc<Mutex<Connection>> {
        Arc::clone(&self.conn)
    }

    fn lock_conn(&self) -> ArtResult<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| ArtError::Internal("store connection mutex poisoned".into()))
    }
}

struct ReceiptHit {
    target_ref: String,
    receipt_id: String,
    disposition: String,
}

fn lookup_receipt(
    tx: &Transaction<'_>,
    space_id: &str,
    client: &str,
    key: &str,
    payload_hash: &str,
) -> ArtResult<Option<ReceiptHit>> {
    let row: Option<(String, String, String, String)> = tx
        .query_row(
            "SELECT payload_hash, target_ref, receipt_id, disposition
             FROM write_receipts
             WHERE space_id=?1 AND writer_client=?2 AND idempotency_key=?3",
            params![space_id, client, key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(map_db)?;
    let Some((existing_hash, target_ref, receipt_id, disposition)) = row else {
        return Ok(None);
    };
    if existing_hash != payload_hash {
        return Err(ArtError::DuplicateConflict);
    }
    Ok(Some(ReceiptHit {
        target_ref,
        receipt_id,
        disposition,
    }))
}

#[allow(clippy::too_many_arguments)]
fn insert_receipt(
    tx: &Transaction<'_>,
    space_id: &str,
    client: &str,
    key: &str,
    operation: &str,
    target_ref: &str,
    payload_hash: &str,
    receipt_id: &str,
    disposition: &str,
    reason: &str,
    created_at: &str,
) -> ArtResult<()> {
    tx.execute(
        "INSERT INTO write_receipts(space_id, writer_client, idempotency_key, operation, target_ref, payload_hash, receipt_id, disposition, reason, created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![space_id, client, key, operation, target_ref, payload_hash, receipt_id, disposition, reason, created_at],
    )
    .map_err(map_db)?;
    Ok(())
}

fn update_fts(
    tx: &Transaction<'_>,
    kind: &str,
    id: &str,
    project: &str,
    title: &str,
    body: &str,
) -> ArtResult<()> {
    delete_fts(tx, kind, id)?;
    tx.execute(
        "INSERT INTO search_fts(item_kind, item_id, project, title, body) VALUES (?1,?2,?3,?4,?5)",
        params![kind, id, project, title, body],
    )
    .map_err(map_db)?;
    Ok(())
}

fn delete_fts(tx: &Transaction<'_>, kind: &str, id: &str) -> ArtResult<()> {
    tx.execute(
        "DELETE FROM search_fts WHERE item_kind=?1 AND item_id=?2",
        params![kind, id],
    )
    .map_err(map_db)?;
    Ok(())
}

fn count_active_bullets(tx: &Transaction<'_>, project: &str) -> ArtResult<i64> {
    tx.query_row(
        "SELECT COUNT(*) FROM playbook_bullets WHERE project=?1 AND status='active'",
        params![project],
        |r| r.get(0),
    )
    .map_err(map_db)
}

fn parse_memory_ref(mref: &str) -> ArtResult<(String, u32)> {
    let rest = mref.strip_prefix("memory:").unwrap_or(mref);
    let (id, rev) = rest
        .rsplit_once('@')
        .ok_or_else(|| ArtError::Internal("malformed memory_ref in receipt".into()))?;
    let r = rev
        .parse()
        .map_err(|_| ArtError::Internal("malformed revision in receipt".into()))?;
    Ok((id.to_owned(), r))
}

fn load_project_aliases(config_path: &std::path::Path) -> BTreeMap<String, String> {
    let Ok(bytes) = std::fs::read(config_path) else {
        return BTreeMap::new();
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return BTreeMap::new();
    };
    let Some(obj) = val.get("project_aliases").and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    obj.iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
        .collect()
}

fn parse_subject_ref_for_feedback(sref: &str) -> ArtResult<(String, String)> {
    if let Some(rest) = sref.strip_prefix("memory:") {
        let id = rest.split('@').next().unwrap_or(rest);
        return Ok(("memory".into(), id.to_owned()));
    }
    if let Some(id) = sref.strip_prefix("bullet:") {
        return Ok(("bullet".into(), id.to_owned()));
    }
    if let Some(key) = sref
        .strip_prefix("doc:")
        .or_else(|| sref.strip_prefix("knowledge:"))
    {
        return Ok(("doc".into(), key.to_owned()));
    }
    Err(ArtError::InvalidInput(
        "subject_ref must start with memory:, bullet:, doc:, or knowledge:".into(),
    ))
}
