//! Safe file-snapshot drift probe (hot path: zero `git` subprocesses)
//! and cold-path batched `git cat-file --batch-check` checker.

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

use art_core::{AnchorKind, SourceAnchor};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAX_DRIFT_FILE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftStatus {
    Clean,
    FileModified,
    FileMissing,
    SkippedOutOfScope,
    SkippedOversized,
    GitMismatch,
    GitMissing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriftCheck {
    pub locator: String,
    pub status: DriftStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Hot-path pure-filesystem anchor probe for `art_recall`.
/// - Zero `git` subprocesses.
/// - Confines all paths strictly inside canonicalized `cwd`.
/// - Rejects symlinks anywhere beneath `cwd` and files exceeding 4 MiB.
pub fn probe_anchors_in_cwd(anchors: &[SourceAnchor], cwd: &Path) -> Vec<DriftCheck> {
    let Ok(canon_cwd) = fs::canonicalize(cwd) else {
        return Vec::new();
    };
    let mut results = Vec::new();
    for anchor in anchors {
        if anchor.kind != AnchorKind::FileSnapshot {
            continue;
        }
        results.push(probe_single_file_anchor(anchor, &canon_cwd));
    }
    results
}

fn probe_single_file_anchor(anchor: &SourceAnchor, canon_cwd: &Path) -> DriftCheck {
    let raw_locator = Path::new(&anchor.locator);
    let candidate = if raw_locator.is_absolute() {
        raw_locator.to_path_buf()
    } else {
        canon_cwd.join(raw_locator)
    };

    // Quick parent-dir escape rejection.
    if candidate
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return DriftCheck {
            locator: anchor.locator.clone(),
            status: DriftStatus::SkippedOutOfScope,
            detail: Some("parent_traversal_rejected".into()),
        };
    }

    // If absolute path is not even textually under canon_cwd, check symlink_metadata first
    // and reject if outside.
    if let Ok(rel) = candidate.strip_prefix(canon_cwd) {
        // Walk each path component under canon_cwd to reject intermediate symlinks.
        let mut cur = canon_cwd.to_path_buf();
        for comp in rel.components() {
            cur.push(comp);
            match fs::symlink_metadata(&cur) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return DriftCheck {
                        locator: anchor.locator.clone(),
                        status: DriftStatus::SkippedOutOfScope,
                        detail: Some("symlink_rejected".into()),
                    };
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    } else {
        return DriftCheck {
            locator: anchor.locator.clone(),
            status: DriftStatus::SkippedOutOfScope,
            detail: Some("outside_cwd".into()),
        };
    }

    match fs::symlink_metadata(&candidate) {
        Err(_) => {
            // Confirm closest existing ancestor is still inside canon_cwd.
            if let Some(anc) = closest_existing_ancestor(&candidate)
                && let Ok(canon_anc) = fs::canonicalize(anc)
                && !canon_anc.starts_with(canon_cwd)
            {
                return DriftCheck {
                    locator: anchor.locator.clone(),
                    status: DriftStatus::SkippedOutOfScope,
                    detail: Some("outside_cwd".into()),
                };
            }
            DriftCheck {
                locator: anchor.locator.clone(),
                status: DriftStatus::FileMissing,
                detail: Some("anchored_file_missing".into()),
            }
        }
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return DriftCheck {
                    locator: anchor.locator.clone(),
                    status: DriftStatus::SkippedOutOfScope,
                    detail: Some("not_regular_file".into()),
                };
            }
            let Ok(canon_target) = fs::canonicalize(&candidate) else {
                return DriftCheck {
                    locator: anchor.locator.clone(),
                    status: DriftStatus::SkippedOutOfScope,
                    detail: Some("canonicalize_failed".into()),
                };
            };
            if !canon_target.starts_with(canon_cwd) {
                return DriftCheck {
                    locator: anchor.locator.clone(),
                    status: DriftStatus::SkippedOutOfScope,
                    detail: Some("outside_cwd".into()),
                };
            }
            if meta.len() > MAX_DRIFT_FILE_BYTES {
                return DriftCheck {
                    locator: anchor.locator.clone(),
                    status: DriftStatus::SkippedOversized,
                    detail: Some(format!("exceeds_{MAX_DRIFT_FILE_BYTES}_bytes")),
                };
            }
            let Some(expected_raw) = anchor.source_digest.as_deref() else {
                return DriftCheck {
                    locator: anchor.locator.clone(),
                    status: DriftStatus::Clean,
                    detail: None,
                };
            };
            let expected = expected_raw
                .strip_prefix("sha256:")
                .or_else(|| expected_raw.strip_prefix("SHA256:"))
                .unwrap_or(expected_raw)
                .trim()
                .to_ascii_lowercase();
            let Ok(bytes) = fs::read(&canon_target) else {
                return DriftCheck {
                    locator: anchor.locator.clone(),
                    status: DriftStatus::FileMissing,
                    detail: Some("unreadable".into()),
                };
            };
            let actual = hex::encode(Sha256::digest(&bytes));
            if actual == expected {
                DriftCheck {
                    locator: anchor.locator.clone(),
                    status: DriftStatus::Clean,
                    detail: None,
                }
            } else {
                DriftCheck {
                    locator: anchor.locator.clone(),
                    status: DriftStatus::FileModified,
                    detail: Some("sha256_mismatch".into()),
                }
            }
        }
    }
}

