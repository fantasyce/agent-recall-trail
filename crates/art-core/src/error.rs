use serde::{Deserialize, Serialize};
use thiserror::Error;

pub type ArtResult<T> = Result<T, ArtError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[serde(tag = "code", content = "message")]
pub enum ArtError {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("not found")]
    NotFound,
    #[error("identity mismatch")]
    IdentityMismatch,
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("sensitive content rejected: {0}")]
    SensitiveContent(String),
    #[error("rate limited: {0}")]
    RateLimited(String),
    #[error("revision conflict: {0}")]
    RevisionConflict(String),
    #[error("duplicate idempotency key conflicts with existing payload")]
    DuplicateConflict,
    #[error("path conflict: {0}")]
    PathConflict(String),
    #[error("source required")]
    SourceRequired,
    #[error("database schema is newer than this binary")]
    SchemaTooNew,
    #[error("database busy")]
    DbBusy,
    #[error("I/O error: {0}")]
    Io(String),
    #[error("service is shutting down")]
    ShuttingDown,
    #[error("internal error: {0}")]
    Internal(String),
}

impl ArtError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "ART_INVALID_INPUT",
            Self::NotFound => "ART_NOT_FOUND",
            Self::IdentityMismatch => "ART_IDENTITY_MISMATCH",
            Self::PermissionDenied(_) => "ART_PERMISSION_DENIED",
            Self::SensitiveContent(_) => "ART_SENSITIVE_CONTENT",
            Self::RateLimited(_) => "ART_RATE_LIMITED",
            Self::RevisionConflict(_) => "ART_REVISION_CONFLICT",
            Self::DuplicateConflict => "ART_DUPLICATE_CONFLICT",
            Self::PathConflict(_) => "ART_PATH_CONFLICT",
            Self::SourceRequired => "ART_SOURCE_REQUIRED",
            Self::SchemaTooNew => "ART_SCHEMA_TOO_NEW",
            Self::DbBusy => "ART_DB_BUSY",
            Self::Io(_) => "ART_IO_ERROR",
            Self::ShuttingDown => "ART_SHUTTING_DOWN",
            Self::Internal(_) => "ART_INTERNAL",
        }
    }

    pub const fn retryable(&self) -> bool {
        matches!(self, Self::DbBusy | Self::ShuttingDown)
    }
}
