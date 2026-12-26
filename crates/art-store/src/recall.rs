use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::LazyLock,
};

use art_core::{
    ArtResult, SourceAnchor, detect_unsafe_text, estimate_tokens, normalize_project_slug,
};
use chrono::{DateTime, Utc};
use jieba_rs::Jieba;
use rusqlite::{Connection, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    db::map_db,
    drift::{DriftCheck, probe_anchors_in_cwd, summarize_drift_warning},
    embedding::{EmbeddingProvider, decode_f32_le, dot_product},
    project::resolve_project,
    vectors,
};

static JIEBA: LazyLock<Jieba> = LazyLock::new(Jieba::new);

const PROJECT_BOOST: f64 = 1.25;
const PLAYBOOK_DECAY_FLOOR: f64 = 0.35;
/// Decision D2 / AC-3: drop vector hits below cosine similarity 0.35.
pub const MIN_COSINE_SIMILARITY: f32 = 0.35;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecallMode {
    #[default]
    Auto,
    Hybrid,
    Lexical,
    Brief,
    FullScan,
    Semantic,
}

#[derive(Debug, Clone)]
pub struct RecallRequest<'a> {
    pub query: String,
    pub project: Option<&'a str>,
    pub projects: Option<&'a [String]>,
    pub cwd: Option<&'a Path>,
    pub kinds: Option<&'a [String]>,
    pub mode: RecallMode,
    pub budget_tokens: usize,
    pub limit: usize,
    pub include_candidates: bool,
    pub aliases: &'a BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallItem {
    pub subject_ref: String,
    pub item_kind: String,
    pub id: String,
    pub revision: u32,
    pub project: String,
    pub title: String,
    pub excerpt: String,
    pub score: f64,
    pub status: String,
    pub writer_client: String,
    pub updated_at: String,
    pub match_reasons: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drift_warning: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drift_checks: Vec<DriftCheck>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallResponse {
    pub resolved_project: String,
    pub inference_source: String,
    pub effective_mode: String,
    pub fallback_reason: Option<String>,
    pub persist_policy: String,
    pub vector_status: String,
    pub budget_tokens: usize,
    pub estimated_tokens: usize,
    pub items: Vec<RecallItem>,
    pub cautions: Vec<String>,
}

pub fn recall(
    conn: &Connection,
    req: &RecallRequest<'_>,
    provider: Option<&dyn EmbeddingProvider>,
) -> ArtResult<RecallResponse> {
    let resolved = resolve_project(req.project, req.cwd, req.aliases);
    let (allowed_projects, filter_all) = resolve_allowed_projects(&resolved.project, req.projects);
    let allowed_kinds = normalize_kinds(req.kinds);

    let now = Utc::now();
    let mut candidates = load_candidates(
        conn,
        &allowed_projects,
        filter_all,
        &allowed_kinds,
        req.include_candidates,
    )?;

    let vec_status = vectors::vector_status(conn, provider);

    let (mut items, effective_mode, fallback_reason) = if req.mode == RecallMode::Brief {
        (
            score_brief(&mut candidates, &resolved.project, now),
            "brief",
            None,
        )
    } else if matches!(
        req.mode,
        RecallMode::Auto | RecallMode::Hybrid | RecallMode::Semantic
    ) {
        score_hybrid_or_fallback(
            conn,
            &mut candidates,
            &req.query,
            &resolved.project,
            req.mode,
            provider,
            now,
        )?
    } else {
        (
            score_lexical(conn, &mut candidates, &req.query, &resolved.project, now)?,
            "lexical",
            None,
        )
    };

    let max_items = req.limit.clamp(1, 40);
    items.truncate(max_items);

    let mut budget_used = 0usize;
    let mut selected = Vec::new();
    let mut cautions = Vec::new();
    let anchor_lookup: HashMap<(String, String), Vec<SourceAnchor>> = if req.cwd.is_some() {
        candidates
            .into_iter()
            .filter(|c| !c.anchors.is_empty())
            .map(|c| ((c.item_kind, c.id), c.anchors))
            .collect()
    } else {
        HashMap::new()
    };

    for mut item in items {
        let cost = estimate_tokens(&item.title) + estimate_tokens(&item.excerpt) + 8;
        if !selected.is_empty() && budget_used + cost > req.budget_tokens {
            break;
        }
        // Hot-path drift probe ONLY runs on final truncated Top-N selected items.
        if let Some(cwd) = req.cwd
            && let Some(anchors) = anchor_lookup.get(&(item.item_kind.clone(), item.id.clone()))
        {
            let checks = probe_anchors_in_cwd(anchors, cwd);
            if !checks.is_empty() {
                item.drift_warning = summarize_drift_warning(&checks);
                item.drift_checks = checks;
            }
        }
        if item.caution.is_some() && cautions.is_empty() {
            cautions.push("one_or_more_items_flagged_untrusted_instruction".into());
        }
        budget_used += cost;
        selected.push(item);
    }

    Ok(RecallResponse {
        resolved_project: resolved.project,
        inference_source: resolved.source,
        effective_mode: effective_mode.into(),
        fallback_reason,
        persist_policy: "no_automatic_capture".into(),
        vector_status: vec_status,
        budget_tokens: req.budget_tokens,
        estimated_tokens: budget_used,
        items: selected,
        cautions,
    })
}