fn closest_existing_ancestor(path: &Path) -> Option<PathBuf> {
    path.ancestors().find(|p| p.exists()).map(Path::to_path_buf)
}

/// Summarize a list of drift checks into an optional user-visible warning string.
pub fn summarize_drift_warning(checks: &[DriftCheck]) -> Option<String> {
    let issues: Vec<String> = checks
        .iter()
        .filter(|c| !matches!(c.status, DriftStatus::Clean))
        .map(|c| {
            let label = match c.status {
                DriftStatus::FileModified => "modified",
                DriftStatus::FileMissing => "missing",
                DriftStatus::SkippedOutOfScope => "skipped_out_of_scope",
                DriftStatus::SkippedOversized => "skipped_oversized",
                DriftStatus::GitMismatch => "git_mismatch",
                DriftStatus::GitMissing => "git_missing",
                DriftStatus::Clean => "clean",
            };
            format!("{} ({label})", c.locator)
        })
        .collect();
    if issues.is_empty() {
        None
    } else {
        Some(format!("anchor drift detected: {}", issues.join(", ")))
    }
}

/// Cold-path batched `git cat-file --batch-check` for `art dream --check-anchors`.
/// Uses a SINGLE `git` subprocess for all objects.
pub fn check_git_objects(repo_cwd: &Path, objects: &[String]) -> BTreeMap<String, DriftStatus> {
    let mut out = BTreeMap::new();
    if objects.is_empty() {
        return out;
    }
    let Ok(mut child) = Command::new("git")
        .args(["cat-file", "--batch-check"])
        .current_dir(repo_cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        for obj in objects {
            out.insert(obj.clone(), DriftStatus::GitMissing);
        }
        return out;
    };

    if let Some(mut stdin) = child.stdin.take() {
        for obj in objects {
            let _ = writeln!(stdin, "{obj}");
        }
    }

    let Ok(output) = child.wait_with_output() else {
        for obj in objects {
            out.insert(obj.clone(), DriftStatus::GitMissing);
        }
        return out;
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    for (obj, line) in objects.iter().zip(stdout.lines()) {
        if line.ends_with(" missing") {
            out.insert(obj.clone(), DriftStatus::GitMissing);
        } else if line.split_whitespace().count() >= 3 {
            out.insert(obj.clone(), DriftStatus::Clean);
        } else {
            out.insert(obj.clone(), DriftStatus::GitMismatch);
        }
    }
    out
}
