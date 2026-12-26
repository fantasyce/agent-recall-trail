//! Lossless v0.4.0 → v2.0 migration (`art migrate-v2`) and byte-exact rollback.
//!
//! Safety guarantees:
//! - Fails closed if any source SQLite DB holds an active lock (`BEGIN EXCLUSIVE` check).
//! - Snapshots source DBs via `PRAGMA wal_checkpoint(TRUNCATE)` + `rusqlite::backup::Backup`.
//! - Backs up active binary (default `~/.local/bin/art`), recording symlink targets (Nit #2).
//! - Dynamically enumerates ALL `data/art/agents/*` (records empty vaults explicitly).
//! - Preserves ALL statuses, kinds, `artm_*` IDs, `content_hash`, revisions, anchors,
//!   relations, feedback events, receipts, and active Knowledge Editions.
//! - Re-running migration is idempotent (`INSERT OR IGNORE`).
//! - `--rollback --confirm` verifies SHA-256 of every backup file before mutating target,
//!   cleans `spaces/`, and restores `config/art`, `data/art`, and the old binary byte-for-byte.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use art_core::{
    ArtError, ArtPaths, ArtResult, SpaceId, ensure_private_dir, normalize_project_slug,
    models::sha256_hex,
};
use chrono::Utc;
use rusqlite::{Connection, OpenFlags, OptionalExtension, backup::Backup, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    db::{init_database, map_db, with_write_tx},
    wiki::sync_wiki,
};

const MAX_RETAINED_BACKUPS: usize = 2;

