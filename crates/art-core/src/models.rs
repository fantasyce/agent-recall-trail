use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use ulid::Ulid;

use crate::{ArtError, ArtResult, check_content_safety, check_json_safety};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Sensitivity {
    Private,
    Internal,
    Public,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "key", rename_all = "snake_case")]
pub enum MemoryScope {
    Session(String),
    Repository(String),
    Workspace(String),
    Machine(String),
    User(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryStatus {
    Candidate,
    Active,
    Disputed,
    Superseded,
    Rejected,
    Archived,
}

impl MemoryStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Candidate => "candidate",
            Self::Active => "active",
            Self::Disputed => "disputed",
            Self::Superseded => "superseded",
            Self::Rejected => "rejected",
            Self::Archived => "archived",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EpisodePayload {
    pub situation: String,
    pub actions: Vec<String>,
    pub outcome: String,
    pub open_questions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SemanticPayload {
    pub statement: String,
    pub applicability: String,
    #[serde(default)]
    pub exceptions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProcedurePayload {
    pub prerequisites: Vec<String>,
    pub steps: Vec<String>,
    pub verification: Vec<String>,
    pub rollback: Vec<String>,
    pub do_not_use_when: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DecisionPayload {
    pub decision: String,
    pub rationale: String,
    pub alternatives: Vec<String>,
    pub accepted_risks: Vec<String>,
    pub revisit_when: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum MemoryPayload {
    Episode(EpisodePayload),
    Semantic(SemanticPayload),
    Procedure(ProcedurePayload),
    Decision(DecisionPayload),
}

impl MemoryPayload {
    pub fn validate(&self) -> ArtResult<()> {
        let fields: Vec<&str> = match self {
            Self::Episode(v) => std::iter::once(v.situation.as_str())
                .chain(std::iter::once(v.outcome.as_str()))
                .chain(v.actions.iter().map(String::as_str))
                .chain(v.open_questions.iter().map(String::as_str))
                .collect(),
            Self::Semantic(v) => std::iter::once(v.statement.as_str())
                .chain(std::iter::once(v.applicability.as_str()))
                .chain(v.exceptions.iter().map(String::as_str))
                .collect(),
            Self::Procedure(v) => v
                .prerequisites
                .iter()
                .chain(&v.steps)
                .chain(&v.verification)
                .chain(&v.rollback)
                .chain(&v.do_not_use_when)
                .map(String::as_str)
                .collect(),
            Self::Decision(v) => std::iter::once(v.decision.as_str())
                .chain(std::iter::once(v.rationale.as_str()))
                .chain(v.alternatives.iter().map(String::as_str))
                .chain(v.accepted_risks.iter().map(String::as_str))
                .chain(v.revisit_when.as_deref())
                .collect(),
        };
        if fields.is_empty()
            || fields
                .iter()
                .any(|f| f.trim().is_empty() || f.len() > 16_384)
        {
            return Err(ArtError::InvalidInput(
                "memory payload has an empty or oversized required field".into(),
            ));
        }
        for field in fields {
            check_content_safety(field)?;
        }
        match self {
            Self::Procedure(v)
                if v.prerequisites.is_empty()
                    || v.steps.is_empty()
                    || v.verification.is_empty()
                    || v.rollback.is_empty()
                    || v.do_not_use_when.is_empty() =>
            {
                Err(ArtError::InvalidInput(
                    "procedure requires prerequisites, steps, verification, rollback, and exclusions".into(),
                ))
            }
            Self::Decision(v) if v.alternatives.is_empty() || v.accepted_risks.is_empty() => {
                Err(ArtError::InvalidInput(
                    "decision requires alternatives and accepted risks".into(),
                ))
            }
            _ => Ok(()),
        }
    }

    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Episode(_) => "episode",
            Self::Semantic(_) => "semantic",
            Self::Procedure(_) => "procedure",
            Self::Decision(_) => "decision",
        }
    }
}

/// Maps v2 `"fact"` alias to canonical `"semantic"` kind.
pub fn parse_kind_alias(raw: &str) -> ArtResult<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "episode" => Ok("episode"),
        "semantic" | "fact" => Ok("semantic"),
        "procedure" => Ok("procedure"),
        "decision" => Ok("decision"),
        other => Err(ArtError::InvalidInput(format!(
            "unknown memory kind: {other}"
        ))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AnchorKind {
    HostSessionRange,
    UserStatement,
    FileSnapshot,
    GitObject,
    CommandReceipt,
    TestReceipt,
    LogExcerpt,
    ExternalDocument,
    /// Multimodal or recipe asset reference (e.g. reference photos, taste profiles).
    ResourceRef,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SourceAnchor {
    pub id: String,
    pub kind: AnchorKind,
    pub locator: String,
    pub source_version: Option<String>,
    pub source_digest: Option<String>,
    pub excerpt: Option<String>,
    #[serde(default)]
    pub metadata: Value,
    pub observed_at: DateTime<Utc>,
}

impl SourceAnchor {
    pub fn new(
        kind: AnchorKind,
        locator: impl Into<String>,
        source_version: Option<String>,
        source_digest: Option<String>,
        excerpt: Option<String>,
        metadata: Value,
        observed_at: DateTime<Utc>,
    ) -> ArtResult<Self> {
        let locator = locator.into();
        if locator.trim().is_empty() || locator.contains("..") || locator.len() > 2_048 {
            return Err(ArtError::InvalidInput(
                "unsafe or empty source locator".into(),
            ));
        }
        if excerpt.as_ref().is_some_and(|v| v.len() > 4_096) {
            return Err(ArtError::InvalidInput(
                "source excerpt exceeds 4 KiB".into(),
            ));
        }
        check_content_safety(&locator)?;
        if let Some(ex) = excerpt.as_deref() {
            check_content_safety(ex)?;
        }
        check_json_safety(&metadata)?;
        if matches!(kind, AnchorKind::HostSessionRange)
            && metadata.get("full_transcript").and_then(Value::as_bool) == Some(true)
        {
            return Err(ArtError::SensitiveContent(
                "full transcripts are not accepted".into(),
            ));
        }
        Ok(Self {
            id: format!("arta_{}", Ulid::new()),
            kind,
            locator,
            source_version,
            source_digest,
            excerpt,
            metadata,
            observed_at,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MemoryRevision {
    pub revision: u32,
    pub payload: MemoryPayload,
    pub content_hash: String,
    pub writer_client: String,
    pub reason: String,
    pub changed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MemoryArtifact {
    /// Always uses `artm_<ulid>` to satisfy downstream `financial-pa` regex checks.
    pub id: String,
    pub space_id: String,
    pub project: String,
    pub title: String,
    pub summary: String,
    pub payload: MemoryPayload,
    pub scope: MemoryScope,
    pub sensitivity: Sensitivity,
    pub status: MemoryStatus,
    pub current_revision: u32,
    pub current_hash: String,
    pub entities: Vec<String>,
    pub anchors: Vec<SourceAnchor>,
    pub writer_client: String,
    pub observed_at: DateTime<Utc>,
    pub ingested_at: DateTime<Utc>,
    pub valid_until: Option<DateTime<Utc>>,
    pub superseded_by: Option<String>,
}

impl MemoryArtifact {
    pub fn new_id() -> String {
        format!("artm_{}", Ulid::new())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlaybookCategory {
    Rule,
    Pitfall,
    Workflow,
    Taste,
    Shortcut,
}

impl PlaybookCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::Pitfall => "pitfall",
            Self::Workflow => "workflow",
            Self::Taste => "taste",
            Self::Shortcut => "shortcut",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlaybookStatus {
    Active,
    Deprecated,
}

impl PlaybookStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Deprecated => "deprecated",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PlaybookBullet {
    pub id: String,
    pub space_id: String,
    pub project: String,
    pub category: PlaybookCategory,
    pub content: String,
    pub helpful_count: i64,
    pub harmful_count: i64,
    pub anchors: Vec<SourceAnchor>,
    pub writer_client: String,
    pub revision: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_verified_at: Option<DateTime<Utc>>,
    pub status: PlaybookStatus,
    pub content_hash: String,
}

impl PlaybookBullet {
    pub fn new_id() -> String {
        format!("artb_{}", Ulid::new())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Document {
    pub doc_key: String,
    pub space_id: String,
    pub project: String,
    pub title: String,
    pub applicability: String,
    pub markdown: String,
    pub source_refs: Vec<String>,
    pub writer_client: String,
    pub revision: u32,
    pub sha256: String,
    pub updated_at: DateTime<Utc>,
    pub status: String,
}

/// v2 6-value feedback signal enum (drives Playbook helpful/harmful linkage).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackSignal {
    Helpful,
    Harmful,
    Relevant,
    Stale,
    Conflict,
    Unsafe,
}

impl FeedbackSignal {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Helpful => "helpful",
            Self::Harmful => "harmful",
            Self::Relevant => "relevant",
            Self::Stale => "stale",
            Self::Conflict => "conflict",
            Self::Unsafe => "unsafe",
        }
    }

    pub const fn is_positive(self) -> bool {
        matches!(self, Self::Helpful | Self::Relevant)
    }

    pub const fn is_negative(self) -> bool {
        matches!(
            self,
            Self::Harmful | Self::Stale | Self::Conflict | Self::Unsafe
        )
    }
}

/// Legacy v1 4-value feedback signal enum kept strictly for Mode B (`--agent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LegacyFeedbackSignal {
    Relevant,
    Stale,
    Conflict,
    Unsafe,
}

impl From<LegacyFeedbackSignal> for FeedbackSignal {
    fn from(value: LegacyFeedbackSignal) -> Self {
        match value {
            LegacyFeedbackSignal::Relevant => Self::Relevant,
            LegacyFeedbackSignal::Stale => Self::Stale,
            LegacyFeedbackSignal::Conflict => Self::Conflict,
            LegacyFeedbackSignal::Unsafe => Self::Unsafe,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RelationType {
    DependsOn,
    Supersedes,
    AppliesTo,
    RelatedTo,
    DerivedFrom,
}

impl RelationType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DependsOn => "depends_on",
            Self::Supersedes => "supersedes",
            Self::AppliesTo => "applies_to",
            Self::RelatedTo => "related_to",
            Self::DerivedFrom => "derived_from",
        }
    }
}

pub fn canonical_json_hash(value: &Value) -> String {
    fn canonical(value: &Value) -> Value {
        match value {
            Value::Object(object) => {
                let mut keys: Vec<_> = object.keys().collect();
                keys.sort_unstable();
                let mut result = Map::new();
                for key in keys {
                    result.insert(key.clone(), canonical(&object[key]));
                }
                Value::Object(result)
            }
            Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
            other => other.clone(),
        }
    }
    let bytes = serde_json::to_vec(&canonical(value)).expect("JSON values always serialize");
    hex::encode(Sha256::digest(bytes))
}

pub fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// Shared CJK-aware token budget estimator:
/// `ceil(cjk_chars * 1.2 + ascii_words * 1.3)`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn estimate_tokens(text: &str) -> usize {
    let mut cjk_chars = 0usize;
    let mut ascii_words = 0usize;
    let mut in_word = false;
    for ch in text.chars() {
        if is_cjk(ch) {
            cjk_chars += 1;
            in_word = false;
        } else if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            if !in_word {
                ascii_words += 1;
                in_word = true;
            }
        } else {
            in_word = false;
        }
    }
    ((cjk_chars as f64) * 1.2 + (ascii_words as f64) * 1.3).ceil() as usize
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

pub fn extract_entities(text: &str) -> Vec<String> {
    let mut entities = BTreeSet::new();
    let lower = text.to_lowercase();
    for raw in
        lower.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'))
    {
        let token = raw.trim_matches(|c: char| c == '.' || c == '-' || c == '_');
        if token.len() < 3 || token.len() > 64 {
            continue;
        }
        if token.contains('-')
            || token.contains('_')
            || (token.contains('.') && token.chars().any(|c| c.is_ascii_alphabetic()))
        {
            entities.insert(token.to_owned());
        }
    }
    for known in [
        "antigravity",
        "codex",
        "dsh",
        "macos",
        "swift",
        "rust",
        "sqlite",
        "docker",
        "mcp",
        "apfs",
    ] {
        if lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w == known)
        {
            entities.insert(known.to_owned());
        }
    }
    entities.into_iter().take(24).collect()
}

pub fn normalize_entities(explicit: Vec<String>, fallback_text: &str) -> Vec<String> {
    let mut set: BTreeSet<String> = extract_entities(fallback_text).into_iter().collect();
    for item in explicit {
        let cleaned = item.trim().to_lowercase();
        if (2..=64).contains(&cleaned.len())
            && cleaned
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
        {
            set.insert(cleaned);
        }
    }
    set.into_iter().take(32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_tokens_handles_mixed_cjk_and_ascii() {
        assert_eq!(estimate_tokens(""), 0);
        // 4 CJK chars * 1.2 + 2 ASCII words * 1.3 = 4.8 + 2.6 = 7.4 -> 8
        assert_eq!(estimate_tokens("测试记忆 Picture Assistant"), 8);
    }

    #[test]
    fn memory_ids_keep_artm_prefix_for_financial_pa() {
        let id = MemoryArtifact::new_id();
        assert!(id.starts_with("artm_"));
        assert!(id[5..].chars().all(|c| c.is_ascii_alphanumeric()));
    }
}
