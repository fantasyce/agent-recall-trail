use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use art_core::normalize_project_slug;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedProject {
    pub project: String,
    pub source: String,
}

/// Resolve a project slug without spawning any `git` subprocess.
/// Priority:
/// 1. explicit parameter (normalized + alias lookup)
/// 2. `.art-project` marker walking up from `cwd` (or alias map match)
/// 3. git worktree-safe detection (follows `gitdir:` + `commondir` -> origin remote repo slug or main repo dir name)
/// 4. `cwd` basename normalized
/// 5. `"global"`
pub fn resolve_project(
    explicit: Option<&str>,
    cwd: Option<&Path>,
    aliases: &BTreeMap<String, String>,
) -> ResolvedProject {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        let slug = apply_alias(normalize_project_slug(raw), aliases);
        return ResolvedProject {
            project: slug,
            source: "explicit".into(),
        };
    }

    if let Some(dir) = cwd {
        if let Some(alias_slug) = match_alias_path(dir, aliases) {
            return ResolvedProject {
                project: alias_slug,
                source: "config_alias".into(),
            };
        }

        if let Some(marker) = find_art_project_marker(dir) {
            return ResolvedProject {
                project: apply_alias(normalize_project_slug(&marker), aliases),
                source: "art_project_file".into(),
            };
        }

        if let Some((slug, src)) = detect_git_repo_slug(dir) {
            return ResolvedProject {
                project: apply_alias(slug, aliases),
                source: src.into(),
            };
        }

        if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
            let slug = normalize_project_slug(name);
            if slug != "global" {
                return ResolvedProject {
                    project: apply_alias(slug, aliases),
                    source: "cwd_basename".into(),
                };
            }
        }
    }

    ResolvedProject {
        project: "global".into(),
        source: "default_global".into(),
    }
}

fn apply_alias(slug: String, aliases: &BTreeMap<String, String>) -> String {
    aliases
        .get(&slug)
        .map_or(slug, |mapped| normalize_project_slug(mapped))
}

fn match_alias_path(cwd: &Path, aliases: &BTreeMap<String, String>) -> Option<String> {
    let cwd_str = cwd.to_string_lossy();
    for (k, v) in aliases {
        if k.starts_with('/') && cwd_str.starts_with(k.as_str()) {
            return Some(normalize_project_slug(v));
        }
    }
    cwd.file_name()
        .and_then(|n| n.to_str())
        .map(normalize_project_slug)
        .and_then(|base| aliases.get(&base).map(|v| normalize_project_slug(v)))
}

fn find_art_project_marker(start: &Path) -> Option<String> {
    for anc in start.ancestors() {
        let marker = anc.join(".art-project");
        if marker.is_file()
            && let Ok(text) = fs::read_to_string(&marker)
        {
            let trimmed = text.lines().next().unwrap_or("").trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Pure-filesystem git repo & worktree resolver (no `git` subprocess).
fn detect_git_repo_slug(start: &Path) -> Option<(String, &'static str)> {
    for anc in start.ancestors() {
        let dot_git = anc.join(".git");
        if dot_git.is_dir() {
            if let Some(slug) = parse_origin_repo_slug(&dot_git.join("config")) {
                return Some((slug, "git_origin_remote"));
            }
            if let Some(name) = anc.file_name().and_then(|n| n.to_str()) {
                return Some((normalize_project_slug(name), "git_repo_dir"));
            }
        } else if dot_git.is_file()
            && let Ok(content) = fs::read_to_string(&dot_git)
            && let Some(gitdir_raw) = content.trim().strip_prefix("gitdir:").map(str::trim)
        {
            let gitdir = resolve_rel(anc, gitdir_raw);
            let common_dir = resolve_common_dir(&gitdir);
            if let Some(slug) = parse_origin_repo_slug(&common_dir.join("config")) {
                return Some((slug, "git_worktree_origin"));
            }
            // Main repo dir is parent of the common `.git` directory.
            if let Some(main_repo) = common_dir.parent()
                && let Some(name) = main_repo.file_name().and_then(|n| n.to_str())
            {
                return Some((normalize_project_slug(name), "git_worktree_common_dir"));
            }
        }
    }
    None
}

fn resolve_rel(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

fn resolve_common_dir(gitdir: &Path) -> PathBuf {
    let commondir_file = gitdir.join("commondir");
    if commondir_file.is_file()
        && let Ok(rel) = fs::read_to_string(&commondir_file)
    {
        let trimmed = rel.trim();
        if !trimmed.is_empty() {
            let joined = resolve_rel(gitdir, trimmed);
            if let Ok(canon) = fs::canonicalize(&joined) {
                return canon;
            }
            return joined;
        }
    }
    gitdir.to_path_buf()
}

fn parse_origin_repo_slug(config_path: &Path) -> Option<String> {
    let text = fs::read_to_string(config_path).ok()?;
    let mut in_origin = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_origin = trimmed.eq_ignore_ascii_case("[remote \"origin\"]");
            continue;
        }
        if in_origin
            && let Some(url) = trimmed
                .strip_prefix("url")
                .map(str::trim)
                .and_then(|rest| rest.strip_prefix('='))
                .map(str::trim)
        {
            let cleaned = url.trim_end_matches('/').trim_end_matches(".git");
            let repo_name = cleaned
                .rsplit(['/', ':'])
                .next()
                .filter(|s| !s.is_empty())?;
            return Some(normalize_project_slug(repo_name));
        }
    }
    None
}