#[derive(Debug, Clone)]
pub struct MigrateOptions {
    pub from_home: PathBuf,
    pub to_home: PathBuf,
    pub binary_path: Option<PathBuf>,
    pub dry_run: bool,
    pub confirm: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultAccounting {
    pub agent_id: String,
    pub target_space: String,
    pub writer_client: String,
    pub memories: usize,
    pub revisions: usize,
    pub relations: usize,
    pub feedback: usize,
    pub receipts: usize,
    pub empty: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationReport {
    pub dry_run: bool,
    pub from_home: String,
    pub to_home: String,
    pub backup_dir: Option<String>,
    pub vaults: Vec<VaultAccounting>,
    pub empty_vaults: Vec<String>,
    pub knowledge_editions_migrated: usize,
    pub hash_mismatches: usize,
}

#[derive(Debug, Clone)]
pub struct RollbackOptions {
    pub backup_dir: PathBuf,
    pub target_home: PathBuf,
    pub binary_path: Option<PathBuf>,
    pub confirm: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackReport {
    pub backup_dir: String,
    pub target_home: String,
    pub spaces_removed: bool,
    pub files_restored: usize,
    pub binary_restored: bool,
    pub verified_sha256: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupManifest {
    schema: String,
    created_at: String,
    from_home: String,
    binary_path: Option<String>,
    binary_is_symlink: bool,
    binary_symlink_target: Option<String>,
    files: BTreeMap<String, String>,
}

pub fn migrate_v2(opts: &MigrateOptions) -> ArtResult<MigrationReport> {
    if !opts.dry_run && !opts.confirm {
        return Err(ArtError::InvalidInput(
            "refusing migrate-v2 without --dry-run or --confirm".into(),
        ));
    }
    let agents_dir = opts.from_home.join("data/art/agents");
    let control_db = locate_control_db(&opts.from_home);

    let discovered_agents = enumerate_agent_vaults(&agents_dir)?;
    // 1. Fail-closed active-lock check across EVERY discovered DB.
    for (_, db_path) in &discovered_agents {
        ensure_no_active_lock(db_path)?;
    }
    if control_db.is_file() {
        ensure_no_active_lock(&control_db)?;
    }

    // 2. Snapshot backup (only on real --confirm run).
    let backup_dir = if !opts.dry_run && opts.confirm {
        let dir = create_snapshot_backup(opts, &discovered_agents, &control_db)?;
        prune_old_backups(&opts.to_home.join("backups"))?;
        Some(dir)
    } else {
        None
    };

    let target_paths = ArtPaths::new(&opts.to_home)?;
    let mut report = MigrationReport {
        dry_run: opts.dry_run,
        from_home: opts.from_home.display().to_string(),
        to_home: opts.to_home.display().to_string(),
        backup_dir: backup_dir.as_ref().map(|p| p.display().to_string()),
        vaults: Vec::new(),
        empty_vaults: Vec::new(),
        knowledge_editions_migrated: 0,
        hash_mismatches: 0,
    };

    let mut touched_spaces: Vec<SpaceId> = Vec::new();
    for (agent_id, src_db) in &discovered_agents {
        let (target_space_name, writer_client) = map_agent_destination(agent_id);
        let acct = migrate_single_vault(
            src_db,
            agent_id,
            &target_paths,
            &target_space_name,
            &writer_client,
            opts.dry_run,
            &mut report.hash_mismatches,
        )?;
        if acct.empty {
            report.empty_vaults.push(agent_id.clone());
        } else if !opts.dry_run {
            let sid = SpaceId::parse(&target_space_name)?;
            if !touched_spaces.contains(&sid) {
                touched_spaces.push(sid);
            }
        }
        report.vaults.push(acct);
    }

    if control_db.is_file() {
        let ed_count = migrate_knowledge_editions(
            &opts.from_home,
            &control_db,
            &target_paths,
            opts.dry_run,
        )?;
        report.knowledge_editions_migrated = ed_count;
        if ed_count > 0 && !opts.dry_run {
            let personal = SpaceId::parse("personal")?;
            if !touched_spaces.contains(&personal) {
                touched_spaces.push(personal);
            }
        }
    }

    if !opts.dry_run {
        // Ensure personal space exists even if all vaults were empty.
        let personal = SpaceId::parse("personal")?;
        if !touched_spaces.contains(&personal) {
            touched_spaces.push(personal);
        }
        for sid in &touched_spaces {
            let conn = init_database(&target_paths.space_db(sid), sid.as_str())?;
            sync_wiki(
                &conn,
                &target_paths.space_wiki_dir(sid),
                &target_paths.space_wiki_lock(sid),
            )?;
        }
        ensure_private_dir(&target_paths.config_dir())?;
        let cfg_file = target_paths.config_file();
        let cfg = json!({
            "schema": "art.config.v2",
            "home": target_paths.root(),
            "default_space": "personal",
            "project_aliases": {}
        });
        fs::write(&cfg_file, serde_json::to_vec_pretty(&cfg).unwrap_or_default())
            .map_err(|e| ArtError::Io(e.to_string()))?;
        // Preserve existing embedding.json if migrating to a separate directory.
        let src_emb = opts.from_home.join("config/art/embedding.json");
        let dst_emb = target_paths.embedding_config();
        if src_emb.is_file() && src_emb != dst_emb && !dst_emb.exists() {
            let _ = fs::copy(&src_emb, &dst_emb);
        }
    }

    Ok(report)
}

pub fn rollback_v2(opts: &RollbackOptions) -> ArtResult<RollbackReport> {
    if !opts.confirm {
        return Err(ArtError::InvalidInput(
            "refusing rollback without --confirm".into(),
        ));
    }
    let manifest_path = opts.backup_dir.join("manifest.json");
    let manifest_bytes = fs::read(&manifest_path)
        .map_err(|e| ArtError::Io(format!("cannot read backup manifest: {e}")))?;
    let manifest: BackupManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| ArtError::InvalidInput(format!("invalid backup manifest: {e}")))?;

    // Verify SHA-256 of EVERY backed-up file before touching target.
    for (rel, expected_sha) in &manifest.files {
        let path = opts.backup_dir.join(rel);
        let actual = sha256_file(&path)?;
        if actual != *expected_sha {
            return Err(ArtError::Internal(format!(
                "backup checksum mismatch for {rel}: expected {expected_sha}, got {actual}"
            )));
        }
    }

    // Remove generated spaces/.
    let spaces_dir = opts.target_home.join("spaces");
    let spaces_removed = if spaces_dir.exists() {
        fs::remove_dir_all(&spaces_dir).map_err(|e| ArtError::Io(e.to_string()))?;
        true
    } else {
        false
    };

    // Replace config/art and data/art from backup snapshot.
    for sub in ["config/art", "data/art"] {
        let dst = opts.target_home.join(sub);
        if dst.exists() {
            fs::remove_dir_all(&dst).map_err(|e| ArtError::Io(e.to_string()))?;
        }
        let src = opts.backup_dir.join(sub);
        if src.is_dir() {
            copy_dir_recursive(&src, &dst)?;
        }
    }

    // Restore files listed in manifest and verify SHA-256.
    let mut files_restored = 0usize;
    let mut binary_restored = false;
    for (rel, expected_sha) in &manifest.files {
        if rel == "bin/art" {
            let target_bin = opts
                .binary_path
                .clone()
                .or_else(|| manifest.binary_path.as_deref().map(PathBuf::from));
            if let Some(bin_path) = target_bin {
                if let Some(parent) = bin_path.parent() {
                    fs::create_dir_all(parent).map_err(|e| ArtError::Io(e.to_string()))?;
                }
                if bin_path.exists() || fs::symlink_metadata(&bin_path).is_ok() {
                    let _ = fs::remove_file(&bin_path);
                }
                if manifest.binary_is_symlink
                    && let Some(sym_target) = manifest.binary_symlink_target.as_deref()
                {
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(sym_target, &bin_path)
                        .map_err(|e| ArtError::Io(e.to_string()))?;
                    binary_restored = true;
                } else {
                    fs::copy(opts.backup_dir.join(rel), &bin_path)
                        .map_err(|e| ArtError::Io(e.to_string()))?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755));
                    }
                    let got = sha256_file(&bin_path)?;
                    if got != *expected_sha {
                        return Err(ArtError::Internal(
                            "restored binary SHA-256 mismatch".into(),
                        ));
                    }
                    binary_restored = true;
                }
            }
            continue;
        }
        let restored = opts.target_home.join(rel);
        if restored.is_file() {
            let got = sha256_file(&restored)?;
            if got != *expected_sha {
                return Err(ArtError::Internal(format!(
                    "restored file SHA-256 mismatch for {rel}"
                )));
            }
            files_restored += 1;
        }
    }

