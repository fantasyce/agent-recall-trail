//! ART v2.0 core domain types, identity/path contracts, safety redlines, and token estimation.

pub mod error;
pub mod identity;
pub mod models;
pub mod safety;

pub use error::{ArtError, ArtResult};
pub use identity::{ArtPaths, ClientKind, DocKey, ProjectSlug, SpaceId, normalize_project_slug};
pub use models::{
    AnchorKind, DecisionPayload, Document, EpisodePayload, FeedbackSignal, LegacyFeedbackSignal,
    MemoryArtifact, MemoryPayload, MemoryRevision, MemoryScope, MemoryStatus, PlaybookBullet,
    PlaybookCategory, PlaybookStatus, ProcedurePayload, RelationType, SemanticPayload,
    Sensitivity, SourceAnchor, canonical_json_hash, estimate_tokens, extract_entities,
    normalize_entities, parse_kind_alias,
};
pub use safety::{
    check_content_safety, check_json_safety, detect_unsafe_text, ensure_private_dir,
    ensure_private_file, validate_no_symlink,
};