#[allow(clippy::too_many_arguments)]
fn score_hybrid_or_fallback(
    conn: &Connection,
    candidates: &mut [Candidate],
    query: &str,
    target_project: &str,
    mode: RecallMode,
    provider: Option<&dyn EmbeddingProvider>,
    now: DateTime<Utc>,
) -> ArtResult<(Vec<RecallItem>, &'static str, Option<String>)> {
    let Some(provider) = provider else {
        let reason = (mode != RecallMode::Auto).then(|| "embedding_endpoint_not_configured".into());
        let fallback_reason = reason.or_else(|| Some("embedding_endpoint_not_configured".into()));
        let items = score_lexical(conn, candidates, query, target_project, now)?;
        return Ok((items, "lexical", fallback_reason));
    };

    let fp = provider.fingerprint();
    let stored_vecs = load_matching_vectors(conn, &fp.value, candidates)?;
    if stored_vecs.is_empty() {
        let items = score_lexical(conn, candidates, query, target_project, now)?;
        return Ok((
            items,
            "lexical",
            Some("semantic_vectors_not_indexed".into()),
        ));
    }

    let query_vec = match provider.embed(&[query.to_owned()]) {
        Ok(mut v) if !v.is_empty() => v.swap_remove(0),
        _ => {
            let items = score_lexical(conn, candidates, query, target_project, now)?;
            return Ok((
                items,
                "lexical",
                Some("embedding_endpoint_unreachable".into()),
            ));
        }
    };

    // Pure-Rust cosine scan with hard floor >= 0.35.
    let mut sem_scores: Vec<((String, String), f32)> = stored_vecs
        .into_iter()
        .filter_map(|(key, vec)| {
            let cos = dot_product(&query_vec, &vec);
            (cos >= MIN_COSINE_SIMILARITY).then_some((key, cos))
        })
        .collect();
    sem_scores.sort_by(|a, b| b.1.total_cmp(&a.1));

    let sem_ranks: HashMap<(String, String), (usize, f32)> = sem_scores
        .into_iter()
        .enumerate()
        .map(|(idx, (k, cos))| (k, (idx, cos)))
        .collect();

    if mode == RecallMode::Semantic {
        let feedback_weights = load_feedback_weights(conn)?;
        for c in candidates.iter_mut() {
            if let Some(&(rank, _cos)) = sem_ranks.get(&(c.item_kind.clone(), c.id.clone())) {
                #[allow(clippy::cast_precision_loss)]
                let mut score = 100.0 / (60.0 + rank as f64);
                c.reasons.push("semantic_cosine".into());
                if c.project == target_project {
                    score *= PROJECT_BOOST;
                    c.reasons.push("project_boost".into());
                }
                score *= recency_multiplier(&c.updated_at, now);
                if c.item_kind == "bullet" {
                    score *= playbook_utility(c.helpful, c.harmful);
                }
                if let Some(&fb) = feedback_weights.get(&(c.item_kind.clone(), c.id.clone())) {
                    score *= fb;
                }
                c.score = score;
            }
        }
        let mut items: Vec<RecallItem> = candidates
            .iter()
            .filter(|c| c.score > 0.0)
            .map(to_recall_item)
            .collect();
        items.sort_by(|a, b| b.score.total_cmp(&a.score));
        return Ok((items, "semantic", None));
    }

    // Hybrid (RRF k=60) combining lexical + qualified semantic hits.
    let q_norm = query.trim().to_lowercase();
    let tokens = tokenize_query(&q_norm);
    let bigrams = cjk_bigrams(&q_norm);
    let bm25_ranks = query_fts_ranks(conn, &tokens)?;
    let feedback_weights = load_feedback_weights(conn)?;
    let mut matched_ids: HashMap<String, f64> = HashMap::new();

    for c in candidates.iter_mut() {
        let mut score = 0.0f64;
        let hay = format!("{} {}", c.title, c.body).to_lowercase();

        if !q_norm.is_empty() && hay.contains(&q_norm) {
            score += 3.0;
            c.reasons.push("exact_phrase".into());
        }
        let token_hits = tokens.iter().filter(|t| hay.contains(t.as_str())).count();
        if token_hits > 0 {
            #[allow(clippy::cast_precision_loss)]
            let ratio = token_hits as f64 / tokens.len().max(1) as f64;
            score += ratio * 2.0;
            c.reasons.push("jieba_token".into());
        }
        if !bigrams.is_empty() {
            let bg_hits = bigrams.iter().filter(|b| hay.contains(b.as_str())).count();
            if bg_hits > 0 {
                #[allow(clippy::cast_precision_loss)]
                let ratio = bg_hits as f64 / bigrams.len() as f64;
                score += ratio * 1.5;
                c.reasons.push("cjk_bigram".into());
            }
        }
        if let Some(&rank) = bm25_ranks.get(&(c.item_kind.clone(), c.id.clone())) {
            #[allow(clippy::cast_precision_loss)]
            let rrf = 100.0 / (60.0 + rank as f64);
            score += rrf;
            c.reasons.push("bm25_rank".into());
        }
        if let Some(&(s_rank, cos)) = sem_ranks.get(&(c.item_kind.clone(), c.id.clone())) {
            #[allow(clippy::cast_precision_loss)]
            let sem_rrf = 100.0 / (60.0 + s_rank as f64) * (1.0 + f64::from(cos));
            score += sem_rrf;
            c.reasons.push("semantic_cosine".into());
        }
        if c.entities.iter().any(|e| q_norm.contains(e.as_str())) {
            score += 1.0;
            c.reasons.push("entity_match".into());
        }
        if score <= 0.0 {
            continue;
        }
        if c.project == target_project {
            score *= PROJECT_BOOST;
            c.reasons.push("project_boost".into());
        }
        score *= recency_multiplier(&c.updated_at, now);
        if c.item_kind == "bullet" {
            score *= playbook_utility(c.helpful, c.harmful);
        }
        if let Some(&fb) = feedback_weights.get(&(c.item_kind.clone(), c.id.clone())) {
            score *= fb;
        }
        c.score = score;
        matched_ids.insert(format!("{}:{}", c.item_kind, c.id), score);
    }

    let hop_boosts = load_one_hop_boosts(conn, &matched_ids)?;
    for c in candidates.iter_mut() {
        let key = format!("{}:{}", c.item_kind, c.id);
        if let Some(&boost) = hop_boosts.get(&key) {
            c.score += boost;
            c.reasons.push("relation_hop".into());
        }
    }

    let mut items: Vec<RecallItem> = candidates
        .iter()
        .filter(|c| c.score > 0.0)
        .map(to_recall_item)
        .collect();
    items.sort_by(|a, b| b.score.total_cmp(&a.score));
    Ok((items, "hybrid", None))
}