    Ok(RollbackReport {
        backup_dir: opts.backup_dir.display().to_string(),
        target_home: opts.target_home.display().to_string(),
        spaces_removed,
        files_restored,
        binary_restored,
        verified_sha256: true,
    })
}

fn enumerate_agent_vaults(agents_dir: &Path) -> ArtResult<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    if !agents_dir.is_dir() {
        return Ok(out);
    }
    for entry in fs::read_dir(agents_dir).map_err(|e| ArtError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| ArtError::Io(e.to_string()))?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let db = path.join("art.sqlite3");
        if db.is_file()
            && let Some(name) = entry.file_name().to_str()
        {
            out.push((name.to_owned(), db));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn map_agent_destination(agent_id: &str) -> (String, String) {
    match agent_id {
        "financial-pa" => ("financial-pa".into(), "financial-pa".into()),
        "antigravity-primary" => ("personal".into(), "antigravity".into()),
        "codex-primary" => ("personal".into(), "codex".into()),
        "dsh-primary" => ("personal".into(), "dsh".into()),
        other => ("personal".into(), normalize_project_slug(other)),
    }
}

/// Fail-closed check: opens with `busy_timeout=0` and tries `BEGIN EXCLUSIVE`.
fn ensure_no_active_lock(db_path: &Path) -> ArtResult<()> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(map_db)?;
    conn.execute_batch("PRAGMA busy_timeout=0;").map_err(map_db)?;
    if let Err(err) = conn.execute_batch("BEGIN EXCLUSIVE; ROLLBACK;") {
        let mapped = map_db(err);
        if mapped == ArtError::DbBusy {
            return Err(ArtError::DbBusy);
        }
        return Err(mapped);
    }
    Ok(())
}

