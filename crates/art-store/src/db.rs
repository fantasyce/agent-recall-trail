use std::{path::Path, time::Duration};

use art_core::{ArtError, ArtResult, ensure_private_dir, ensure_private_file};
use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior};

use crate::schema::{SCHEMA_VERSION, init_schema};

const BUSY_TIMEOUT_MS: u64 = 5_000;
const MAX_BUSY_RETRIES: u32 = 6;
const MAX_WRITES_PER_MINUTE: i64 = 120;

/// Map rusqlite errors into stable `ArtError` variants.
#[allow(clippy::needless_pass_by_value)]
pub fn map_db(err: rusqlite::Error) -> ArtError {
    if let rusqlite::Error::SqliteFailure(inner, _) = &err
        && matches!(
            inner.code,
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked
        )
    {
        return ArtError::DbBusy;
    }
    ArtError::Internal(err.to_string())
}

/// Initialize a Space database file ONCE (sets `journal_mode=WAL` and runs DDL).
/// Ensures owner-only `0700` dir and `0600` file permissions.
pub fn init_database(path: &Path, space_id: &str) -> ArtResult<Connection> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let existed = path.exists();
    if existed {
        ensure_private_file(path)?;
    }
    let conn = open_rw_with_retries(path, true)?;
    if !existed {
        ensure_private_file(path)?;
    }
    // Check schema version fail-closed if newer than this binary.
    init_schema(&conn, space_id)?;
    let stored_ver: Option<String> = conn
        .query_row(
            "SELECT value FROM space_meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .ok();
    if let Some(ver) = stored_ver
        && ver.parse::<u32>().unwrap_or(0) > SCHEMA_VERSION
    {
        return Err(ArtError::SchemaTooNew);
    }
    Ok(conn)
}

/// Open a routine read-write connection WITHOUT issuing `PRAGMA journal_mode=WAL`.
/// `PRAGMA busy_timeout=5000` is ALWAYS executed FIRST.
pub fn open_rw_connection(path: &Path) -> ArtResult<Connection> {
    open_rw_with_retries(path, false)
}

fn open_rw_with_retries(path: &Path, set_wal: bool) -> ArtResult<Connection> {
    let mut last_err = None;
    for attempt in 0..=MAX_BUSY_RETRIES {
        match Connection::open(path) {
            Ok(conn) => {
                // CRITICAL: busy_timeout MUST precede every other pragma.
                let setup_res = conn.execute_batch(&format!(
                    "PRAGMA busy_timeout={BUSY_TIMEOUT_MS}; PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;"
                ));
                if let Err(err) = setup_res {
                    let mapped = map_db(err);
                    if mapped == ArtError::DbBusy && attempt < MAX_BUSY_RETRIES {
                        jitter_sleep(attempt);
                        last_err = Some(mapped);
                        continue;
                    }
                    return Err(mapped);
                }
                if set_wal {
                    let wal_res = conn
                        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=1000;");
                    if let Err(err) = wal_res {
                        let mapped = map_db(err);
                        if mapped == ArtError::DbBusy && attempt < MAX_BUSY_RETRIES {
                            jitter_sleep(attempt);
                            last_err = Some(mapped);
                            continue;
                        }
                        return Err(mapped);
                    }
                }
                return Ok(conn);
            }
            Err(err) => {
                let mapped = map_db(err);
                if mapped == ArtError::DbBusy && attempt < MAX_BUSY_RETRIES {
                    jitter_sleep(attempt);
                    last_err = Some(mapped);
                    continue;
                }
                return Err(mapped);
            }
        }
    }
    Err(last_err.unwrap_or(ArtError::DbBusy))
}

/// Open a strict read-only connection (used by `art prefetch`).
/// Never writes WAL headers or runs migrations.
pub fn open_readonly_connection(path: &Path) -> ArtResult<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).map_err(map_db)?;
    conn.execute_batch(&format!(
        "PRAGMA busy_timeout={BUSY_TIMEOUT_MS}; PRAGMA query_only=ON;"
    ))
    .map_err(map_db)?;
    Ok(conn)
}

/// Execute an `IMMEDIATE` write transaction with bounded jitter retries on `SQLITE_BUSY`.
pub fn with_write_tx<T, F>(conn: &mut Connection, mut op: F) -> ArtResult<T>
where
    F: FnMut(&Transaction<'_>) -> ArtResult<T>,
{
    for attempt in 0..=MAX_BUSY_RETRIES {
        match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
            Ok(tx) => match op(&tx) {
                Ok(val) => match tx.commit() {
                    Ok(()) => return Ok(val),
                    Err(err) => {
                        let mapped = map_db(err);
                        if mapped == ArtError::DbBusy && attempt < MAX_BUSY_RETRIES {
                            jitter_sleep(attempt);
                            continue;
                        }
                        return Err(mapped);
                    }
                },
                Err(ArtError::DbBusy) if attempt < MAX_BUSY_RETRIES => {
                    drop(tx);
                    jitter_sleep(attempt);
                }
                Err(err) => return Err(err),
            },
            Err(err) => {
                let mapped = map_db(err);
                if mapped == ArtError::DbBusy && attempt < MAX_BUSY_RETRIES {
                    jitter_sleep(attempt);
                    continue;
                }
                return Err(mapped);
            }
        }
    }
    Err(ArtError::DbBusy)
}

/// Deterministic runaway-loop burst write guard (per space + client per 60s window).
pub fn check_burst_write_limit(
    tx: &Transaction<'_>,
    space_id: &str,
    writer_client: &str,
    since_rfc3339: &str,
) -> ArtResult<()> {
    let count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM write_receipts WHERE space_id=?1 AND writer_client=?2 AND created_at >= ?3",
            rusqlite::params![space_id, writer_client, since_rfc3339],
            |row| row.get(0),
        )
        .map_err(map_db)?;
    if count >= MAX_WRITES_PER_MINUTE {
        return Err(ArtError::RateLimited(format!(
            "client '{writer_client}' exceeded {MAX_WRITES_PER_MINUTE} writes/minute in space '{space_id}'"
        )));
    }
    Ok(())
}

fn jitter_sleep(attempt: u32) {
    let base_ms = 12u64.saturating_mul(1u64 << attempt.min(5));
    let jitter_ms = u64::from(std::process::id() % 19) + u64::from(attempt * 7);
    std::thread::sleep(Duration::from_millis((base_ms + jitter_ms).min(250)));
}
