use std::{
    fmt,
    path::{Path, PathBuf},
    str::FromStr,
    sync::LazyLock,
};

use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ArtError, ArtResult};

static SLUG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{0,127}$").expect("valid slug regex"));
static CLIENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{0,63}$").expect("valid client regex"));

fn validate_identifier(raw: &str, kind: &str, re: &Regex) -> ArtResult<String> {
    if !re.is_match(raw) || raw.contains("..") {
        return Err(ArtError::InvalidInput(format!(
            "invalid {kind} '{raw}': must match lowercase slug without '..' or '/'"
        )));
    }
    Ok(raw.to_owned())
}

macro_rules! slug_newtype {
    ($name:ident, $label:expr, $regex:expr) => {
        #[derive(
            Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
        )]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn parse(raw: &str) -> ArtResult<Self> {
                Ok(Self(validate_identifier(raw, $label, $regex)?))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = ArtError;
            fn from_str(s: &str) -> ArtResult<Self> {
                Self::parse(s)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

slug_newtype!(SpaceId, "space_id", &SLUG_RE);
slug_newtype!(ProjectSlug, "project", &SLUG_RE);
slug_newtype!(DocKey, "doc_key", &SLUG_RE);
slug_newtype!(ClientKind, "client", &CLIENT_RE);

/// Normalize arbitrary project names (e.g. `"Picture Assistant"`, `"picture_assistant"`)
/// into a safe lowercase hyphenated slug, falling back to `"global"`.
pub fn normalize_project_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            last_dash = false;
        } else if (lower == '-' || lower == '_' || lower.is_whitespace() || lower == '.')
            && !out.is_empty()
            && !last_dash
        {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "global".into()
    } else if trimmed.len() > 128 {
        trimmed[..128].trim_end_matches('-').to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Canonical filesystem layout under `<ART_HOME>`.
#[derive(Debug, Clone)]
pub struct ArtPaths {
    root: PathBuf,
}

impl ArtPaths {
    pub fn new(root: impl Into<PathBuf>) -> ArtResult<Self> {
        let root = root.into();
        if root.as_os_str().is_empty() {
            return Err(ArtError::InvalidInput("ART_HOME cannot be empty".into()));
        }
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config_dir(&self) -> PathBuf {
        self.root.join("config").join("art")
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir().join("config.json")
    }

    pub fn embedding_config(&self) -> PathBuf {
        self.config_dir().join("embedding.json")
    }

    pub fn spaces_dir(&self) -> PathBuf {
        self.root.join("spaces")
    }

    pub fn space_dir(&self, space: &SpaceId) -> PathBuf {
        self.spaces_dir().join(space.as_str())
    }

    pub fn space_db(&self, space: &SpaceId) -> PathBuf {
        self.space_dir(space).join("art.sqlite3")
    }

    pub fn space_wiki_dir(&self, space: &SpaceId) -> PathBuf {
        self.space_dir(space).join("wiki")
    }

    pub fn space_wiki_lock(&self, space: &SpaceId) -> PathBuf {
        self.space_wiki_dir(space).join(".wiki.lock")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.root.join("backups")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_validation_rejects_traversal_uppercase_and_slashes() {
        assert!(SpaceId::parse("personal").is_ok());
        assert!(SpaceId::parse("financial-pa").is_ok());
        assert!(DocKey::parse("project.art.v2").is_ok());

        for bad in ["", "Personal", "../etc", "a/b", "a..b", "-bad", ".hidden"] {
            assert!(SpaceId::parse(bad).is_err(), "expected err for {bad}");
            assert!(ProjectSlug::parse(bad).is_err(), "expected err for {bad}");
            assert!(DocKey::parse(bad).is_err(), "expected err for {bad}");
        }
    }

    #[test]
    fn project_normalization_collapses_variants() {
        assert_eq!(
            normalize_project_slug("Picture Assistant"),
            "picture-assistant"
        );
        assert_eq!(
            normalize_project_slug("picture_assistant"),
            "picture-assistant"
        );
        assert_eq!(
            normalize_project_slug("  picture--assistant  "),
            "picture-assistant"
        );
        assert_eq!(normalize_project_slug("   "), "global");
    }
}