fn create_snapshot_backup(
    opts: &MigrateOptions,
    vaults: &[(String, PathBuf)],
    control_db: &Path,
) -> ArtResult<PathBuf> {
    let ts = Utc::now().format("%Y%m%dT%H%M%S%3fZ").to_string();
    let backups_root = opts.to_home.join("backups");
    let mut backup_dir = backups_root.join(format!("v0.4.0-{ts}"));
    let mut seq = 1u32;
    while backup_dir.exists() {
        backup_dir = backups_root.join(format!("v0.4.0-{ts}-{seq}"));
        seq += 1;
    }
    ensure_private_dir(&backup_dir)?;

    let mut files = BTreeMap::new();

    // Backup config/art and data/art non-DB files (plus historical *.pre-v4*.sqlite3 archives).
    for sub in ["config/art", "data/art"] {
        let src = opts.from_home.join(sub);
        if src.is_dir() {
            copy_dir_skip_sqlite_wal(&src, &backup_dir.join(sub))?;
        }
    }

    // Online-backup every discovered active SQLite DB after WAL checkpoint.
    let mut all_dbs: Vec<PathBuf> = vaults.iter().map(|(_, p)| p.clone()).collect();
    if control_db.is_file() {
        all_dbs.push(control_db.to_path_buf());
    }
    let idx_db = opts.from_home.join("data/art/index/knowledge.sqlite3");
    if idx_db.is_file() {
        all_dbs.push(idx_db);
    }
    for db in &all_dbs {
        if let Ok(rel) = db.strip_prefix(&opts.from_home) {
            let dst = backup_dir.join(rel);
            if let Some(parent) = dst.parent() {
                ensure_private_dir(parent)?;
            }
            online_backup_sqlite(db, &dst)?;
        }
    }

    // Record checksums for all backed-up files under config/art and data/art.
    for sub in ["config/art", "data/art"] {
        let root = backup_dir.join(sub);
        if root.is_dir() {
            record_checksums(&backup_dir, &root, &mut files)?;
        }
    }

    // Backup active binary (Reviewer Nit #2).
    let mut binary_is_symlink = false;
    let mut binary_symlink_target = None;
    let bin_path_str = opts.binary_path.as_ref().map(|p| p.display().to_string());
    if let Some(bin_path) = opts.binary_path.as_deref()
        && let Ok(meta) = fs::symlink_metadata(bin_path)
    {
        let bin_dst = backup_dir.join("bin/art");
        ensure_private_dir(&backup_dir.join("bin"))?;
        if meta.file_type().is_symlink() {
            binary_is_symlink = true;
            if let Ok(target) = fs::read_link(bin_path) {
                binary_symlink_target = Some(target.display().to_string());
            }
        }
        if bin_path.is_file() || meta.file_type().is_symlink() {
            let resolved = fs::canonicalize(bin_path).unwrap_or_else(|_| bin_path.to_path_buf());
            if resolved.is_file() {
                fs::copy(&resolved, &bin_dst).map_err(|e| ArtError::Io(e.to_string()))?;
                files.insert("bin/art".into(), sha256_file(&bin_dst)?);
            }
        }
    }

    let manifest = BackupManifest {
        schema: "art.backup.v0.4.0".into(),
        created_at: Utc::now().to_rfc3339(),
        from_home: opts.from_home.display().to_string(),
        binary_path: bin_path_str,
        binary_is_symlink,
        binary_symlink_target,
        files,
    };
    fs::write(
        backup_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
    )
    .map_err(|e| ArtError::Io(e.to_string()))?;
    Ok(backup_dir)
}

fn online_backup_sqlite(src_path: &Path, dst_path: &Path) -> ArtResult<()> {
    let src = Connection::open_with_flags(src_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(map_db)?;
    let _ = src.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    let mut dst = Connection::open(dst_path).map_err(map_db)?;
    {
        let backup = Backup::new(&src, &mut dst).map_err(map_db)?;
        backup
            .run_to_completion(100, Duration::from_millis(5), None)
            .map_err(map_db)?;
    }
    Ok(())
}

fn prune_old_backups(backups_dir: &Path) -> ArtResult<()> {
    if !backups_dir.is_dir() {
        return Ok(());
    }
    let mut dirs: Vec<PathBuf> = fs::read_dir(backups_dir)
        .map_err(|e| ArtError::Io(e.to_string()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("v0.4.0-"))
        })
        .collect();
    dirs.sort();
    while dirs.len() > MAX_RETAINED_BACKUPS {
        let oldest = dirs.remove(0);
        let _ = fs::remove_dir_all(oldest);
    }
    Ok(())
}

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
        params![table],
        |_| Ok(()),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