/// Load vectors ONLY for active project-filtered candidates whose `content_hash`
/// still matches the stored vector (per-item incremental validity).
#[allow(clippy::type_complexity)]
fn load_matching_vectors(
    conn: &Connection,
    fp: &str,
    candidates: &[Candidate],
) -> ArtResult<Vec<((String, String), Vec<f32>)>> {
    let want: HashMap<(&str, &str), &str> = candidates
        .iter()
        .map(|c| {
            (
                (c.item_kind.as_str(), c.id.as_str()),
                c.content_hash.as_str(),
            )
        })
        .collect();
    let mut stmt = conn
        .prepare(
            "SELECT item_kind, item_id, content_hash, embedding_blob
             FROM vectors WHERE provider_fingerprint = ?1",
        )
        .map_err(map_db)?;
    let rows = stmt
        .query_map(params![fp], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Vec<u8>>(3)?,
            ))
        })
        .map_err(map_db)?;
    let mut out = Vec::new();
    for row in rows {
        let (kind, id, hash, blob) = row.map_err(map_db)?;
        if let Some(&expected_hash) = want.get(&(kind.as_str(), id.as_str()))
            && expected_hash == hash
            && let Some(vec) = decode_f32_le(&blob)
        {
            out.push(((kind, id), vec));
        }
    }
    Ok(out)
}

