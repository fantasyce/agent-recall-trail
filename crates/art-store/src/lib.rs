//! Unified Space-First SQLite store, atomic read-only Wiki mirror, project inference,
//! loopback/HTTPS incremental hybrid recall, and safe drift probe.

pub mod db;
pub mod drift;
pub mod embedding;
pub mod migrate;
pub mod prefetch;
pub mod project;
pub mod recall;
pub mod schema;
pub mod store;
pub mod vectors;
pub mod wiki;

pub use drift::{DriftCheck, DriftStatus, check_git_objects, probe_anchors_in_cwd};
pub use embedding::{
    EmbeddingEndpoint, EmbeddingProvider, OpenAiCompatibleEmbeddingProvider, ProviderFingerprint,
};
pub use migrate::{
    MigrateOptions, MigrationReport, RollbackOptions, RollbackReport, VaultAccounting, migrate_v2,
    rollback_v2,
};
pub use prefetch::{PrefetchRequest, PrefetchResult, prefetch};
pub use project::{ResolvedProject, resolve_project};
pub use recall::{RecallItem, RecallMode, RecallRequest, RecallResponse};
pub use store::{
    ConsolidateRequest, ConsolidateResult, DocPublishRequest, DocPublishResult, FeedbackRequest,
    FeedbackResult, PlaybookMutateRequest, PlaybookMutateResult, PlaybookOp, ReadResult,
    RelationInput, RememberRequest, RememberResult, SpaceHealth, SpaceStore,
};
pub use vectors::VectorReindexResult;
pub use wiki::sync_wiki;