fn migrate_single_vault(
    src_db: &Path,
    agent_id: &str,
    target_paths: &ArtPaths,
    target_space: &str,
    writer_client: &str,
    dry_run: bool,
    hash_mismatches: &mut usize,
) -> ArtResult<VaultAccounting> {
    let src = Connection::open_with_flags(src_db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(map_db)?;

    let mut acct = VaultAccounting {
        agent_id: agent_id.to_owned(),
        target_space: target_space.to_owned(),
        writer_client: writer_client.to_owned(),
        memories: 0,
        revisions: 0,
        relations: 0,
        feedback: 0,
        receipts: 0,
        empty: false,
    };

    if !table_exists(&src, "memory_artifacts") {
        acct.empty = true;
        return Ok(acct);
    }

    // Load anchors grouped by (memory_id, revision) if tables exist.
    let anchors_by_mem = load_legacy_anchors(&src);

    let mem_rows: Vec<LegacyMemoryRow> = {
        let mut stmt = src
            .prepare(
                "SELECT id, kind, status, title, summary, scope_type, scope_key, sensitivity,
                        valid_until, current_revision, current_hash, artifact_json,
                        created_at, updated_at, superseded_by
                 FROM memory_artifacts",
            )
            .map_err(map_db)?;
        stmt.query_map([], |r| {
            Ok(LegacyMemoryRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                status: r.get(2)?,
                title: r.get(3)?,
                summary: r.get(4)?,
                scope_type: r.get(5)?,
                scope_key: r.get(6)?,
                sensitivity: r.get(7)?,
                valid_until: r.get(8)?,
                current_revision: r.get(9)?,
                current_hash: r.get(10)?,
                artifact_json: r.get(11)?,
                created_at: r.get(12)?,
                updated_at: r.get(13)?,
                superseded_by: r.get(14)?,
            })
        })
        .map_err(map_db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_db)?
    };
    acct.memories = mem_rows.len();

    let rev_rows: Vec<(String, u32, String, String, String, String, String)> =
        if table_exists(&src, "memory_revisions") {
            let mut stmt = src
                .prepare(
                    "SELECT memory_id, revision, canonical_json, content_hash, changed_by, change_reason, changed_at
                     FROM memory_revisions",
                )
                .map_err(map_db)?;
            stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })
            .map_err(map_db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_db)?
        } else {
            Vec::new()
        };
    acct.revisions = rev_rows.len();

    let relation_rows: Vec<(String, String, String, String)> = if table_exists(&src, "memory_relations") {
        let mut stmt = src
            .prepare("SELECT from_memory_id, relation_type, to_memory_id, created_at FROM memory_relations")
            .map_err(map_db)?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(map_db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_db)?
    } else {
        Vec::new()
    };
    acct.relations = relation_rows.len();

    let fb_rows: Vec<(String, String, String, String, Option<String>, String)> =
        if table_exists(&src, "feedback_events") {
            let mut stmt = src
                .prepare(
                    "SELECT id, subject_type, subject_id, signal, safe_note, created_at
                     FROM feedback_events",
                )
                .map_err(map_db)?;
            stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .map_err(map_db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_db)?
        } else {
            Vec::new()
        };
    acct.feedback = fb_rows.len();

    let cap_receipts: Vec<(String, String, String, String, Option<String>, String)> =
        if table_exists(&src, "capture_receipts") {
            let mut stmt = src
                .prepare(
                    "SELECT id, idempotency_key, payload_hash, accepted_memory_id, rejection_code, received_at
                     FROM capture_receipts",
                )
                .map_err(map_db)?;
            stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .map_err(map_db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_db)?
        } else {
            Vec::new()
        };
    acct.receipts = cap_receipts.len();

    let intake_receipts: Vec<(String, String, String, String, Option<String>, String)> =
        if table_exists(&src, "memory_intake_receipts") {
            let mut stmt = src
                .prepare(
                    "SELECT receipt_id, idempotency_key, payload_hash, disposition, memory_id, received_at
                     FROM memory_intake_receipts",
                )
                .map_err(map_db)?;
            stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .map_err(map_db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_db)?
        } else {
            Vec::new()
        };
    acct.receipts += intake_receipts.len();

    if acct.memories == 0 && acct.feedback == 0 && acct.receipts == 0 {
        acct.empty = true;
        return Ok(acct);
    }
    if dry_run {
        return Ok(acct);
    }

    let sid = SpaceId::parse(target_space)?;
    let mut dst = init_database(&target_paths.space_db(&sid), sid.as_str())?;
    with_write_tx(&mut dst, |tx| {
        for m in &mem_rows {
            let project = normalize_project_slug(&m.scope_key);
            let scope_json = json!({ "type": m.scope_type, "key": m.scope_key }).to_string();
            let payload_json = extract_payload_json(&m.artifact_json);
            let anchors = anchors_by_mem
                .get(&m.id)
                .cloned()
                .unwrap_or_default();
            let anchors_json = serde_json::to_string(&anchors).unwrap_or_else(|_| "[]".into());
            tx.execute(
                "INSERT OR IGNORE INTO memories(id, space_id, project, kind, title, summary, payload_json, scope_json,
                 sensitivity, entities_json, anchors_json, writer_client, observed_at, ingested_at, valid_until,
                 revision, status, superseded_by, content_hash)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'[]',?10,?11,?12,?13,?14,?15,?16,?17,?18)",
                params![
                    m.id,
                    target_space,
                    project,
                    m.kind,
                    m.title,
                    m.summary,
                    payload_json,
                    scope_json,
                    m.sensitivity,
                    anchors_json,
                    writer_client,
                    m.created_at,
                    m.updated_at,
                    m.valid_until,
                    m.current_revision,
                    m.status,
                    m.superseded_by,
                    m.current_hash,
                ],
            )
            .map_err(map_db)?;

            // Verify content_hash preserved verbatim.
            let stored_hash: Option<String> = tx
                .query_row(
                    "SELECT content_hash FROM memories WHERE id = ?1",
                    params![m.id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_db)?;
            if stored_hash.as_deref() != Some(m.current_hash.as_str()) {
                *hash_mismatches += 1;
            }

            if m.status == "active" {
                tx.execute(
                    "DELETE FROM search_fts WHERE item_kind='memory' AND item_id=?1",
                    params![m.id],
                )
                .map_err(map_db)?;
                tx.execute(
                    "INSERT INTO search_fts(item_kind, item_id, project, title, body) VALUES ('memory', ?1, ?2, ?3, ?4)",
                    params![m.id, project, m.title, m.summary],
                )
                .map_err(map_db)?;
            }
        }

        for (mid, rev, canon, chash, _by, reason, changed_at) in &rev_rows {
            let payload_json = extract_payload_json(canon);
            tx.execute(
                "INSERT OR IGNORE INTO memory_revisions(memory_id, revision, payload_json, content_hash, writer_client, reason, changed_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![mid, rev, payload_json, chash, writer_client, reason, changed_at],
            )
            .map_err(map_db)?;
        }

        for (from_id, rel_type, to_id, created_at) in &relation_rows {
            tx.execute(
                "INSERT OR IGNORE INTO relations(src_kind, src_id, rel_type, dst_kind, dst_id, created_at)
                 VALUES ('memory', ?1, ?2, 'memory', ?3, ?4)",
                params![from_id, rel_type, to_id, created_at],
            )
            .map_err(map_db)?;
        }

        for (fid, stype, sid_val, signal, note, created_at) in &fb_rows {
            let item_kind = match stype.as_str() {
                "knowledge" | "doc" => "doc",
                "bullet" => "bullet",
                _ => "memory",
            };
            let idem = format!("migrated-fb-{fid}");
            tx.execute(
                "INSERT OR IGNORE INTO feedback_events(id, item_kind, item_id, signal, safe_note, writer_client, idempotency_key, created_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![fid, item_kind, sid_val, signal, note, writer_client, idem, created_at],
            )
            .map_err(map_db)?;
        }

        for (rid, idem, phash, mem_id, rej, recv_at) in &cap_receipts {
            let disp = if rej.is_some() { "rejected" } else { "activated" };
            tx.execute(
                "INSERT OR IGNORE INTO write_receipts(space_id, writer_client, idempotency_key, operation, target_ref, payload_hash, receipt_id, disposition, reason, created_at)
                 VALUES (?1,?2,?3,'capture',?4,?5,?6,?7,?8,?9)",
                params![
                    target_space,
                    writer_client,
                    idem,
                    format!("memory:{mem_id}@1"),
                    phash,
                    rid,
                    disp,
                    rej.as_deref().unwrap_or("migrated"),
                    recv_at,
                ],
            )
            .map_err(map_db)?;
        }

        for (rid, idem, phash, disp, mem_id, recv_at) in &intake_receipts {
            let tref = mem_id
                .as_deref()
                .map_or_else(|| "none".into(), |id| format!("memory:{id}@1"));
            tx.execute(
                "INSERT OR IGNORE INTO write_receipts(space_id, writer_client, idempotency_key, operation, target_ref, payload_hash, receipt_id, disposition, reason, created_at)
                 VALUES (?1,?2,?3,'capture',?4,?5,?6,?7,'migrated_intake',?8)",
                params![target_space, writer_client, idem, tref, phash, rid, disp, recv_at],
            )
            .map_err(map_db)?;
        }

        Ok(())
    })?;

    Ok(acct)
}