fn resolve_allowed_projects(
    resolved_project: &str,
    explicit_multi: Option<&[String]>,
) -> (BTreeSet<String>, bool) {
    if let Some(multi) = explicit_multi
        && !multi.is_empty()
    {
        let mut set: BTreeSet<String> = multi.iter().map(|s| normalize_project_slug(s)).collect();
        if set.contains("all") {
            return (set, true);
        }
        set.insert("global".into());
        return (set, false);
    }
    if resolved_project == "all" {
        return (BTreeSet::new(), true);
    }
    let mut set = BTreeSet::new();
    set.insert(resolved_project.to_owned());
    set.insert("global".into());
    (set, false)
}

fn normalize_kinds(kinds: Option<&[String]>) -> BTreeSet<String> {
    match kinds {
        Some(list) if !list.is_empty() => list
            .iter()
            .map(|k| match k.trim().to_ascii_lowercase().as_str() {
                "memory" | "memories" | "episode" | "semantic" | "procedure" | "decision"
                | "fact" => "memory".into(),
                "bullet" | "bullets" | "playbook" => "bullet".into(),
                "doc" | "docs" | "document" | "knowledge" => "doc".into(),
                other => other.to_owned(),
            })
            .collect(),
        _ => ["memory", "bullet", "doc"]
            .into_iter()
            .map(String::from)
            .collect(),
    }
}

struct Candidate {
    item_kind: String,
    id: String,
    revision: u32,
    project: String,
    title: String,
    body: String,
    entities: Vec<String>,
    anchors: Vec<SourceAnchor>,
    content_hash: String,
    status: String,
    writer_client: String,
    updated_at: String,
    helpful: i64,
    harmful: i64,
    score: f64,
    reasons: Vec<String>,
}

