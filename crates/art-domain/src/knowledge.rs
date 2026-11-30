//! Knowledge proposal and immutable edition contracts.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    ArtError, ArtResult,
    agent::AgentId,
    memory::{Sensitivity, canonical_json_hash},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProposalSourceType {
    PrivateMemory,
    FileSnapshot,
    GitObject,
    TestReceipt,
    ExternalDocument,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProposalSourceLock {
    pub source_type: ProposalSourceType,
    pub owner_agent_id: Option<AgentId>,
    pub source_id: String,
    pub source_revision: Option<u32>,
    pub source_content_hash: String,
    pub anchor_set_hash: Option<String>,
    pub approved_excerpt_hash: Option<String>,
    pub use_grant_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStatus {
    Draft,
    Submitted,
    UnderReview,
    ChangesRequested,
    Approved,
    Rejected,
    Stale,
    Materialized,
    Archived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Normal,
    Elevated,
    High,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct KnowledgeDraft {
    pub knowledge_key: String,
    pub title: String,
    pub applicability: String,
    pub markdown: String,
    pub sensitivity: Sensitivity,
    pub risk: RiskLevel,
}

impl KnowledgeDraft {
    pub fn minimal(
        key: impl Into<String>,
        title: impl Into<String>,
        markdown: impl Into<String>,
    ) -> Self {
        Self {
            knowledge_key: key.into(),
            title: title.into(),
            applicability: "local coding agents".into(),
            markdown: markdown.into(),
            sensitivity: Sensitivity::Internal,
            risk: RiskLevel::Normal,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct KnowledgeProposal {
    pub id: String,
    pub revision: u32,
    pub status: ProposalStatus,
    pub author_agent_id: AgentId,
    pub draft: KnowledgeDraft,
    pub sources: Vec<ProposalSourceLock>,
    pub source_set_hash: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DelegatedAuthorizationBasis {
    CurrentUserInstruction,
    AutonomousLocalPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DelegatedReviewIdentity {
    pub agent_id: AgentId,
    pub host_binding_hash: String,
    pub authorization_basis: DelegatedAuthorizationBasis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum ReviewActor {
    Human(String),
    Agent(AgentId),
    AgentDelegated(DelegatedReviewIdentity),
    AgentAutonomous(DelegatedReviewIdentity),
    Policy(String),
}

impl ReviewActor {
    pub fn agent_delegated(
        agent_id: AgentId,
        host_binding_hash: String,
        authorization_basis: DelegatedAuthorizationBasis,
    ) -> ArtResult<Self> {
        validate_binding_hex(&host_binding_hash)?;
        Ok(Self::AgentDelegated(DelegatedReviewIdentity {
            agent_id,
            host_binding_hash,
            authorization_basis,
        }))
    }

    pub fn agent_autonomous(agent_id: AgentId, host_binding_hash: String) -> ArtResult<Self> {
        validate_binding_hex(&host_binding_hash)?;
        Ok(Self::AgentAutonomous(DelegatedReviewIdentity {
            agent_id,
            host_binding_hash,
            authorization_basis: DelegatedAuthorizationBasis::AutonomousLocalPolicy,
        }))
    }
}

fn validate_binding_hex(host_binding_hash: &str) -> ArtResult<()> {
    let valid_hash = host_binding_hash.len() == 64
        && host_binding_hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if !valid_hash {
        return Err(ArtError::InvalidInput(
            "delegated host binding hash must be 64 lowercase hexadecimal characters".into(),
        ));
    }
    Ok(())
}

pub fn proposal_source_set_hash(sources: &[ProposalSourceLock]) -> String {
    let mut values: Vec<_> = sources
        .iter()
        .map(|source| {
            canonical_json_hash(&serde_json::to_value(source).expect("source locks serialize"))
        })
        .collect();
    values.sort_unstable();
    canonical_json_hash(&serde_json::json!(values))
}