fn migrate_knowledge_editions(
    from_home: &Path,
    control_db: &Path,
    target_paths: &ArtPaths,
    dry_run: bool,
) -> ArtResult<usize> {
    let conn = Connection::open_with_flags(control_db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(map_db)?;
    if !table_exists(&conn, "edition_projections") {
        return Ok(0);
    }
    let rows: Vec<(String, String, u32, String, String, String, String)> = {
        let mut stmt = conn
            .prepare(
                "SELECT edition_id, knowledge_key, edition_number, title, markdown_path, manifest_path, published_at
                 FROM edition_projections
                 WHERE current = 1 AND revoked = 0",
            )
            .map_err(map_db)?;
        stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .map_err(map_db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_db)?
    };
    if dry_run || rows.is_empty() {
        return Ok(rows.len());
    }

    let personal = SpaceId::parse("personal")?;
    let mut dst = init_database(&target_paths.space_db(&personal), personal.as_str())?;
    let mut count = 0usize;
    with_write_tx(&mut dst, |tx| {
        for (_ed_id, key, _ed_num, title, md_path_raw, manifest_path_raw, pub_at) in &rows {
            let doc_key = normalize_project_slug(key);
            let md_path = resolve_edition_path(from_home, control_db, md_path_raw);
            let markdown = fs::read_to_string(&md_path).map_err(|e| {
                ArtError::Io(format!(
                    "missing active Knowledge Edition markdown for '{key}' at {}: {e}",
                    md_path.display()
                ))
            })?;
            if markdown.trim().is_empty() {
                return Err(ArtError::Io(format!(
                    "active Knowledge Edition markdown for '{key}' is empty at {}",
                    md_path.display()
                )));
            }
            let manifest_path = resolve_edition_path(from_home, control_db, manifest_path_raw);
            let (applicability, source_refs_json) = fs::read(&manifest_path)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .map_or_else(
                    || ("migrated_from_v0.4.0".into(), "[]".into()),
                    |v| {
                        let app = v
                            .get("applicability")
                            .and_then(Value::as_str)
                            .unwrap_or("migrated_from_v0.4.0")
                            .to_owned();
                        let refs = v
                            .get("source_refs")
                            .map_or_else(|| "[]".into(), Value::to_string);
                        (app, refs)
                    },
                );
            let sha = sha256_hex(&markdown);
            tx.execute(
                "INSERT OR IGNORE INTO documents(doc_key, space_id, project, title, applicability, markdown, source_refs_json,
                 writer_client, revision, sha256, updated_at, status)
                 VALUES (?1,'personal','global',?2,?3,?4,?5,'migrated',1,?6,?7,'active')",
                params![doc_key, title, applicability, markdown, source_refs_json, sha, pub_at],
            )
            .map_err(map_db)?;
            tx.execute(
                "INSERT OR IGNORE INTO document_revisions(doc_key, revision, title, applicability, markdown, sha256, writer_client, changed_at)
                 VALUES (?1,1,?2,?3,?4,?5,'migrated',?6)",
                params![doc_key, title, applicability, markdown, sha, pub_at],
            )
            .map_err(map_db)?;
            tx.execute(
                "DELETE FROM search_fts WHERE item_kind='doc' AND item_id=?1",
                params![doc_key],
            )
            .map_err(map_db)?;
            tx.execute(
                "INSERT INTO search_fts(item_kind, item_id, project, title, body) VALUES ('doc', ?1, 'global', ?2, ?3)",
                params![doc_key, title, format!("{applicability}\n{markdown}")],
            )
            .map_err(map_db)?;
            count += 1;
        }
        Ok(())
    })?;
    Ok(count)
}