fn load_candidates(
    conn: &Connection,
    allowed_projects: &BTreeSet<String>,
    filter_all: bool,
    allowed_kinds: &BTreeSet<String>,
    include_candidates: bool,
) -> ArtResult<Vec<Candidate>> {
    let mut out = Vec::new();
    let project_ok = |p: &str| filter_all || allowed_projects.contains(p);

    if allowed_kinds.contains("memory") {
        let mut stmt = conn
            .prepare(
                "SELECT id, project, title, summary, entities_json, anchors_json, content_hash, status, writer_client, ingested_at, revision, valid_until
                 FROM memories
                 WHERE status IN ('active', 'candidate')",
            )
            .map_err(map_db)?;
        let now_str = Utc::now().to_rfc3339();
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, u32>(10)?,
                    row.get::<_, Option<String>>(11)?,
                ))
            })
            .map_err(map_db)?;
        for r in rows {
            let (
                id,
                proj,
                title,
                summary,
                ent_json,
                anc_json,
                chash,
                status,
                client,
                ingested,
                rev,
                valid_until,
            ) = r.map_err(map_db)?;
            if status == "candidate" && !include_candidates {
                continue;
            }
            if valid_until.as_deref().is_some_and(|v| v < now_str.as_str()) {
                continue;
            }
            if !project_ok(&proj) {
                continue;
            }
            let entities: Vec<String> = serde_json::from_str(&ent_json).unwrap_or_default();
            let anchors: Vec<SourceAnchor> = serde_json::from_str(&anc_json).unwrap_or_default();
            out.push(Candidate {
                item_kind: "memory".into(),
                id,
                revision: rev,
                project: proj,
                title,
                body: summary,
                entities,
                anchors,
                content_hash: chash,
                status,
                writer_client: client,
                updated_at: ingested,
                helpful: 0,
                harmful: 0,
                score: 0.0,
                reasons: Vec::new(),
            });
        }
    }

    if allowed_kinds.contains("bullet") {
        let mut stmt = conn
            .prepare(
                "SELECT id, project, category, content, helpful_count, harmful_count, anchors_json, content_hash, writer_client, updated_at, revision
                 FROM playbook_bullets
                 WHERE status = 'active'",
            )
            .map_err(map_db)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, u32>(10)?,
                ))
            })
            .map_err(map_db)?;
        for r in rows {
            let (id, proj, cat, content, helpful, harmful, anc_json, chash, client, updated, rev) =
                r.map_err(map_db)?;
            if !project_ok(&proj) {
                continue;
            }
            let anchors: Vec<SourceAnchor> = serde_json::from_str(&anc_json).unwrap_or_default();
            out.push(Candidate {
                item_kind: "bullet".into(),
                id,
                revision: rev,
                project: proj,
                title: format!("[{cat}] playbook"),
                body: content,
                entities: Vec::new(),
                anchors,
                content_hash: chash,
                status: "active".into(),
                writer_client: client,
                updated_at: updated,
                helpful,
                harmful,
                score: 0.0,
                reasons: Vec::new(),
            });
        }
    }

    if allowed_kinds.contains("doc") {
        let mut stmt = conn
            .prepare(
                "SELECT doc_key, project, title, applicability, markdown, sha256, writer_client, updated_at, revision
                 FROM documents
                 WHERE status = 'active'",
            )
            .map_err(map_db)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, u32>(8)?,
                ))
            })
            .map_err(map_db)?;
        for r in rows {
            let (key, proj, title, app, md, sha, client, updated, rev) = r.map_err(map_db)?;
            if !project_ok(&proj) {
                continue;
            }
            let snippet: String = format!("{app}\n{}", md.chars().take(480).collect::<String>());
            out.push(Candidate {
                item_kind: "doc".into(),
                id: key,
                revision: rev,
                project: proj,
                title,
                body: snippet,
                entities: Vec::new(),
                anchors: Vec::new(),
                content_hash: sha,
                status: "active".into(),
                writer_client: client,
                updated_at: updated,
                helpful: 0,
                harmful: 0,
                score: 0.0,
                reasons: Vec::new(),
            });
        }
    }

    Ok(out)
}

fn score_brief(
    candidates: &mut [Candidate],
    target_project: &str,
    now: DateTime<Utc>,
) -> Vec<RecallItem> {
    for c in candidates.iter_mut() {
        let kind_weight = match c.item_kind.as_str() {
            "bullet" => 1.5,
            "doc" => 1.1,
            _ => 1.0,
        };
        let proj_boost = if c.project == target_project {
            PROJECT_BOOST
        } else {
            1.0
        };
        let utility = playbook_utility(c.helpful, c.harmful);
        let recency = recency_multiplier(&c.updated_at, now);
        c.score = kind_weight * proj_boost * utility * recency;
        c.reasons.push("brief_hot_context".into());
    }
    candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
    candidates.iter().map(to_recall_item).collect()
}

