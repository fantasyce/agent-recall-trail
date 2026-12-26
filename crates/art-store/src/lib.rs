//! Unified Space-First SQLite store, atomic read-only Wiki mirror, project inference, and recall.

pub mod db;
pub mod project;
pub mod recall;
pub mod schema;
pub mod store;
pub mod wiki;

pub use project::{ResolvedProject, resolve_project};
pub use recall::{RecallItem, RecallMode, RecallRequest, RecallResponse};
pub use store::{
    ConsolidateRequest, ConsolidateResult, DocPublishRequest, DocPublishResult, FeedbackRequest,
    FeedbackResult, PlaybookMutateRequest, PlaybookMutateResult, PlaybookOp, ReadResult,
    RelationInput, RememberRequest, RememberResult, SpaceHealth, SpaceStore,
};
pub use wiki::sync_wiki;