fn locate_control_db(from_home: &Path) -> PathBuf {
    let primary = from_home.join("data/art/knowledge-vault/art-control.sqlite3");
    if primary.is_file() {
        return primary;
    }
    from_home.join("data/art/control/art-control.sqlite3")
}

fn resolve_edition_path(from_home: &Path, control_db: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() && p.is_file() {
        return p.to_path_buf();
    }
    if let Some(parent) = control_db.parent() {
        let rel_to_ctrl = parent.join(raw);
        if rel_to_ctrl.is_file() {
            return rel_to_ctrl;
        }
    }
    let rel_to_kv = from_home.join("data/art/knowledge-vault").join(raw);
    if rel_to_kv.is_file() {
        return rel_to_kv;
    }
    from_home.join(raw.trim_start_matches('/'))
}

fn load_legacy_anchors(src: &Connection) -> HashMap<String, Vec<Value>> {
    let mut map: HashMap<String, Vec<Value>> = HashMap::new();
    if !table_exists(src, "source_anchors") || !table_exists(src, "memory_anchor_links") {
        return map;
    }
    let Ok(mut stmt) = src.prepare(
        "SELECT l.memory_id, a.id, a.kind, a.locator, a.source_version, a.source_digest, a.excerpt, a.metadata_json, a.observed_at
         FROM memory_anchor_links l
         JOIN source_anchors a ON a.id = l.anchor_id",
    ) else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, String>(8)?,
        ))
    }) else {
        return map;
    };
    for row in rows.flatten() {
        let (mid, id, kind, locator, ver, digest, excerpt, meta_raw, obs) = row;
        let meta: Value = serde_json::from_str(&meta_raw).unwrap_or_else(|_| json!({}));
        map.entry(mid).or_default().push(json!({
            "id": id,
            "kind": kind,
            "locator": locator,
            "source_version": ver,
            "source_digest": digest,
            "excerpt": excerpt,
            "metadata": meta,
            "observed_at": obs,
        }));
    }
    map
}