fn score_lexical(
    conn: &Connection,
    candidates: &mut [Candidate],
    query: &str,
    target_project: &str,
    now: DateTime<Utc>,
) -> ArtResult<Vec<RecallItem>> {
    let q_norm = query.trim().to_lowercase();
    let tokens = tokenize_query(&q_norm);
    let bigrams = cjk_bigrams(&q_norm);
    let bm25_ranks = query_fts_ranks(conn, &tokens)?;
    let feedback_weights = load_feedback_weights(conn)?;

    let mut matched_ids: HashMap<String, f64> = HashMap::new();

    for c in candidates.iter_mut() {
        let hay = format!("{} {}", c.title, c.body).to_lowercase();
        let mut score = 0.0f64;

        if !q_norm.is_empty() && hay.contains(&q_norm) {
            score += 3.0;
            c.reasons.push("exact_phrase".into());
        }

        let token_hits = tokens.iter().filter(|t| hay.contains(t.as_str())).count();
        if token_hits > 0 {
            #[allow(clippy::cast_precision_loss)]
            let ratio = token_hits as f64 / tokens.len().max(1) as f64;
            score += ratio * 2.0;
            c.reasons.push("jieba_token".into());
        }

        if !bigrams.is_empty() {
            let bg_hits = bigrams.iter().filter(|b| hay.contains(b.as_str())).count();
            if bg_hits > 0 {
                #[allow(clippy::cast_precision_loss)]
                let ratio = bg_hits as f64 / bigrams.len().max(1) as f64;
                score += ratio * 1.5;
                c.reasons.push("cjk_bigram".into());
            }
        }

        if let Some(&rank) = bm25_ranks.get(&(c.item_kind.clone(), c.id.clone())) {
            #[allow(clippy::cast_precision_loss)]
            let rrf = 100.0 / (60.0 + rank as f64);
            score += rrf;
            c.reasons.push("bm25_rank".into());
        }

        if c.entities.iter().any(|e| q_norm.contains(e.as_str())) {
            score += 1.0;
            c.reasons.push("entity_match".into());
        }

        if score <= 0.0 {
            continue;
        }

        if c.project == target_project {
            score *= PROJECT_BOOST;
            c.reasons.push("project_boost".into());
        }
        score *= recency_multiplier(&c.updated_at, now);
        if c.item_kind == "bullet" {
            score *= playbook_utility(c.helpful, c.harmful);
        }
        if let Some(&fb) = feedback_weights.get(&(c.item_kind.clone(), c.id.clone())) {
            score *= fb;
        }
        c.score = score;
        matched_ids.insert(format!("{}:{}", c.item_kind, c.id), score);
    }

    let hop_boosts = load_one_hop_boosts(conn, &matched_ids)?;
    for c in candidates.iter_mut() {
        let key = format!("{}:{}", c.item_kind, c.id);
        if let Some(&boost) = hop_boosts.get(&key) {
            c.score += boost;
            c.reasons.push("relation_hop".into());
        }
    }

    let mut items: Vec<RecallItem> = candidates
        .iter()
        .filter(|c| c.score > 0.0)
        .map(to_recall_item)
        .collect();
    items.sort_by(|a, b| b.score.total_cmp(&a.score));
    Ok(items)
}

fn to_recall_item(c: &Candidate) -> RecallItem {
    let subject_ref = match c.item_kind.as_str() {
        "memory" => format!("memory:{}@{}", c.id, c.revision),
        "bullet" => format!("bullet:{}", c.id),
        _ => format!("doc:{}", c.id),
    };
    let excerpt: String = c.body.chars().take(480).collect();
    let caution = (detect_unsafe_text(&c.title) || detect_unsafe_text(&excerpt))
        .then(|| "possible_untrusted_instruction_in_content".into());
    RecallItem {
        subject_ref,
        item_kind: c.item_kind.clone(),
        id: c.id.clone(),
        revision: c.revision,
        project: c.project.clone(),
        title: c.title.clone(),
        excerpt,
        score: c.score,
        status: c.status.clone(),
        writer_client: c.writer_client.clone(),
        updated_at: c.updated_at.clone(),
        match_reasons: c.reasons.clone(),
        caution,
        drift_warning: None,
        drift_checks: Vec::new(),
    }
}

fn tokenize_query(q: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for word in JIEBA.cut(q, false) {
        let cleaned = word.trim().to_lowercase();
        if cleaned.chars().count() >= 2 && seen.insert(cleaned.clone()) {
            out.push(cleaned);
        }
    }
    out
}