fn extract_payload_json(raw: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(raw)
        && let Some(payload) = val.get("payload")
    {
        return payload.to_string();
    }
    raw.to_owned()
}

struct LegacyMemoryRow {
    id: String,
    kind: String,
    status: String,
    title: String,
    summary: String,
    scope_type: String,
    scope_key: String,
    sensitivity: String,
    valid_until: Option<String>,
    current_revision: u32,
    current_hash: String,
    artifact_json: String,
    created_at: String,
    updated_at: String,
    superseded_by: Option<String>,
}

fn copy_dir_skip_sqlite_wal(src: &Path, dst: &Path) -> ArtResult<()> {
    ensure_private_dir(dst)?;
    for entry in fs::read_dir(src).map_err(|e| ArtError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| ArtError::Io(e.to_string()))?;
        let p = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if p.is_dir() {
            copy_dir_skip_sqlite_wal(&p, &dst.join(&name))?;
        } else if name_str != "art.sqlite3"
            && name_str != "art-control.sqlite3"
            && name_str != "knowledge.sqlite3"
            && !name_str.ends_with(".sqlite3-wal")
            && !name_str.ends_with(".sqlite3-shm")
        {
            fs::copy(&p, dst.join(&name)).map_err(|e| ArtError::Io(e.to_string()))?;
        }
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> ArtResult<()> {
    ensure_private_dir(dst)?;
    for entry in fs::read_dir(src).map_err(|e| ArtError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| ArtError::Io(e.to_string()))?;
        let p = entry.path();
        let name = entry.file_name();
        if p.is_dir() {
            copy_dir_recursive(&p, &dst.join(name))?;
        } else {
            fs::copy(&p, dst.join(name)).map_err(|e| ArtError::Io(e.to_string()))?;
        }
    }
    Ok(())
}

fn record_checksums(
    base: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, String>,
) -> ArtResult<()> {
    for entry in fs::read_dir(dir).map_err(|e| ArtError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| ArtError::Io(e.to_string()))?;
        let p = entry.path();
        if p.is_dir() {
            record_checksums(base, &p, out)?;
        } else if p.is_file()
            && let Ok(rel) = p.strip_prefix(base)
        {
            out.insert(rel.display().to_string(), sha256_file(&p)?);
        }
    }
    Ok(())
}

fn sha256_file(path: &Path) -> ArtResult<String> {
    let bytes = fs::read(path).map_err(|e| ArtError::Io(e.to_string()))?;
    Ok(hex::encode(Sha256::digest(&bytes)))
}