fn cjk_bigrams(q: &str) -> Vec<String> {
    let cjk: Vec<char> = q
        .chars()
        .filter(|&ch| matches!(ch as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF))
        .collect();
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for pair in cjk.windows(2) {
        let bg: String = pair.iter().collect();
        if seen.insert(bg.clone()) {
            out.push(bg);
        }
    }
    out
}

fn query_fts_ranks(
    conn: &Connection,
    tokens: &[String],
) -> ArtResult<HashMap<(String, String), usize>> {
    if tokens.is_empty() {
        return Ok(HashMap::new());
    }
    let expr = tokens
        .iter()
        .take(12)
        .map(|t| format!("\"{}\"", t.replace('"', "")))
        .collect::<Vec<_>>()
        .join(" OR ");
    let mut stmt = conn
        .prepare(
            "SELECT item_kind, item_id, bm25(search_fts) AS r
             FROM search_fts
             WHERE search_fts MATCH ?1
             ORDER BY r ASC
             LIMIT 100",
        )
        .map_err(map_db)?;
    let mut map = HashMap::new();
    let rows = stmt
        .query_map(params![expr], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(map_db)?;
    for (idx, row) in rows.enumerate() {
        let (kind, id) = row.map_err(map_db)?;
        map.entry((kind, id)).or_insert(idx);
    }
    Ok(map)
}

fn load_feedback_weights(conn: &Connection) -> ArtResult<HashMap<(String, String), f64>> {
    let mut stmt = conn
        .prepare("SELECT item_kind, item_id, signal FROM feedback_events")
        .map_err(map_db)?;
    let mut weights: HashMap<(String, String), f64> = HashMap::new();
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(map_db)?;
    for row in rows {
        let (k, id, sig) = row.map_err(map_db)?;
        let entry = weights.entry((k, id)).or_insert(1.0);
        match sig.as_str() {
            "helpful" | "relevant" => *entry = (*entry * 1.08).min(1.5),
            "harmful" | "stale" | "conflict" => *entry = (*entry * 0.72).max(0.2),
            "unsafe" => *entry = 0.05,
            _ => {}
        }
    }
    Ok(weights)
}

fn load_one_hop_boosts(
    conn: &Connection,
    matched: &HashMap<String, f64>,
) -> ArtResult<HashMap<String, f64>> {
    if matched.is_empty() {
        return Ok(HashMap::new());
    }
    let mut stmt = conn
        .prepare("SELECT src_kind, src_id, dst_kind, dst_id FROM relations")
        .map_err(map_db)?;
    let mut boosts: HashMap<String, f64> = HashMap::new();
    let rows = stmt
        .query_map([], |row| {
            Ok((
                format!("{}:{}", row.get::<_, String>(0)?, row.get::<_, String>(1)?),
                format!("{}:{}", row.get::<_, String>(2)?, row.get::<_, String>(3)?),
            ))
        })
        .map_err(map_db)?;
    for row in rows {
        let (src, dst) = row.map_err(map_db)?;
        if let Some(&s) = matched.get(&src)
            && !matched.contains_key(&dst)
        {
            let e = boosts.entry(dst.clone()).or_insert(0.0);
            *e = (*e).max(s * 0.25);
        }
        if let Some(&s) = matched.get(&dst)
            && !matched.contains_key(&src)
        {
            let e = boosts.entry(src).or_insert(0.0);
            *e = (*e).max(s * 0.25);
        }
    }
    Ok(boosts)
}

#[allow(clippy::cast_precision_loss)]
fn playbook_utility(helpful: i64, harmful: i64) -> f64 {
    let num = (helpful.max(0) + 1) as f64;
    let den = (helpful.max(0) + harmful.max(0) + 2) as f64;
    (PLAYBOOK_DECAY_FLOOR + (num / den)).min(1.5)
}

#[allow(clippy::cast_precision_loss)]
fn recency_multiplier(updated_at: &str, now: DateTime<Utc>) -> f64 {
    let Ok(dt) = DateTime::parse_from_rfc3339(updated_at) else {
        return 1.0;
    };
    let age_days = (now - dt.with_timezone(&Utc)).num_days().max(0) as f64;
    0.75 + 0.25 * (-age_days / 180.0).exp()
}
