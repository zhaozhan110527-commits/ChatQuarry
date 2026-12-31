//! SQLite Schema v1 storage engine, single-writer lock, read-only preflight,
//! structural schema verification, migrations, and capability probes.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;
use fs2::FileExt;
use rusqlite::{params, Connection, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::domain::{
    AccountScope, CoreError, FtsCapabilities, IdentityKeySource, ImportReadinessSummary,
    VaultHealth,
};
use crate::{
    CURRENT_INDEX_VERSION, CURRENT_NORMALIZATION_VERSION, CURRENT_SCHEMA_VERSION,
    CURRENT_TOKENIZER_VERSION, MIN_COMPATIBLE_SCHEMA_VERSION,
};

pub(crate) const DB_FILENAME: &str = "archive.sqlite3";
pub(crate) const WAL_FILENAME: &str = "archive.sqlite3-wal";
pub(crate) const SHM_FILENAME: &str = "archive.sqlite3-shm";
const LOCK_FILENAME: &str = "vault.lock";
const RESTORE_TMP_FILENAME: &str = "archive.sqlite3.restore-tmp";
const ROLLBACK_PREV_FILENAME: &str = "archive.sqlite3.rollback-prev";
const SIBLING_KEYS_DIRNAME: &str = ".cq-keys";
const IDENTITY_KEY_VERSION_KEYED: u32 = 1;
const MIGRATION_0001_SQL: &str = include_str!("../../../migrations/0001_init.sql");

/// Computes standard RFC 2104 HMAC-SHA256 over `msg` using `key`.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    let out = outer.finalize();

    // Clear stack copies of key blocks.
    for b in &mut k_block {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    for b in &mut ipad {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    for b in &mut opad {
        unsafe { std::ptr::write_volatile(b, 0) };
    }

    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// Constant-time byte-slice comparison to avoid timing side-channels on MAC checks.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn generate_random_secret_32() -> [u8; 32] {
    // Combine 4 independent OS-CSPRNG UUIDv4 values (488 entropy bits) via SHA-256 -> 256 uniform bits.
    let mut hasher = Sha256::new();
    hasher.update(b"cq-vault-secret-gen-v1\0");
    for _ in 0..4 {
        hasher.update(Uuid::new_v4().as_bytes());
    }
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn compute_key_check_hex(secret: &[u8; 32], vault_id: &str) -> String {
    let mut msg = Vec::with_capacity(32 + vault_id.len());
    let domain = b"cq-key-check-v1";
    msg.extend_from_slice(&(domain.len() as u64).to_le_bytes());
    msg.extend_from_slice(domain);
    msg.extend_from_slice(&(vault_id.len() as u64).to_le_bytes());
    msg.extend_from_slice(vault_id.as_bytes());
    let mac = hmac_sha256(secret, &msg);
    let mut out = String::with_capacity(64);
    for byte in mac {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn is_safe_key_filename_id(vault_id: &str) -> bool {
    !vault_id.is_empty()
        && vault_id.len() <= 128
        && vault_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn resolve_key_dir(vault_dir: &Path, key_source: &IdentityKeySource) -> Option<PathBuf> {
    match key_source {
        IdentityKeySource::Unavailable => None,
        IdentityKeySource::PrivateKeyDir(dir) => Some(dir.clone()),
        IdentityKeySource::DefaultSiblingDir => {
            vault_dir.parent().map(|p| p.join(SIBLING_KEYS_DIRNAME))
        }
    }
}

fn write_new_key_file(
    key_dir: &Path,
    vault_id: &str,
    secret: &[u8; 32],
) -> Result<PathBuf, CoreError> {
    if !is_safe_key_filename_id(vault_id) {
        return Err(CoreError::InvalidInput("unsafe vault_id for key file"));
    }
    reject_if_symlink(key_dir)?;
    if !key_dir.exists() {
        fs::create_dir_all(key_dir).map_err(|e| CoreError::from_io(&e, "create_key_dir"))?;
    }
    reject_if_symlink(key_dir)?;
    set_private_dir_perms(key_dir)?;

    let key_path = key_dir.join(format!("{vault_id}.key"));
    reject_if_symlink(&key_path)?;

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&key_path)
        .map_err(|e| CoreError::from_io(&e, "create_key_file"))?;
    file.write_all(secret)
        .map_err(|e| CoreError::from_io(&e, "write_key_file"))?;
    file.sync_all()
        .map_err(|e| CoreError::from_io(&e, "sync_key_file"))?;
    set_private_file_perms(&key_path)?;
    Ok(key_path)
}

enum LoadedKeyFile {
    Found([u8; 32]),
    Missing,
    Corrupt,
}

fn load_existing_key_file(key_dir: &Path, vault_id: &str) -> Result<LoadedKeyFile, CoreError> {
    if !is_safe_key_filename_id(vault_id) {
        return Ok(LoadedKeyFile::Corrupt);
    }
    match fs::symlink_metadata(key_dir) {
        Ok(m) => {
            if m.file_type().is_symlink() {
                return Err(CoreError::SymlinkRejected);
            }
            if !m.is_dir() {
                return Ok(LoadedKeyFile::Corrupt);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(LoadedKeyFile::Missing),
        Err(e) => return Err(CoreError::from_io(&e, "stat_key_dir")),
    }

    let key_path = key_dir.join(format!("{vault_id}.key"));
    match fs::symlink_metadata(&key_path) {
        Ok(m) => {
            if m.file_type().is_symlink() {
                return Err(CoreError::SymlinkRejected);
            }
            if !m.is_file() || m.len() != 32 {
                return Ok(LoadedKeyFile::Corrupt);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(LoadedKeyFile::Missing),
        Err(e) => return Err(CoreError::from_io(&e, "stat_key_file")),
    }

    let mut file = File::open(&key_path).map_err(|e| CoreError::from_io(&e, "open_key_file"))?;
    let mut buf = [0u8; 32];
    if file.read_exact(&mut buf).is_err() {
        return Ok(LoadedKeyFile::Corrupt);
    }
    let mut extra = [0u8; 1];
    if file.read(&mut extra).unwrap_or(1) != 0 {
        return Ok(LoadedKeyFile::Corrupt);
    }
    Ok(LoadedKeyFile::Found(buf))
}

#[derive(Debug)]
pub(crate) enum IdentityKeyState {
    Available { version: u32, secret: [u8; 32] },
    Unavailable,
    Mismatch,
}

impl Drop for IdentityKeyState {
    fn drop(&mut self) {
        if let Self::Available { secret, .. } = self {
            for b in secret.iter_mut() {
                unsafe { std::ptr::write_volatile(b, 0) };
            }
        }
    }
}

/// Critical unique partial indexes that must exist with exact column order and predicate.
const CRITICAL_UNIQUE_INDEXES: &[(&str, &str, &[&str])] = &[
    (
        "account_scopes",
        "scope_identity",
        &["platform", "account_tag"],
    ),
    ("conversations", "native_conv", &["scope", "native_id"]),
    ("messages", "native_msg", &["conv", "native_id"]),
    ("message_revisions", "one_current", &["msg"]),
    (
        "source_refs",
        "ref_per_conv",
        &["conv", "namespace", "source_id"],
    ),
    (
        "source_refs",
        "ref_per_msg",
        &["conv", "namespace", "source_id"],
    ),
    ("search_docs", "title_doc", &["conv"]),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirDisposition {
    Missing,
    ExistingEmpty,
    ExistingDb,
    /// Interrupted atomic swap left `archive.sqlite3.rollback-prev` and/or `archive.sqlite3.restore-tmp` (B4-01).
    InterruptedSwap {
        has_db: bool,
        has_rollback_prev: bool,
        has_restore_tmp: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreflightResult {
    EmptyUnversioned,
    VerifiedV1 { vault_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    len: u64,
    #[cfg(not(unix))]
    modified: Option<std::time::SystemTime>,
}

impl FileIdentity {
    fn capture(path: &Path) -> Result<Self, CoreError> {
        let meta = fs::symlink_metadata(path).map_err(|e| CoreError::from_io(&e, "stat_db"))?;
        if meta.file_type().is_symlink() {
            return Err(CoreError::SymlinkRejected);
        }
        if !meta.file_type().is_file() {
            return Err(CoreError::InvalidInput(
                "database path is not a regular file",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Ok(Self {
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            Ok(Self {
                len: meta.len(),
                modified: meta.modified().ok(),
            })
        }
    }
}

/// Computes the deterministic lowercase hex SHA-256 checksum of Schema v1 SQL.
pub fn schema_v1_checksum() -> String {
    let mut hasher = Sha256::new();
    hasher.update(MIGRATION_0001_SQL.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn now_utc_ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub(crate) fn reject_if_symlink(path: &Path) -> Result<(), CoreError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                Err(CoreError::SymlinkRejected)
            } else {
                Ok(())
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(CoreError::from_io(&err, "symlink_metadata")),
    }
}

/// Inspects a candidate vault directory WITHOUT modifying permissions or creating files (B1-04).
fn inspect_vault_dir(dir: &Path) -> Result<DirDisposition, CoreError> {
    reject_if_symlink(dir)?;
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DirDisposition::Missing);
        }
        Err(err) => return Err(CoreError::from_io(&err, "inspect_vault_dir")),
    };

    if !meta.is_dir() {
        return Err(CoreError::InvalidInput("vault path is not a directory"));
    }

    let mut has_db = false;
    let mut has_wal_or_shm = false;
    let mut has_restore_tmp = false;
    let mut has_rollback_prev = false;

    let entries = fs::read_dir(dir).map_err(|e| CoreError::from_io(&e, "read_vault_dir"))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| CoreError::from_io(&e, "read_vault_dir_entry"))?;
        let file_type = entry
            .file_type()
            .map_err(|e| CoreError::from_io(&e, "vault_entry_type"))?;
        if file_type.is_symlink() {
            return Err(CoreError::SymlinkRejected);
        }
        if !file_type.is_file() {
            return Err(CoreError::UnrecognizedVaultDirectory);
        }

        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            return Err(CoreError::UnrecognizedVaultDirectory);
        };

        match name {
            DB_FILENAME => has_db = true,
            WAL_FILENAME | SHM_FILENAME => has_wal_or_shm = true,
            RESTORE_TMP_FILENAME => has_restore_tmp = true,
            ROLLBACK_PREV_FILENAME => has_rollback_prev = true,
            LOCK_FILENAME => {}
            _ => return Err(CoreError::UnrecognizedVaultDirectory),
        }
    }

    if has_restore_tmp || has_rollback_prev {
        if !has_db && !has_rollback_prev {
            return Err(CoreError::UnrecognizedVaultDirectory);
        }
        return Ok(DirDisposition::InterruptedSwap {
            has_db,
            has_rollback_prev,
            has_restore_tmp,
        });
    }

    if !has_db && has_wal_or_shm {
        return Err(CoreError::SchemaIntegrityMismatch(
            "orphan sqlite wal/shm without main database",
        ));
    }

    if has_db {
        Ok(DirDisposition::ExistingDb)
    } else {
        Ok(DirDisposition::ExistingEmpty)
    }
}

fn fsync_dir(dir: &Path) -> Result<(), CoreError> {
    #[cfg(unix)]
    {
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

/// Checks whether `candidate` (a directory or non-existing path whose nearest existing ancestor is a dir)
/// refers to the exact same directory as `forbidden_dir` or lies inside it (B4-02).
pub(crate) fn is_same_or_inside_dir(
    candidate: &Path,
    forbidden_dir: &Path,
) -> Result<bool, CoreError> {
    let Ok(canon_forbidden) = fs::canonicalize(forbidden_dir) else {
        return Ok(false);
    };

    // Walk up until we find an existing ancestor so non-existent child filenames (e.g. `vault/out.zip`)
    // are resolved to their real parent directory.
    let mut probe = candidate.to_path_buf();
    while !probe.exists() {
        let Some(parent) = probe.parent() else {
            return Ok(false);
        };
        if parent.as_os_str().is_empty() || parent == probe {
            break;
        }
        probe = parent.to_path_buf();
    }
    let Ok(canon_probe) = fs::canonicalize(&probe) else {
        return Ok(false);
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(forb_meta) = fs::metadata(&canon_forbidden) {
            let target_id = (forb_meta.dev(), forb_meta.ino());
            let mut cur: Option<&Path> = Some(&canon_probe);
            while let Some(p) = cur {
                if let Ok(m) = fs::metadata(p) {
                    if (m.dev(), m.ino()) == target_id {
                        return Ok(true);
                    }
                }
                cur = p.parent();
            }
        }
    }

    #[cfg(windows)]
    {
        let f_lower = canon_forbidden.to_string_lossy().to_ascii_lowercase();
        let p_lower = canon_probe.to_string_lossy().to_ascii_lowercase();
        if p_lower == f_lower
            || p_lower
                .strip_prefix(&f_lower)
                .is_some_and(|rest| rest.starts_with('\\') || rest.starts_with('/'))
        {
            return Ok(true);
        }
    }

    Ok(canon_probe == canon_forbidden || canon_probe.starts_with(&canon_forbidden))
}

pub(crate) fn set_private_dir_perms(dir: &Path) -> Result<(), CoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| CoreError::from_io(&e, "chmod_vault_dir"))?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

pub(crate) fn set_private_file_perms(path: &Path) -> Result<(), CoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                .map_err(|e| CoreError::from_io(&e, "chmod_vault_file"))?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Normalizes SQLite DDL text for deterministic structural comparison (B1-03).
///
/// Outside single-quoted string literals, collapses whitespace runs, removes redundant
/// spaces around punctuation `(`, `)`, `,`, and folds ASCII letters to lowercase.
/// Inside single-quoted string literals, preserves exact content and casing.
fn normalize_ddl_sql(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut in_single_quote = false;
    let mut pending_space = false;
    let mut chars = sql.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single_quote {
            out.push(ch);
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    if let Some(escaped) = chars.next() {
                        out.push(escaped);
                    }
                } else {
                    in_single_quote = false;
                }
            }
            continue;
        }

        if ch == '\'' {
            if pending_space && !out.is_empty() && !out.ends_with('(') {
                out.push(' ');
            }
            pending_space = false;
            in_single_quote = true;
            out.push(ch);
            continue;
        }

        if ch.is_whitespace() {
            pending_space = true;
            continue;
        }

        if matches!(ch, ')' | ',') {
            pending_space = false;
            out.push(ch);
            continue;
        }

        if ch == '(' {
            pending_space = false;
            out.push(ch);
            continue;
        }

        if pending_space && !out.is_empty() && !out.ends_with('(') {
            out.push(' ');
        }
        pending_space = false;
        out.push(ch.to_ascii_lowercase());
    }

    out.trim().to_string()
}

type SchemaObjectKey = (String, String);
type SchemaObjectDef = (String, String);

fn collect_schema_objects(
    conn: &Connection,
) -> Result<BTreeMap<SchemaObjectKey, SchemaObjectDef>, CoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT type, name, tbl_name, sql
             FROM sqlite_master
             WHERE type IN ('table', 'index')
               AND name NOT GLOB 'sqlite_*'
               AND name NOT GLOB 'search_fts_*'
               AND sql IS NOT NULL",
        )
        .map_err(|e| CoreError::from_sqlite(&e, "prepare_schema_objects"))?;

    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(|e| CoreError::from_sqlite(&e, "query_schema_objects"))?;

    let mut objects = BTreeMap::new();
    for row in rows {
        let (obj_type, name, tbl_name, sql) =
            row.map_err(|e| CoreError::from_sqlite(&e, "read_schema_object"))?;
        objects.insert((obj_type, name), (tbl_name, normalize_ddl_sql(&sql)));
    }
    Ok(objects)
}

fn verify_critical_unique_indexes(conn: &Connection) -> Result<(), CoreError> {
    for &(table_name, index_name, expected_cols) in CRITICAL_UNIQUE_INDEXES {
        let list_sql = format!("PRAGMA index_list(\"{table_name}\")");
        let mut stmt = conn
            .prepare(&list_sql)
            .map_err(|e| CoreError::from_sqlite(&e, "pragma_index_list"))?;
        let mut found_unique_partial = false;
        let mut rows = stmt
            .query([])
            .map_err(|e| CoreError::from_sqlite(&e, "query_index_list"))?;

        while let Some(row) = rows
            .next()
            .map_err(|e| CoreError::from_sqlite(&e, "next_index_list"))?
        {
            let name: String = row
                .get(1)
                .map_err(|e| CoreError::from_sqlite(&e, "index_list_name"))?;
            let unique: i64 = row
                .get(2)
                .map_err(|e| CoreError::from_sqlite(&e, "index_list_unique"))?;
            let partial: i64 = row
                .get(4)
                .map_err(|e| CoreError::from_sqlite(&e, "index_list_partial"))?;
            if name == index_name {
                if unique != 1 || partial != 1 {
                    return Err(CoreError::SchemaIntegrityMismatch(
                        "critical unique partial index altered",
                    ));
                }
                found_unique_partial = true;
                break;
            }
        }

        if !found_unique_partial {
            return Err(CoreError::SchemaIntegrityMismatch(
                "critical unique partial index missing",
            ));
        }

        let info_sql = format!("PRAGMA index_info(\"{index_name}\")");
        let mut info_stmt = conn
            .prepare(&info_sql)
            .map_err(|e| CoreError::from_sqlite(&e, "pragma_index_info"))?;
        let col_rows = info_stmt
            .query_map([], |row| row.get::<_, String>(2))
            .map_err(|e| CoreError::from_sqlite(&e, "query_index_info"))?;
        let mut actual_cols = Vec::new();
        for col in col_rows {
            actual_cols.push(col.map_err(|e| CoreError::from_sqlite(&e, "read_index_col"))?);
        }

        if actual_cols.len() != expected_cols.len()
            || actual_cols
                .iter()
                .zip(expected_cols.iter())
                .any(|(actual, expected)| actual != expected)
        {
            return Err(CoreError::SchemaIntegrityMismatch(
                "critical index column order mismatch",
            ));
        }
    }

    Ok(())
}

/// Compares target DB schema against an in-memory Schema v1 reference (B1-03).
fn verify_existing_schema_structure(conn: &Connection) -> Result<(), CoreError> {
    let reference =
        Connection::open_in_memory().map_err(|e| CoreError::from_sqlite(&e, "open_ref_db"))?;
    reference
        .execute_batch(MIGRATION_0001_SQL)
        .map_err(|e| CoreError::from_sqlite(&e, "init_ref_db"))?;

    let expected_objects = collect_schema_objects(&reference)?;
    let actual_objects = collect_schema_objects(conn)?;

    for (key, expected_val) in &expected_objects {
        match actual_objects.get(key) {
            Some(actual_val) if actual_val == expected_val => {}
            Some(_) => {
                return Err(CoreError::SchemaIntegrityMismatch(
                    "schema table or index definition differs from v1",
                ));
            }
            None => {
                return Err(CoreError::SchemaIntegrityMismatch(
                    "required v1 table or index missing",
                ));
            }
        }
    }

    verify_critical_unique_indexes(conn)?;

    // Schema v1 defines no triggers or views; reject unexpected triggers/views as schema tamper.
    let unexpected_tv: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('trigger', 'view')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| CoreError::from_sqlite(&e, "check_unexpected_triggers_views"))?;
    if unexpected_tv != 0 {
        return Err(CoreError::SchemaIntegrityMismatch(
            "unexpected trigger or view present in v1 schema",
        ));
    }

    // Ensure FTS5 shadow config table exists for secure-delete probing.
    let fts_config_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'search_fts_config'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| CoreError::from_sqlite(&e, "check_fts_config_table"))?;
    if fts_config_exists != 1 {
        return Err(CoreError::Fts5Unavailable(
            "search_fts_config shadow table missing",
        ));
    }

    Ok(())
}

/// Exclusive per-vault OS lock guaranteeing single-writer ownership (FRAMEWORK_V2 §8).
struct VaultLock {
    file: File,
}

impl VaultLock {
    fn acquire(vault_dir: &Path) -> Result<Self, CoreError> {
        let lock_path = vault_dir.join(LOCK_FILENAME);
        reject_if_symlink(&lock_path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| CoreError::from_io(&e, "open_vault_lock"))?;

        match file.try_lock_exclusive() {
            Ok(()) => Ok(Self { file }),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Err(CoreError::VaultLocked),
            Err(err) => {
                // On Windows, ERROR_LOCK_VIOLATION (33) is not always mapped to WouldBlock.
                if err.raw_os_error() == Some(33) {
                    Err(CoreError::VaultLocked)
                } else {
                    Err(CoreError::from_io(&err, "try_lock_vault"))
                }
            }
        }
    }
}

impl Drop for VaultLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

/// Single-writer local archive vault backed by SQLite + FTS5.
///
/// Field declaration order ensures `conn` is always dropped before `_lock` releases
/// the OS exclusive lock.
pub struct Vault {
    conn: Connection,
    vault_id: String,
    vault_dir: PathBuf,
    key_source: IdentityKeySource,
    identity_key: IdentityKeyState,
    _lock: VaultLock,
}

impl Vault {
    /// Opens or initializes a local vault at `vault_dir` under an exclusive OS lock
    /// using the default sibling private key directory outside `vault_dir` and SQLite.
    ///
    /// Existing databases undergo strict read-only preflight before any file permissions,
    /// journal mode, metadata, key material, or FTS settings are modified (B1-01..B1-04, B2-07).
    pub fn open(vault_dir: impl AsRef<Path>) -> Result<Self, CoreError> {
        Self::open_with_key_source(vault_dir, IdentityKeySource::DefaultSiblingDir)
    }

    /// Opens or initializes a local vault with an explicit external identity key source (B2-07).
    pub fn open_with_key_source(
        vault_dir: impl AsRef<Path>,
        key_source: IdentityKeySource,
    ) -> Result<Self, CoreError> {
        let vault_dir = vault_dir.as_ref().to_path_buf();

        // Step 0: Inspect directory without changing permissions or creating any files (B1-04).
        let disposition = inspect_vault_dir(&vault_dir)?;

        if disposition == DirDisposition::Missing {
            fs::create_dir_all(&vault_dir)
                .map_err(|e| CoreError::from_io(&e, "create_vault_dir"))?;
            reject_if_symlink(&vault_dir)?;
            set_private_dir_perms(&vault_dir)?;
        }

        // Do not leave a lock file in an unrelated directory just because
        // its database happens to have our filename. Repeat under the lock.
        let db_path = vault_dir.join(DB_FILENAME);
        let prev_path = vault_dir.join(ROLLBACK_PREV_FILENAME);
        if !vault_dir
            .join(LOCK_FILENAME)
            .try_exists()
            .map_err(|e| CoreError::from_io(&e, "inspect_lock"))?
        {
            match disposition {
                DirDisposition::ExistingDb => {
                    Self::preflight_existing_db(&db_path)?;
                }
                DirDisposition::InterruptedSwap {
                    has_db,
                    has_rollback_prev,
                    ..
                } => {
                    // Read-only preflight before creating vault.lock (preserves B1-04).
                    // Use `immutable=1` for `rollback-prev` so SQLite never creates `-shm` sidecars!
                    let candidate_ok = (has_db
                        && Self::preflight_verified_v1_ro(&db_path, false).is_ok())
                        || (has_rollback_prev
                            && Self::preflight_verified_v1_ro(&prev_path, true).is_ok());
                    if !candidate_ok {
                        return Err(CoreError::UnrecognizedVaultDirectory);
                    }
                }
                _ => {}
            }
        }
        let lock = VaultLock::acquire(&vault_dir)?;
        let mut disposition = inspect_vault_dir(&vault_dir)?;
        if let DirDisposition::InterruptedSwap {
            has_db,
            has_rollback_prev,
            has_restore_tmp,
        } = disposition
        {
            Self::recover_interrupted_swap_locked(
                &vault_dir,
                has_db,
                has_rollback_prev,
                has_restore_tmp,
            )?;
            disposition = inspect_vault_dir(&vault_dir)?;
        }
        reject_if_symlink(&db_path)?;
        let key_dir = resolve_key_dir(&vault_dir, &key_source);

        match disposition {
            DirDisposition::InterruptedSwap { .. } => Err(CoreError::SchemaIntegrityMismatch(
                "interrupted restore swap could not be recovered",
            )),
            DirDisposition::Missing | DirDisposition::ExistingEmpty => {
                set_private_file_perms(&vault_dir.join(LOCK_FILENAME))?;
                set_private_dir_perms(&vault_dir)?;
                let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_CREATE
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX;
                let mut conn = Connection::open_with_flags(&db_path, flags)
                    .map_err(|e| CoreError::from_sqlite(&e, "open_new_sqlite"))?;
                set_private_file_perms(&db_path)?;

                Self::configure_connection(&conn)?;
                Self::probe_compile_capabilities(&conn)?;
                let (vault_id, identity_key) = Self::init_new_v1(&mut conn, key_dir.as_deref())?;
                Self::verify_fts_runtime(&conn)?;
                Self::harden_sidecar_perms(&vault_dir)?;

                Ok(Self {
                    conn,
                    vault_id,
                    vault_dir,
                    key_source,
                    identity_key,
                    _lock: lock,
                })
            }
            DirDisposition::ExistingDb => {
                // Step 2: Capture file identity and run strictly read-only preflight (B1-01/02/03).
                let pre_identity = FileIdentity::capture(&db_path)?;
                let preflight = Self::preflight_existing_db(&db_path)?;

                // Step 3: Verify same file before opening read-write connection.
                if FileIdentity::capture(&db_path)? != pre_identity {
                    return Err(CoreError::SchemaIntegrityMismatch(
                        "database file changed during open preflight",
                    ));
                }

                let rw_flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
                let mut conn = Connection::open_with_flags(&db_path, rw_flags)
                    .map_err(|e| CoreError::from_sqlite(&e, "open_existing_sqlite_rw"))?;

                if FileIdentity::capture(&db_path)? != pre_identity {
                    return Err(CoreError::SchemaIntegrityMismatch(
                        "database file replaced while opening read-write",
                    ));
                }

                // Re-check critical conditions on the RW connection BEFORE any mutating PRAGMA.
                Self::reverify_before_write(&conn, &preflight)?;

                // Confirmed compatible: now safe to apply private permissions & mutating PRAGMAs.
                set_private_file_perms(&vault_dir.join(LOCK_FILENAME))?;
                set_private_dir_perms(&vault_dir)?;
                set_private_file_perms(&db_path)?;
                Self::configure_connection(&conn)?;

                let (vault_id, identity_key) = match preflight {
                    PreflightResult::EmptyUnversioned => {
                        Self::init_new_v1(&mut conn, key_dir.as_deref())?
                    }
                    PreflightResult::VerifiedV1 { vault_id } => {
                        Self::mark_index_drift_if_needed(&conn)?;
                        let key_state = Self::load_or_provision_existing_key(
                            &mut conn,
                            &vault_id,
                            key_dir.as_deref(),
                        )?;
                        (vault_id, key_state)
                    }
                };

                Self::verify_fts_runtime(&conn)?;
                Self::harden_sidecar_perms(&vault_dir)?;

                Ok(Self {
                    conn,
                    vault_id,
                    vault_dir,
                    key_source,
                    identity_key,
                    _lock: lock,
                })
            }
        }
    }

    fn harden_sidecar_perms(vault_dir: &Path) -> Result<(), CoreError> {
        set_private_file_perms(&vault_dir.join(WAL_FILENAME))?;
        set_private_file_perms(&vault_dir.join(SHM_FILENAME))?;
        Ok(())
    }

    fn sqlite_immutable_ro_uri(path: &Path) -> Result<String, CoreError> {
        let raw = path
            .to_str()
            .ok_or(CoreError::InvalidInput("non-utf8 path for sqlite uri"))?;
        let normalized = if cfg!(windows) {
            let slashed = raw.replace('\\', "/");
            if slashed.starts_with('/') {
                slashed
            } else {
                format!("/{slashed}")
            }
        } else {
            raw.to_string()
        };
        let mut encoded = String::with_capacity(normalized.len() + 32);
        encoded.push_str("file:");
        for ch in normalized.chars() {
            match ch {
                '%' => encoded.push_str("%25"),
                '?' => encoded.push_str("%3F"),
                '#' => encoded.push_str("%23"),
                _ => encoded.push(ch),
            }
        }
        encoded.push_str("?immutable=1");
        Ok(encoded)
    }

    fn preflight_verified_v1_ro(db_path: &Path, immutable: bool) -> Result<String, CoreError> {
        let ro_conn = if immutable {
            let uri = Self::sqlite_immutable_ro_uri(db_path)?;
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            Connection::open_with_flags(&uri, flags)
                .map_err(|e| CoreError::from_sqlite(&e, "open_swap_recovery_ro_immutable"))?
        } else {
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            Connection::open_with_flags(db_path, flags)
                .map_err(|e| CoreError::from_sqlite(&e, "open_swap_recovery_ro"))?
        };
        Self::inspect_verified_v1_schema(&ro_conn)
    }

    /// Recovers a vault directory interrupted mid-restore while holding `VaultLock` (B4-01).
    ///
    /// - Between Rename 1 and Rename 2 (`archive.sqlite3` missing, `rollback-prev` valid):
    ///   removes leftover `restore-tmp` and stale WAL/SHM, restores `rollback-prev` -> `archive.sqlite3`.
    /// - After Rename 2 before cleanup (`archive.sqlite3` valid, `rollback-prev` leftover):
    ///   removes leftover `rollback-prev` and `restore-tmp`.
    /// - After Rename 2 with corrupt `archive.sqlite3` and valid `rollback-prev`:
    ///   rolls back `rollback-prev` -> `archive.sqlite3`.
    /// - Before Rename 1 (`archive.sqlite3` valid, `restore-tmp` leftover):
    ///   removes leftover `restore-tmp`.
    fn recover_interrupted_swap_locked(
        vault_dir: &Path,
        has_db: bool,
        has_rollback_prev: bool,
        has_restore_tmp: bool,
    ) -> Result<(), CoreError> {
        let db_path = vault_dir.join(DB_FILENAME);
        let wal_path = vault_dir.join(WAL_FILENAME);
        let shm_path = vault_dir.join(SHM_FILENAME);
        let tmp_path = vault_dir.join(RESTORE_TMP_FILENAME);
        let prev_path = vault_dir.join(ROLLBACK_PREV_FILENAME);

        reject_if_symlink(&db_path)?;
        reject_if_symlink(&tmp_path)?;
        reject_if_symlink(&prev_path)?;

        if !has_db && has_rollback_prev {
            // Crashed between Rename 1 and Rename 2: verify rollback-prev (immutable RO, no -shm!)
            // and restore it cleanly.
            Self::preflight_verified_v1_ro(&prev_path, true)?;
            if has_restore_tmp {
                fs::remove_file(&tmp_path)
                    .map_err(|e| CoreError::from_io(&e, "cleanup_interrupted_restore_tmp"))?;
            }
            if wal_path.exists() {
                fs::remove_file(&wal_path)
                    .map_err(|e| CoreError::from_io(&e, "cleanup_interrupted_wal"))?;
            }
            if shm_path.exists() {
                fs::remove_file(&shm_path)
                    .map_err(|e| CoreError::from_io(&e, "cleanup_interrupted_shm"))?;
            }
            fs::rename(&prev_path, &db_path)
                .map_err(|e| CoreError::from_io(&e, "recover_rollback_prev_to_live"))?;
            fsync_dir(vault_dir)?;
            return Ok(());
        }

        if has_db && Self::preflight_verified_v1_ro(&db_path, false).is_ok() {
            if has_restore_tmp {
                fs::remove_file(&tmp_path)
                    .map_err(|e| CoreError::from_io(&e, "cleanup_stale_restore_tmp"))?;
            }
            if has_rollback_prev {
                fs::remove_file(&prev_path)
                    .map_err(|e| CoreError::from_io(&e, "cleanup_stale_rollback_prev"))?;
            }
            fsync_dir(vault_dir)?;
            return Ok(());
        }

        if has_rollback_prev && Self::preflight_verified_v1_ro(&prev_path, true).is_ok() {
            if has_restore_tmp {
                let _ = fs::remove_file(&tmp_path);
            }
            if wal_path.exists() {
                let _ = fs::remove_file(&wal_path);
            }
            if shm_path.exists() {
                let _ = fs::remove_file(&shm_path);
            }
            if db_path.exists() {
                fs::remove_file(&db_path)
                    .map_err(|e| CoreError::from_io(&e, "remove_corrupt_swapped_db"))?;
            }
            fs::rename(&prev_path, &db_path)
                .map_err(|e| CoreError::from_io(&e, "rollback_corrupt_swapped_db"))?;
            fsync_dir(vault_dir)?;
            return Ok(());
        }

        Err(CoreError::SchemaIntegrityMismatch(
            "interrupted restore swap left no valid schema v1 database",
        ))
    }

    fn preflight_existing_db(db_path: &Path) -> Result<PreflightResult, CoreError> {
        // SQLITE_OPEN_READ_ONLY reads committed WAL frames when -wal exists, while
        // leaving clean DELETE-mode databases completely unmodified on disk.
        let ro_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let ro_conn = Connection::open_with_flags(db_path, ro_flags)
            .map_err(|e| CoreError::from_sqlite(&e, "open_existing_sqlite_ro"))?;

        Self::inspect_schema(&ro_conn)
    }

    fn inspect_schema(conn: &Connection) -> Result<PreflightResult, CoreError> {
        Self::probe_compile_capabilities(conn)?;

        let user_version: u32 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|e| CoreError::from_sqlite(&e, "preflight_user_version"))?;

        if user_version > CURRENT_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedFutureSchema {
                found: user_version,
                supported: CURRENT_SCHEMA_VERSION,
            });
        }

        if user_version == 0 {
            // Use GLOB instead of LIKE so '_' is matched literally (B1-02).
            let existing_objects: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name NOT GLOB 'sqlite_*'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| CoreError::from_sqlite(&e, "preflight_check_empty_db"))?;
            if existing_objects != 0 {
                return Err(CoreError::SchemaIntegrityMismatch(
                    "unversioned non-empty database refused",
                ));
            }
            return Ok(PreflightResult::EmptyUnversioned);
        }

        // Existing v1 vault: validate checksum, min_compatible_schema, vault_id, and structure.
        let expected_checksum = schema_v1_checksum();
        let stored_checksum: String = conn
            .query_row(
                "SELECT checksum FROM schema_migrations WHERE version = 1",
                [],
                |row| row.get(0),
            )
            .map_err(|_| CoreError::SchemaIntegrityMismatch("missing migration v1 record"))?;

        if stored_checksum != expected_checksum {
            return Err(CoreError::SchemaIntegrityMismatch(
                "schema v1 checksum mismatch",
            ));
        }

        let meta_checksum: String = conn
            .query_row(
                "SELECT value FROM vault_meta WHERE key = 'schema_checksum'",
                [],
                |row| row.get(0),
            )
            .map_err(|_| CoreError::SchemaIntegrityMismatch("missing schema_checksum"))?;
        if meta_checksum != expected_checksum {
            return Err(CoreError::SchemaIntegrityMismatch(
                "vault schema checksum mismatch",
            ));
        }

        let min_compat_str: String = conn
            .query_row(
                "SELECT value FROM vault_meta WHERE key = 'min_compatible_schema'",
                [],
                |row| row.get(0),
            )
            .map_err(|_| CoreError::SchemaIntegrityMismatch("missing min_compatible_schema"))?;
        let min_compat: u32 = min_compat_str
            .parse()
            .map_err(|_| CoreError::SchemaIntegrityMismatch("invalid min_compatible_schema"))?;
        if CURRENT_SCHEMA_VERSION < min_compat {
            return Err(CoreError::UnsupportedFutureSchema {
                found: min_compat,
                supported: CURRENT_SCHEMA_VERSION,
            });
        }

        let vault_id: String = conn
            .query_row(
                "SELECT value FROM vault_meta WHERE key = 'vault_id'",
                [],
                |row| row.get(0),
            )
            .map_err(|_| CoreError::SchemaIntegrityMismatch("missing vault_id"))?;
        if vault_id.trim().is_empty() {
            return Err(CoreError::SchemaIntegrityMismatch("empty vault_id"));
        }

        let idx_meta_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM index_metadata WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .map_err(|_| CoreError::SchemaIntegrityMismatch("missing index_metadata"))?;
        if idx_meta_count != 1 {
            return Err(CoreError::SchemaIntegrityMismatch("missing index_metadata"));
        }

        verify_existing_schema_structure(conn)?;

        Ok(PreflightResult::VerifiedV1 { vault_id })
    }

    fn reverify_before_write(
        conn: &Connection,
        preflight: &PreflightResult,
    ) -> Result<(), CoreError> {
        if Self::inspect_schema(conn)? != *preflight {
            return Err(CoreError::SchemaIntegrityMismatch(
                "database changed during open",
            ));
        }
        Ok(())
    }

    fn configure_connection(conn: &Connection) -> Result<(), CoreError> {
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA secure_delete = ON;
             PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;",
        )
        .map_err(|e| CoreError::from_sqlite(&e, "configure_pragmas"))?;

        let fk: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .map_err(|e| CoreError::from_sqlite(&e, "verify_foreign_keys"))?;
        if fk != 1 {
            return Err(CoreError::SchemaIntegrityMismatch(
                "foreign_keys pragma not active",
            ));
        }

        let sd: i64 = conn
            .query_row("PRAGMA secure_delete", [], |row| row.get(0))
            .map_err(|e| CoreError::from_sqlite(&e, "verify_secure_delete"))?;
        if sd != 1 {
            return Err(CoreError::SchemaIntegrityMismatch(
                "secure_delete pragma not active",
            ));
        }

        let jm: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .map_err(|e| CoreError::from_sqlite(&e, "verify_journal_mode"))?;
        if !jm.eq_ignore_ascii_case("wal") {
            return Err(CoreError::SchemaIntegrityMismatch(
                "WAL journal mode not active",
            ));
        }

        Ok(())
    }

    fn probe_compile_capabilities(conn: &Connection) -> Result<(), CoreError> {
        let fts5_enabled: i64 = conn
            .query_row(
                "SELECT sqlite_compileoption_used('ENABLE_FTS5')",
                [],
                |row| row.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "probe_fts5_compile_option"))?;
        if fts5_enabled != 1 {
            return Err(CoreError::Fts5Unavailable(
                "SQLite compiled without ENABLE_FTS5",
            ));
        }
        Ok(())
    }

    fn init_new_v1(
        conn: &mut Connection,
        key_dir: Option<&Path>,
    ) -> Result<(String, IdentityKeyState), CoreError> {
        let expected_checksum = schema_v1_checksum();

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::from_sqlite(&e, "begin_init_tx"))?;

        let existing_objects: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name NOT GLOB 'sqlite_*'",
                [],
                |row| row.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "check_empty_db_in_tx"))?;
        if existing_objects != 0 {
            return Err(CoreError::SchemaIntegrityMismatch(
                "unversioned non-empty database refused",
            ));
        }

        tx.execute_batch(MIGRATION_0001_SQL)
            .map_err(|e| CoreError::from_sqlite(&e, "apply_migration_0001"))?;

        let vault_id = Uuid::new_v4().to_string();
        let now = now_utc_ms();

        let (key_version_str, key_check_opt, created_key_path, key_state) =
            if let Some(dir) = key_dir {
                let secret = generate_random_secret_32();
                let check = compute_key_check_hex(&secret, &vault_id);
                let path = write_new_key_file(dir, &vault_id, &secret)?;
                (
                    IDENTITY_KEY_VERSION_KEYED.to_string(),
                    Some(check),
                    Some(path),
                    IdentityKeyState::Available {
                        version: IDENTITY_KEY_VERSION_KEYED,
                        secret,
                    },
                )
            } else {
                ("0".to_string(), None, None, IdentityKeyState::Unavailable)
            };

        let db_write: Result<(), CoreError> = (|| {
            tx.execute(
                "INSERT INTO vault_meta(key, value) VALUES(?1, ?2)",
                params!["vault_id", &vault_id],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "insert_vault_id"))?;
            tx.execute(
                "INSERT INTO vault_meta(key, value) VALUES(?1, ?2)",
                params![
                    "min_compatible_schema",
                    MIN_COMPATIBLE_SCHEMA_VERSION.to_string()
                ],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "insert_min_schema"))?;
            tx.execute(
                "INSERT INTO vault_meta(key, value) VALUES(?1, ?2)",
                params!["schema_checksum", &expected_checksum],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "insert_schema_checksum"))?;
            tx.execute(
                "INSERT INTO vault_meta(key, value) VALUES(?1, ?2)",
                params!["identity_key_version", &key_version_str],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "insert_key_version"))?;
            if let Some(ref check) = key_check_opt {
                tx.execute(
                    "INSERT INTO vault_meta(key, value) VALUES(?1, ?2)",
                    params!["identity_key_check", check],
                )
                .map_err(|e| CoreError::from_sqlite(&e, "insert_key_check"))?;
            }

            tx.execute(
                "INSERT INTO schema_migrations(version, applied_at, checksum) VALUES(?1, ?2, ?3)",
                params![CURRENT_SCHEMA_VERSION, now, &expected_checksum],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "insert_schema_migration"))?;

            tx.execute(
                "INSERT INTO index_metadata(
                    id, index_version, tokenizer_version, normalization_version, last_indexed_at, status
                 ) VALUES (1, ?1, ?2, ?3, NULL, 'ready')",
                params![
                    CURRENT_INDEX_VERSION,
                    CURRENT_TOKENIZER_VERSION,
                    CURRENT_NORMALIZATION_VERSION
                ],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "insert_index_metadata"))?;

            tx.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)
                .map_err(|e| CoreError::from_sqlite(&e, "set_user_version"))?;

            tx.commit()
                .map_err(|e| CoreError::from_sqlite(&e, "commit_init_tx"))?;
            Ok(())
        })();

        if let Err(err) = db_write {
            if let Some(path) = created_key_path {
                let _ = fs::remove_file(path);
            }
            return Err(err);
        }

        Ok((vault_id, key_state))
    }

    fn load_or_provision_existing_key(
        conn: &mut Connection,
        vault_id: &str,
        key_dir: Option<&Path>,
    ) -> Result<IdentityKeyState, CoreError> {
        let key_ver_str: String = conn
            .query_row(
                "SELECT value FROM vault_meta WHERE key = 'identity_key_version'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "read_key_version"))?
            .unwrap_or_else(|| "0".to_string());
        let key_ver: u32 = key_ver_str.trim().parse().unwrap_or(0);

        let stored_check: Option<String> = conn
            .query_row(
                "SELECT value FROM vault_meta WHERE key = 'identity_key_check'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "read_key_check"))?;

        let Some(dir) = key_dir else {
            return Ok(IdentityKeyState::Unavailable);
        };

        if key_ver >= IDENTITY_KEY_VERSION_KEYED {
            // Keyed vault: MUST NEVER silently generate a replacement key when missing or mismatched!
            match load_existing_key_file(dir, vault_id)? {
                LoadedKeyFile::Missing => Ok(IdentityKeyState::Unavailable),
                LoadedKeyFile::Corrupt => Ok(IdentityKeyState::Mismatch),
                LoadedKeyFile::Found(secret) => {
                    let Some(expected_hex) = stored_check else {
                        return Ok(IdentityKeyState::Mismatch);
                    };
                    let actual_hex = compute_key_check_hex(&secret, vault_id);
                    if ct_eq(actual_hex.as_bytes(), expected_hex.as_bytes()) {
                        Ok(IdentityKeyState::Available {
                            version: key_ver,
                            secret,
                        })
                    } else {
                        Ok(IdentityKeyState::Mismatch)
                    }
                }
            }
        } else {
            // Legacy v0 vault (no external key provisioned yet): provision a fresh secret in external
            // keystore without mutating any pre-existing legacy account_scopes.account_tag rows.
            let secret = generate_random_secret_32();
            let check = compute_key_check_hex(&secret, vault_id);
            let created_path = write_new_key_file(dir, vault_id, &secret)?;

            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| CoreError::from_sqlite(&e, "begin_key_provision_tx"))?;
            let db_res: Result<(), CoreError> = (|| {
                tx.execute(
                    "INSERT INTO vault_meta(key, value) VALUES('identity_key_version', ?1)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![IDENTITY_KEY_VERSION_KEYED.to_string()],
                )
                .map_err(|e| CoreError::from_sqlite(&e, "update_key_version"))?;
                tx.execute(
                    "INSERT INTO vault_meta(key, value) VALUES('identity_key_check', ?1)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![&check],
                )
                .map_err(|e| CoreError::from_sqlite(&e, "insert_provisioned_key_check"))?;
                tx.commit()
                    .map_err(|e| CoreError::from_sqlite(&e, "commit_key_provision_tx"))?;
                Ok(())
            })();
            if let Err(err) = db_res {
                let _ = fs::remove_file(created_path);
                return Err(err);
            }
            Ok(IdentityKeyState::Available {
                version: IDENTITY_KEY_VERSION_KEYED,
                secret,
            })
        }
    }

    fn mark_index_drift_if_needed(conn: &Connection) -> Result<(), CoreError> {
        let (idx_ver, tok_ver, norm_ver, status): (u32, String, String, String) = conn
            .query_row(
                "SELECT index_version, tokenizer_version, normalization_version, status
                 FROM index_metadata WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .map_err(|_| CoreError::SchemaIntegrityMismatch("missing index_metadata"))?;

        let version_drifted = idx_ver != CURRENT_INDEX_VERSION
            || tok_ver != CURRENT_TOKENIZER_VERSION
            || norm_ver != CURRENT_NORMALIZATION_VERSION;

        // Also detect unindexed historical content or cleared FTS postings even when versions match (B3-01).
        let unindexed_content: bool = if version_drifted || status == "rebuild_required" {
            false
        } else {
            let missing_docs: i64 = conn
                .query_row(
                    "SELECT (
                         EXISTS(
                             SELECT 1
                             FROM conversations c
                             LEFT JOIN conversation_user_state us ON us.conv = c.id
                             WHERE us.deleted_at IS NULL
                               AND TRIM(COALESCE(us.local_title, c.title)) != ''
                               AND NOT EXISTS (
                                   SELECT 1 FROM search_docs sd
                                   WHERE sd.conv = c.id AND sd.rev IS NULL
                               )
                         )
                         OR EXISTS(
                             SELECT 1
                             FROM message_revisions r
                             JOIN messages m ON m.id = r.msg
                             JOIN conversations c ON c.id = m.conv
                             LEFT JOIN conversation_user_state us ON us.conv = c.id
                             WHERE r.state = 'current'
                               AND m.structural = 0
                               AND us.deleted_at IS NULL
                               AND EXISTS (
                                   SELECT 1 FROM content_blocks cb
                                   WHERE cb.rev = r.id
                                     AND cb.searchable = 1
                                     AND cb.body IS NOT NULL
                                     AND TRIM(cb.body) != ''
                               )
                               AND NOT EXISTS (
                                   SELECT 1 FROM search_docs sd WHERE sd.rev = r.id
                               )
                         )
                     )",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| CoreError::from_sqlite(&e, "check_unindexed_search_docs"))?;

            if missing_docs != 0 {
                true
            } else {
                // Verify FTS5 postings were not cleared out-of-band while search_docs remained populated.
                let search_doc_count: i64 = conn
                    .query_row("SELECT COUNT(*) FROM search_docs", [], |row| row.get(0))
                    .map_err(|e| CoreError::from_sqlite(&e, "count_search_docs_drift"))?;
                if search_doc_count > 0 {
                    let has_docsize: i64 = conn
                        .query_row(
                            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'search_fts_docsize'",
                            [],
                            |row| row.get(0),
                        )
                        .map_err(|e| CoreError::from_sqlite(&e, "check_fts_docsize_table"))?;
                    if has_docsize == 1 {
                        let fts_doc_count: i64 = conn
                            .query_row("SELECT COUNT(*) FROM search_fts_docsize", [], |row| {
                                row.get(0)
                            })
                            .map_err(|e| CoreError::from_sqlite(&e, "count_fts_docsize_drift"))?;
                        fts_doc_count < search_doc_count
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
        };

        if (version_drifted || unindexed_content) && status != "rebuild_required" {
            conn.execute(
                "UPDATE index_metadata SET status = 'rebuild_required' WHERE id = 1",
                [],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "mark_index_rebuild_required"))?;
        }
        Ok(())
    }

    fn verify_fts_runtime(conn: &Connection) -> Result<(), CoreError> {
        let fts_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'search_fts'",
                [],
                |row| row.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "check_search_fts_table"))?;
        if fts_exists != 1 {
            return Err(CoreError::Fts5Unavailable(
                "search_fts virtual table missing",
            ));
        }

        // Re-assert FTS5 secure-delete configuration on open (idempotent on content='' FTS5).
        conn.execute(
            "INSERT INTO search_fts(search_fts, rank) VALUES('secure-delete', 1)",
            [],
        )
        .map_err(|_| CoreError::Fts5Unavailable("fts5 secure-delete unsupported"))?;

        Ok(())
    }

    /// Returns the immutable local vault UUID.
    pub fn vault_id(&self) -> &str {
        &self.vault_id
    }

    /// Returns the vault directory path.
    pub fn vault_dir(&self) -> &Path {
        &self.vault_dir
    }

    /// Returns whether the vault's external secret identity key is verified and available.
    pub fn identity_key_available(&self) -> bool {
        matches!(self.identity_key, IdentityKeyState::Available { .. })
    }

    pub(crate) fn identity_key_secret(&self) -> Result<(u32, &[u8; 32]), CoreError> {
        match &self.identity_key {
            IdentityKeyState::Available { version, secret } => Ok((*version, secret)),
            IdentityKeyState::Unavailable | IdentityKeyState::Mismatch => {
                Err(CoreError::IdentityKeyUnavailable)
            }
        }
    }

    /// Verifies that an opened SQLite connection is a non-empty, structurally intact Schema v1 vault
    /// and returns its `vault_id` (reused for restore verification, FRAMEWORK_V2 §8).
    pub(crate) fn inspect_verified_v1_schema(conn: &Connection) -> Result<String, CoreError> {
        match Self::inspect_schema(conn)? {
            PreflightResult::VerifiedV1 { vault_id } => Ok(vault_id),
            PreflightResult::EmptyUnversioned => Err(CoreError::SchemaIntegrityMismatch(
                "backup database is empty or unversioned",
            )),
        }
    }

    /// Rejects any user-chosen output/backup destination that points to or inside this vault
    /// directory or its external private key directory (B4-02).
    pub(crate) fn reject_if_inside_vault_or_key_dir(
        &self,
        target: &Path,
        err_msg: &'static str,
    ) -> Result<(), CoreError> {
        if is_same_or_inside_dir(target, &self.vault_dir)? {
            return Err(CoreError::InvalidInput(err_msg));
        }
        if let Some(key_dir) = resolve_key_dir(&self.vault_dir, &self.key_source) {
            if is_same_or_inside_dir(target, &key_dir)? {
                return Err(CoreError::InvalidInput(err_msg));
            }
        }
        Ok(())
    }

    /// Atomically swaps the live vault database with a pre-verified single-file SQLite database
    /// while holding the exclusive OS `VaultLock` continuously (FRAMEWORK_V2 §8, B4-01).
    ///
    /// Strict safety guarantees:
    /// 1. Verifies `PRAGMA wal_checkpoint(TRUNCATE)` succeeds with `busy == 0`, all frames
    ///    checkpointed (`checkpointed == log`), and WAL file truncated to 0 bytes BEFORE closing
    ///    the active connection or removing any sidecar file. If busy/incomplete, aborts cleanly
    ///    leaving the live connection and WAL 100% untouched.
    /// 2. Persists `archive.sqlite3.rollback-prev` + dir fsync so even an abrupt crash between
    ///    renames is recovered automatically on the next `Vault::open`.
    /// 3. Explicitly verifies rollback rename and reopen; never silently ignores rollback failures
    ///    or leaves a placeholder in-memory DB pretending to be the live vault.
    pub(crate) fn swap_database_file_locked(
        &mut self,
        verified_src_db: &Path,
        fail_checkpoint_for_test: bool,
        crash_between_renames_for_test: bool,
        fail_after_rename_for_test: bool,
    ) -> Result<(), CoreError> {
        reject_if_symlink(verified_src_db)?;
        let db_path = self.vault_dir.join(DB_FILENAME);
        let wal_path = self.vault_dir.join(WAL_FILENAME);
        let shm_path = self.vault_dir.join(SHM_FILENAME);
        let tmp_path = self.vault_dir.join(RESTORE_TMP_FILENAME);
        let prev_path = self.vault_dir.join(ROLLBACK_PREV_FILENAME);

        reject_if_symlink(&db_path)?;
        reject_if_symlink(&tmp_path)?;
        reject_if_symlink(&prev_path)?;

        // 1. Copy verified DB onto the EXACT same volume (`archive.sqlite3.restore-tmp`) and fsync.
        if tmp_path.exists() {
            fs::remove_file(&tmp_path)
                .map_err(|e| CoreError::from_io(&e, "remove_stale_restore_tmp"))?;
        }
        let copy_res: Result<(), CoreError> = (|| {
            let mut src = File::open(verified_src_db)
                .map_err(|e| CoreError::from_io(&e, "open_verified_restore_src"))?;
            let mut dst = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)
                .map_err(|e| CoreError::from_io(&e, "create_restore_tmp"))?;
            std::io::copy(&mut src, &mut dst)
                .map_err(|e| CoreError::from_io(&e, "copy_restore_tmp"))?;
            dst.sync_all()
                .map_err(|e| CoreError::from_io(&e, "sync_restore_tmp"))?;
            set_private_file_perms(&tmp_path)?;
            Ok(())
        })();
        if let Err(err) = copy_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        // 2. Strictly verify WAL TRUNCATE checkpoint BEFORE closing the live connection or touching WAL!
        let checkpoint_ok: Result<(), CoreError> = (|| {
            if fail_checkpoint_for_test {
                return Err(CoreError::Database {
                    code: Some(1),
                    context: "simulated_wal_checkpoint_failure",
                });
            }
            let (busy, log, checkpointed): (i64, i64, i64) = self
                .conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .map_err(|e| CoreError::from_sqlite(&e, "wal_checkpoint_before_restore"))?;
            if busy != 0 {
                return Err(CoreError::Database {
                    code: Some(busy as i32),
                    context: "wal_checkpoint_busy_before_restore",
                });
            }
            if log < 0 || checkpointed < 0 || checkpointed != log {
                return Err(CoreError::Database {
                    code: None,
                    context: "wal_checkpoint_incomplete_before_restore",
                });
            }
            // Confirm WAL file is empty (0 bytes) or absent before proceeding.
            if let Ok(meta) = fs::symlink_metadata(&wal_path) {
                if meta.len() > 0 {
                    return Err(CoreError::Database {
                        code: None,
                        context: "wal_not_truncated_before_restore",
                    });
                }
            }
            Ok(())
        })();

        if let Err(err) = checkpoint_ok {
            let _ = fs::remove_file(&tmp_path);
            // Live connection and WAL remain completely untouched!
            return Err(err);
        }

        // 3. Close the active SQLite connection cleanly while `_lock` stays held.
        let placeholder = Connection::open_in_memory()
            .map_err(|e| CoreError::from_sqlite(&e, "open_placeholder_mem"))?;
        let old_conn = std::mem::replace(&mut self.conn, placeholder);
        if let Err((returned_conn, close_err)) = old_conn.close() {
            // Put the real connection back so the caller never observes a placeholder DB!
            self.conn = returned_conn;
            let _ = fs::remove_file(&tmp_path);
            return Err(CoreError::from_sqlite(
                &close_err,
                "close_live_db_before_restore",
            ));
        }

        // Remove empty sidecars only AFTER verified TRUNCATE + clean connection close.
        if wal_path.exists() {
            let _ = fs::remove_file(&wal_path);
        }
        if shm_path.exists() {
            let _ = fs::remove_file(&shm_path);
        }

        // 4. Rename 1: move current DB aside to `archive.sqlite3.rollback-prev` + fsync dir.
        if prev_path.exists() {
            let _ = fs::remove_file(&prev_path);
        }
        if let Err(err) = fs::rename(&db_path, &prev_path) {
            let _ = fs::remove_file(&tmp_path);
            self.reopen_current_db_in_place()?;
            return Err(CoreError::from_io(&err, "move_old_db_for_rollback"));
        }
        fsync_dir(&self.vault_dir)?;

        // Deterministic crash-between-renames hook (B4-01): leaves rollback-prev + restore-tmp
        // on disk with archive.sqlite3 absent so Vault::open startup recovery is verified!
        if crash_between_renames_for_test {
            return Err(CoreError::Io {
                kind: std::io::ErrorKind::Interrupted,
                context: "simulated_crash_between_renames",
            });
        }

        // 5. Rename 2: atomically move verified restore-tmp -> live `archive.sqlite3` + fsync dir.
        if let Err(err) = fs::rename(&tmp_path, &db_path) {
            let _ = fs::remove_file(&tmp_path);
            fs::rename(&prev_path, &db_path)
                .map_err(|re| CoreError::from_io(&re, "rollback_after_rename2_failed"))?;
            fsync_dir(&self.vault_dir)?;
            self.reopen_current_db_in_place()?;
            return Err(CoreError::from_io(&err, "rename_restored_db_live"));
        }
        fsync_dir(&self.vault_dir)?;

        // 6. Open and verify the newly live database; roll back atomically on ANY error!
        let open_res: Result<(Connection, String, IdentityKeyState), CoreError> = (|| {
            if fail_after_rename_for_test {
                return Err(CoreError::Io {
                    kind: std::io::ErrorKind::Other,
                    context: "simulated_restore_swap_failure",
                });
            }
            set_private_file_perms(&db_path)?;
            let rw_flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let mut new_conn = Connection::open_with_flags(&db_path, rw_flags)
                .map_err(|e| CoreError::from_sqlite(&e, "open_restored_db_rw"))?;
            let new_vault_id = Self::inspect_verified_v1_schema(&new_conn)?;
            Self::configure_connection(&new_conn)?;
            Self::mark_index_drift_if_needed(&new_conn)?;
            let key_dir = resolve_key_dir(&self.vault_dir, &self.key_source);
            let new_key_state = Self::load_or_provision_existing_key(
                &mut new_conn,
                &new_vault_id,
                key_dir.as_deref(),
            )?;
            Self::verify_fts_runtime(&new_conn)?;
            Self::harden_sidecar_perms(&self.vault_dir)?;
            Ok((new_conn, new_vault_id, new_key_state))
        })();

        match open_res {
            Ok((new_conn, new_vault_id, new_key_state)) => {
                self.conn = new_conn;
                self.vault_id = new_vault_id;
                self.identity_key = new_key_state;
                let _ = fs::remove_file(&prev_path);
                fsync_dir(&self.vault_dir)?;
                Ok(())
            }
            Err(err) => {
                // Roll back cleanly and CHECK every rollback step — never swallow errors!
                if wal_path.exists() {
                    let _ = fs::remove_file(&wal_path);
                }
                if shm_path.exists() {
                    let _ = fs::remove_file(&shm_path);
                }
                if db_path.exists() {
                    fs::remove_file(&db_path)
                        .map_err(|re| CoreError::from_io(&re, "rollback_remove_failed_db"))?;
                }
                fs::rename(&prev_path, &db_path)
                    .map_err(|re| CoreError::from_io(&re, "rollback_rename_prev_db"))?;
                fsync_dir(&self.vault_dir)?;
                self.reopen_current_db_in_place()?;
                Err(err)
            }
        }
    }

    fn reopen_current_db_in_place(&mut self) -> Result<(), CoreError> {
        let db_path = self.vault_dir.join(DB_FILENAME);
        let rw_flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut conn = Connection::open_with_flags(&db_path, rw_flags)
            .map_err(|e| CoreError::from_sqlite(&e, "reopen_rollback_db"))?;
        Self::configure_connection(&conn)?;
        let vid = Self::inspect_verified_v1_schema(&conn)?;
        let key_dir = resolve_key_dir(&self.vault_dir, &self.key_source);
        let key_state = Self::load_or_provision_existing_key(&mut conn, &vid, key_dir.as_deref())?;
        Self::verify_fts_runtime(&conn)?;
        Self::harden_sidecar_perms(&self.vault_dir)?;
        self.conn = conn;
        self.vault_id = vid;
        self.identity_key = key_state;
        Ok(())
    }

    /// Internal crate accessor for upcoming storage/ingest/search modules.
    #[allow(dead_code)]
    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Internal mutable crate accessor for transactional core writes.
    #[allow(dead_code)]
    pub(crate) fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    /// Creates an isolated account scope for a platform.
    pub fn create_account_scope(
        &mut self,
        platform: &str,
        display_name: &str,
        account_tag: Option<&[u8]>,
    ) -> Result<AccountScope, CoreError> {
        let platform = platform.trim();
        let display_name = display_name.trim();
        if platform.is_empty() {
            return Err(CoreError::InvalidInput("platform must not be empty"));
        }
        if display_name.is_empty() {
            return Err(CoreError::InvalidInput("display_name must not be empty"));
        }
        if let Some(tag) = account_tag {
            if tag.is_empty() {
                return Err(CoreError::InvalidInput("account_tag must not be empty"));
            }
        }

        let id = Uuid::new_v4().to_string();
        let now = now_utc_ms();

        let res = self.conn.execute(
            "INSERT INTO account_scopes(id, platform, display_name, account_tag, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![&id, platform, display_name, account_tag, now, now],
        );

        match res {
            Ok(_) => Ok(AccountScope {
                id,
                platform: platform.to_string(),
                display_name: display_name.to_string(),
                has_account_tag: account_tag.is_some(),
                created_at: now,
                updated_at: now,
            }),
            Err(rusqlite::Error::SqliteFailure(ffi_err, _))
                if ffi_err.code == ErrorCode::ConstraintViolation =>
            {
                Err(CoreError::AccountScopeConflict)
            }
            Err(err) => Err(CoreError::from_sqlite(&err, "create_account_scope")),
        }
    }

    /// Lists all configured account scopes ordered by creation time.
    pub fn list_account_scopes(&self) -> Result<Vec<AccountScope>, CoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, platform, display_name, account_tag IS NOT NULL, created_at, updated_at
                 FROM account_scopes
                 ORDER BY created_at ASC, id ASC",
            )
            .map_err(|e| CoreError::from_sqlite(&e, "prepare_list_scopes"))?;

        let rows = stmt
            .query_map([], |row| {
                Ok(AccountScope {
                    id: row.get(0)?,
                    platform: row.get(1)?,
                    display_name: row.get(2)?,
                    has_account_tag: row.get(3)?,
                    created_at: row.get(4)?,
                    updated_at: row.get(5)?,
                })
            })
            .map_err(|e| CoreError::from_sqlite(&e, "query_list_scopes"))?;

        let mut scopes = Vec::new();
        for row in rows {
            scopes.push(row.map_err(|e| CoreError::from_sqlite(&e, "read_scope_row"))?);
        }
        Ok(scopes)
    }

    /// Collects a non-sensitive runtime health and capability report.
    pub fn health(&self) -> Result<VaultHealth, CoreError> {
        let schema_version: u32 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|e| CoreError::from_sqlite(&e, "health_user_version"))?;

        let sqlite_version: String = self
            .conn
            .query_row("SELECT sqlite_version()", [], |row| row.get(0))
            .map_err(|e| CoreError::from_sqlite(&e, "health_sqlite_version"))?;

        let journal_mode: String = self
            .conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .map_err(|e| CoreError::from_sqlite(&e, "health_journal_mode"))?;

        let fk: i64 = self
            .conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .map_err(|e| CoreError::from_sqlite(&e, "health_foreign_keys"))?;

        let sd: i64 = self
            .conn
            .query_row("PRAGMA secure_delete", [], |row| row.get(0))
            .map_err(|e| CoreError::from_sqlite(&e, "health_secure_delete"))?;

        let fts5_compiled: i64 = self
            .conn
            .query_row(
                "SELECT sqlite_compileoption_used('ENABLE_FTS5')",
                [],
                |row| row.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "health_fts5"))?;

        let fts5_sd: i64 = self
            .conn
            .query_row(
                "SELECT CAST(v AS INTEGER) FROM search_fts_config WHERE k = 'secure-delete'",
                [],
                |row| row.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "health_fts5_secure_delete"))?;

        let (index_version, tokenizer_version, normalization_version, index_status): (
            u32,
            String,
            String,
            String,
        ) = self
            .conn
            .query_row(
                "SELECT index_version, tokenizer_version, normalization_version, status
                 FROM index_metadata WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "health_index_metadata"))?;

        let scope_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM account_scopes", [], |row| row.get(0))
            .map_err(|e| CoreError::from_sqlite(&e, "health_scope_count"))?;

        let conversation_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM conversations", [], |row| row.get(0))
            .map_err(|e| CoreError::from_sqlite(&e, "health_conv_count"))?;

        let message_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .map_err(|e| CoreError::from_sqlite(&e, "health_msg_count"))?;

        Ok(VaultHealth {
            vault_id: self.vault_id.clone(),
            schema_version,
            sqlite_version,
            journal_mode,
            foreign_keys_enabled: fk == 1,
            secure_delete_enabled: sd == 1,
            single_writer_locked: true,
            identity_key_available: self.identity_key_available(),
            plaintext_storage_notice: true,
            import_readiness: ImportReadinessSummary::batch2_synthetic_verified(),
            fts: FtsCapabilities {
                fts5_enabled: fts5_compiled == 1,
                fts5_secure_delete: fts5_sd == 1,
                index_version,
                tokenizer_version,
                normalization_version,
                index_status,
            },
            scope_count,
            conversation_count,
            message_count,
        })
    }

    /// Explicitly checkpoints the WAL, closes SQLite, and releases the exclusive OS lock.
    pub fn close(self) -> Result<(), CoreError> {
        let (busy, _log, _checkpointed): (i64, i64, i64) = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(|e| CoreError::from_sqlite(&e, "wal_checkpoint_on_close"))?;

        // Close connection before releasing _lock.
        let Self { conn, _lock, .. } = self;
        conn.close()
            .map_err(|(_, e)| CoreError::from_sqlite(&e, "close_sqlite"))?;
        drop(_lock);

        if busy != 0 {
            return Err(CoreError::Database {
                code: Some(busy as i32),
                context: "wal_checkpoint_busy",
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ImportReadinessState;
    use tempfile::TempDir;

    /// Helper: converts a closed v1 vault back into clean DELETE journal mode and sets 0644 perms.
    fn convert_to_clean_delete_mode(db_path: &Path) {
        let raw = Connection::open(db_path).expect("raw open");
        let mode: String = raw
            .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
            .expect("switch to DELETE");
        assert!(mode.eq_ignore_ascii_case("delete"));
        raw.close().expect("close raw");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(db_path, fs::Permissions::from_mode(0o644)).expect("chmod 0644");
            if let Some(parent) = db_path.parent() {
                fs::set_permissions(parent, fs::Permissions::from_mode(0o755))
                    .expect("chmod dir 0755");
            }
        }
    }

    fn read_journal_mode_ro(db_path: &Path) -> String {
        let raw = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("ro open");
        let mode: String = raw
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("read journal_mode");
        raw.close().expect("close ro");
        mode
    }

    #[test]
    fn init_creates_schema_migrations_and_health_capabilities() {
        let tmp = TempDir::new().expect("tempdir");
        let vault_dir = tmp.path().join("vault");

        let vault = Vault::open(&vault_dir).expect("open vault");
        let health = vault.health().expect("vault health");

        assert_eq!(health.schema_version, 1);
        assert_eq!(
            health.import_readiness.state,
            ImportReadinessState::AllSyntheticTested
        );
        assert_eq!(
            health.import_readiness.tested_platforms,
            vec!["chatgpt", "deepseek", "claude"]
        );
        assert!(health.import_readiness.pending_platforms.is_empty());
        assert!(health.import_readiness.platforms.iter().all(|p| {
            p.disclosure.synthetic_tested
                && if p.platform == "chatgpt" {
                    p.disclosure.real_export_verified
                        && p.disclosure.evidence == "real_export_verified"
                } else {
                    !p.disclosure.real_export_verified && p.disclosure.evidence == "synthetic_only"
                }
        }));
        assert!(health.journal_mode.eq_ignore_ascii_case("wal"));
        assert!(health.foreign_keys_enabled);
        assert!(health.secure_delete_enabled);
        assert!(health.single_writer_locked);
        assert!(health.fts.fts5_enabled);
        assert!(health.fts.fts5_secure_delete);
        assert_eq!(health.fts.index_version, CURRENT_INDEX_VERSION);
        assert_eq!(health.fts.tokenizer_version, CURRENT_TOKENIZER_VERSION);
        assert_eq!(health.fts.index_status, "ready");
        assert_eq!(health.scope_count, 0);
        assert_eq!(health.conversation_count, 0);
        assert_eq!(health.message_count, 0);

        let vault_id = vault.vault_id().to_string();
        vault.close().expect("graceful close");

        // Re-opening preserves the same vault_id and passes checksum + structural verification.
        let reopened = Vault::open(&vault_dir).expect("reopen vault");
        assert_eq!(reopened.vault_id(), vault_id);
        reopened.close().expect("close reopened");
    }

    #[test]
    fn single_writer_lock_blocks_second_open_until_released() {
        let tmp = TempDir::new().expect("tempdir");
        let vault_dir = tmp.path().join("vault");

        let vault1 = Vault::open(&vault_dir).expect("open first writer");
        let err = Vault::open(&vault_dir)
            .err()
            .expect("second open must fail");
        assert!(matches!(err, CoreError::VaultLocked));

        vault1.close().expect("close first writer");

        let vault2 = Vault::open(&vault_dir).expect("open after lock release");
        vault2.close().expect("close second writer");
    }

    #[test]
    fn refuses_future_schema_version_without_downgrade() {
        let tmp = TempDir::new().expect("tempdir");
        let vault_dir = tmp.path().join("vault");

        let vault = Vault::open(&vault_dir).expect("init vault");
        vault
            .conn()
            .pragma_update(None, "user_version", 99u32)
            .expect("bump user_version");
        vault.close().expect("close");

        let err = Vault::open(&vault_dir)
            .err()
            .expect("future schema must fail");
        assert!(matches!(
            err,
            CoreError::UnsupportedFutureSchema {
                found: 99,
                supported: 1
            }
        ));

        let raw = Connection::open_with_flags(
            vault_dir.join(DB_FILENAME),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("raw ro open");
        let version: u32 = raw
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("read user_version");
        assert_eq!(version, 99);
    }

    #[test]
    fn b1_01_rejects_future_user_version_min_schema_and_bad_checksum_without_mutating_delete_db() {
        // Case A: DELETE-mode DB with user_version = 99
        {
            let tmp = TempDir::new().expect("tempdir");
            let vault_dir = tmp.path().join("future_uv");
            fs::create_dir_all(&vault_dir).expect("mkdir");
            let db_path = vault_dir.join(DB_FILENAME);

            let raw = Connection::open(&db_path).expect("create db");
            raw.execute_batch("PRAGMA journal_mode = DELETE; PRAGMA user_version = 99;")
                .expect("set delete + uv99");
            raw.close().expect("close");
            convert_to_clean_delete_mode(&db_path);

            let before_bytes = fs::read(&db_path).expect("read before");
            #[cfg(unix)]
            let (before_db_mode, before_dir_mode) = {
                use std::os::unix::fs::PermissionsExt;
                (
                    fs::metadata(&db_path).unwrap().permissions().mode() & 0o777,
                    fs::metadata(&vault_dir).unwrap().permissions().mode() & 0o777,
                )
            };

            let err = Vault::open(&vault_dir).err().expect("must reject uv=99");
            assert!(matches!(
                err,
                CoreError::UnsupportedFutureSchema {
                    found: 99,
                    supported: 1
                }
            ));

            assert_eq!(fs::read(&db_path).expect("read after"), before_bytes);
            assert!(read_journal_mode_ro(&db_path).eq_ignore_ascii_case("delete"));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    fs::metadata(&db_path).unwrap().permissions().mode() & 0o777,
                    before_db_mode
                );
                assert_eq!(
                    fs::metadata(&vault_dir).unwrap().permissions().mode() & 0o777,
                    before_dir_mode
                );
            }
        }

        // Case B: DELETE-mode v1 DB with min_compatible_schema = 2
        {
            let tmp = TempDir::new().expect("tempdir");
            let vault_dir = tmp.path().join("future_min_compat");
            let vault = Vault::open(&vault_dir).expect("init v1");
            vault
                .conn()
                .execute(
                    "UPDATE vault_meta SET value = '2' WHERE key = 'min_compatible_schema'",
                    [],
                )
                .expect("bump min_compatible_schema");
            vault.close().expect("close");

            let db_path = vault_dir.join(DB_FILENAME);
            convert_to_clean_delete_mode(&db_path);
            let before_bytes = fs::read(&db_path).expect("before");

            let err = Vault::open(&vault_dir)
                .err()
                .expect("must reject min_compat=2");
            assert!(matches!(
                err,
                CoreError::UnsupportedFutureSchema {
                    found: 2,
                    supported: 1
                }
            ));
            assert_eq!(fs::read(&db_path).expect("after"), before_bytes);
            assert!(read_journal_mode_ro(&db_path).eq_ignore_ascii_case("delete"));
        }

        // Case C: DELETE-mode v1 DB with corrupted migration checksum
        {
            let tmp = TempDir::new().expect("tempdir");
            let vault_dir = tmp.path().join("bad_checksum");
            let vault = Vault::open(&vault_dir).expect("init v1");
            vault
                .conn()
                .execute(
                    "UPDATE schema_migrations SET checksum = 'deadbeef' WHERE version = 1",
                    [],
                )
                .expect("corrupt checksum");
            vault.close().expect("close");

            let db_path = vault_dir.join(DB_FILENAME);
            convert_to_clean_delete_mode(&db_path);
            let before_bytes = fs::read(&db_path).expect("before");

            let err = Vault::open(&vault_dir)
                .err()
                .expect("must reject bad checksum");
            assert!(matches!(err, CoreError::SchemaIntegrityMismatch(_)));
            assert_eq!(fs::read(&db_path).expect("after"), before_bytes);
            assert!(read_journal_mode_ro(&db_path).eq_ignore_ascii_case("delete"));
        }

        // Case D: Preflight must see committed data residing ONLY in an uncheckpointed -wal file.
        {
            let tmp = TempDir::new().expect("tempdir");
            let vault_dir = tmp.path().join("wal_uncheckpointed");
            let mut vault = Vault::open(&vault_dir).expect("init v1");
            let scope = vault
                .create_account_scope("chatgpt", "WAL测试", None)
                .expect("create scope");
            let scope_id = scope.id.clone();
            vault.close().expect("close");

            let db_path = vault_dir.join(DB_FILENAME);
            let wal_path = vault_dir.join(WAL_FILENAME);

            // Hold a passive reader handle so SQLite does NOT checkpoint -wal when writer closes.
            let holder = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .expect("open holder");
            let _holder_ver: u32 = holder
                .query_row("PRAGMA user_version", [], |row| row.get(0))
                .expect("holder read");

            let raw = Connection::open(&db_path).expect("raw open wal");
            raw.execute_batch("PRAGMA wal_autocheckpoint = 0;")
                .expect("disable autocheckpoint");
            raw.execute(
                "UPDATE vault_meta SET value = '2' WHERE key = 'min_compatible_schema'",
                [],
            )
            .expect("write min_compat=2 to WAL");
            raw.close().expect("close raw writer");

            assert!(
                fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0) > 0,
                "WAL file must remain non-empty to prove preflight reads uncheckpointed WAL"
            );

            // Re-open must see min_compat=2 from committed uncheckpointed WAL and reject.
            let err = Vault::open(&vault_dir)
                .err()
                .expect("preflight must observe WAL-committed min_compat=2");
            assert!(matches!(
                err,
                CoreError::UnsupportedFutureSchema {
                    found: 2,
                    supported: 1
                }
            ));

            // Restore min_compat=1 and confirm valid WAL vault reopens with scope intact.
            let raw2 = Connection::open(&db_path).expect("raw2");
            raw2.execute(
                "UPDATE vault_meta SET value = '1' WHERE key = 'min_compatible_schema'",
                [],
            )
            .expect("restore min_compat=1");
            raw2.close().expect("close raw2");
            holder.close().expect("close holder");

            let reopened = Vault::open(&vault_dir).expect("reopen valid WAL vault");
            let scopes = reopened.list_account_scopes().expect("list scopes");
            assert_eq!(scopes.len(), 1);
            assert_eq!(scopes[0].id, scope_id);
            reopened.close().expect("close");
        }
    }

    #[test]
    fn b1_02_unversioned_non_empty_databases_rejected_without_side_effects() {
        let cases: &[(&str, &str)] = &[
            ("sqliteXnotes", "CREATE TABLE sqliteXnotes(id INTEGER);"),
            (
                "regular_table",
                "CREATE TABLE user_notes(id INTEGER PRIMARY KEY, body TEXT);",
            ),
            ("view_only", "CREATE VIEW lonely_view AS SELECT 1 AS x;"),
        ];

        for &(label, ddl) in cases {
            let tmp = TempDir::new().expect("tempdir");
            let vault_dir = tmp.path().join(label);
            fs::create_dir_all(&vault_dir).expect("mkdir");
            let db_path = vault_dir.join(DB_FILENAME);

            let raw = Connection::open(&db_path).expect("create db");
            raw.execute_batch("PRAGMA journal_mode = DELETE;")
                .expect("delete mode");
            raw.execute_batch(ddl).expect("create object");
            raw.close().expect("close");
            convert_to_clean_delete_mode(&db_path);

            let before_bytes = fs::read(&db_path).expect("before bytes");
            let err = Vault::open(&vault_dir)
                .err()
                .unwrap_or_else(|| panic!("case {label} must be rejected"));
            assert!(
                !vault_dir.join(LOCK_FILENAME).exists(),
                "unexpected lock: {label}"
            );
            assert!(matches!(err, CoreError::SchemaIntegrityMismatch(_)));
            assert_eq!(fs::read(&db_path).expect("after bytes"), before_bytes);
            assert!(read_journal_mode_ro(&db_path).eq_ignore_ascii_case("delete"));
        }

        // Truly empty unversioned SQLite file (0 schema objects, user_version=0) may initialize.
        let tmp = TempDir::new().expect("tempdir");
        let empty_dir = tmp.path().join("truly_empty");
        fs::create_dir_all(&empty_dir).expect("mkdir");
        let empty_db = empty_dir.join(DB_FILENAME);
        let raw = Connection::open(&empty_db).expect("create empty db");
        raw.close().expect("close empty");

        let vault = Vault::open(&empty_dir).expect("empty db must initialize");
        assert_eq!(vault.health().expect("health").schema_version, 1);
        vault.close().expect("close");
    }

    #[test]
    fn b1_03_rechecks_structure_on_writer_connection() {
        let tmp = TempDir::new().unwrap();
        Vault::open(tmp.path()).unwrap().close().unwrap();
        let path = tmp.path().join(DB_FILENAME);
        let before = Vault::preflight_existing_db(&path).unwrap();
        let writer = Connection::open(path).unwrap();
        writer.execute_batch("DROP INDEX native_conv").unwrap();
        assert!(matches!(
            Vault::reverify_before_write(&writer, &before),
            Err(CoreError::SchemaIntegrityMismatch(_))
        ));
    }

    #[test]
    fn b1_03_missing_non_unique_or_altered_critical_indexes_rejected() {
        let tamper_cases: &[(&str, &str)] = &[
            ("drop_native_conv", "DROP INDEX native_conv;"),
            ("bad_meta_checksum", "UPDATE vault_meta SET value='broken' WHERE key='schema_checksum'"),
            (
                "non_unique_native_conv",
                "DROP INDEX native_conv;
                 CREATE INDEX native_conv ON conversations(scope, native_id) WHERE native_id IS NOT NULL;",
            ),
            (
                "wrong_predicate_native_conv",
                "DROP INDEX native_conv;
                 CREATE UNIQUE INDEX native_conv ON conversations(scope, native_id) WHERE native_id <> '';",
            ),
            (
                "wrong_column_order_native_conv",
                "DROP INDEX native_conv;
                 CREATE UNIQUE INDEX native_conv ON conversations(native_id, scope) WHERE native_id IS NOT NULL;",
            ),
            ("drop_scope_identity", "DROP INDEX scope_identity;"),
            ("drop_native_msg", "DROP INDEX native_msg;"),
            ("drop_one_current", "DROP INDEX one_current;"),
        ];

        for &(label, tamper_sql) in tamper_cases {
            let tmp = TempDir::new().expect("tempdir");
            let vault_dir = tmp.path().join(label);
            let vault = Vault::open(&vault_dir).expect("init valid v1");
            vault.close().expect("close");

            let db_path = vault_dir.join(DB_FILENAME);
            let raw = Connection::open(&db_path).expect("tamper open");
            raw.execute_batch(tamper_sql).expect("apply tamper");
            raw.close().expect("close tamper");
            convert_to_clean_delete_mode(&db_path);

            let before_bytes = fs::read(&db_path).expect("before");
            let err = Vault::open(&vault_dir)
                .err()
                .unwrap_or_else(|| panic!("tamper {label} must be rejected"));
            assert!(matches!(err, CoreError::SchemaIntegrityMismatch(_)));
            assert_eq!(fs::read(&db_path).expect("after"), before_bytes);
            assert!(read_journal_mode_ro(&db_path).eq_ignore_ascii_case("delete"));
        }
    }

    #[test]
    fn b1_04_unrelated_directory_rejected_without_chmod_or_new_files() {
        let tmp = TempDir::new().expect("tempdir");
        let foreign_dir = tmp.path().join("foreign_dir");
        fs::create_dir_all(&foreign_dir).expect("create foreign dir");
        let sentinel_path = foreign_dir.join("unrelated.txt");
        fs::write(&sentinel_path, b"do-not-touch-me").expect("write sentinel");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&foreign_dir, fs::Permissions::from_mode(0o755))
                .expect("chmod 0755");
        }

        let err = Vault::open(&foreign_dir)
            .err()
            .expect("unrelated dir must be rejected");
        assert!(matches!(err, CoreError::UnrecognizedVaultDirectory));

        // Directory permissions, entry list, and sentinel contents must remain untouched.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&foreign_dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }

        let entries: Vec<String> = fs::read_dir(&foreign_dir)
            .expect("read_dir")
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries, vec!["unrelated.txt"]);
        assert_eq!(
            fs::read(&sentinel_path).expect("read sentinel"),
            b"do-not-touch-me"
        );
    }

    #[test]
    fn account_isolation_separates_identical_native_ids_and_enforces_scope_uniqueness() {
        let tmp = TempDir::new().expect("tempdir");
        let mut vault = Vault::open(tmp.path().join("vault")).expect("open vault");

        let personal = vault
            .create_account_scope("chatgpt", "ChatGPT 个人", Some(b"tag-personal"))
            .expect("create personal scope");
        let work = vault
            .create_account_scope("chatgpt", "ChatGPT 工作", Some(b"tag-work"))
            .expect("create work scope");

        let dup_scope = vault.create_account_scope("chatgpt", "重复标签", Some(b"tag-personal"));
        assert!(matches!(dup_scope, Err(CoreError::AccountScopeConflict)));

        let now = now_utc_ms();
        let insert_conv = |conn: &Connection, id: &str, scope: &str, native_id: &str| {
            conn.execute(
                "INSERT INTO conversations(
                    id, scope, kind, native_id, title, created_at, updated_at,
                    time_precision, first_seen_at, last_seen_at, completeness
                 ) VALUES (?1, ?2, 'thread', ?3, '测试标题', ?4, ?4, 'ms', ?4, ?4, 'full')",
                params![id, scope, native_id, now],
            )
        };

        insert_conv(vault.conn(), "conv-p1", &personal.id, "native-42").expect("personal conv");
        insert_conv(vault.conn(), "conv-w1", &work.id, "native-42").expect("work conv");

        let same_scope_dup = insert_conv(vault.conn(), "conv-p2", &personal.id, "native-42");
        assert!(same_scope_dup.is_err());

        let scopes = vault.list_account_scopes().expect("list scopes");
        assert_eq!(scopes.len(), 2);
        let ids: std::collections::HashSet<&str> = scopes.iter().map(|s| s.id.as_str()).collect();
        assert!(ids.contains(personal.id.as_str()));
        assert!(ids.contains(work.id.as_str()));

        vault.close().expect("close");
    }

    #[test]
    fn foreign_keys_tree_constraints_revisions_and_fts_delete_cycle() {
        let tmp = TempDir::new().expect("tempdir");
        let mut vault = Vault::open(tmp.path().join("vault")).expect("open vault");
        let scope = vault
            .create_account_scope("chatgpt", "默认空间", None)
            .expect("scope");
        let now = now_utc_ms();

        let bad_fk = vault.conn().execute(
            "INSERT INTO conversations(
                id, scope, kind, native_id, title, time_precision, first_seen_at, last_seen_at, completeness
             ) VALUES ('c-bad', 'nonexistent-scope', 'thread', NULL, 'x', 'unknown', ?1, ?1, 'unknown')",
            params![now],
        );
        assert!(bad_fk.is_err());

        vault
            .conn()
            .execute(
                "INSERT INTO conversations(
                    id, scope, kind, native_id, title, time_precision, first_seen_at, last_seen_at, completeness
                 ) VALUES ('c1', ?1, 'thread', 'nat-1', '中文搜索测试', 'ms', ?2, ?2, 'full')",
                params![&scope.id, now],
            )
            .expect("insert conv");

        let self_parent = vault.conn().execute(
            "INSERT INTO messages(
                id, conv, parent_id, position, role, structural, time_precision, first_seen_at
             ) VALUES ('m-self', 'c1', 'm-self', 0, 'user', 0, 'ms', ?1)",
            params![now],
        );
        assert!(self_parent.is_err());

        vault
            .conn()
            .execute(
                "INSERT INTO messages(
                    id, conv, native_id, parent_id, position, role, structural, active, time_precision, first_seen_at
                 ) VALUES ('m1', 'c1', 'nm1', NULL, 0, 'user', 0, 1, 'ms', ?1)",
                params![now],
            )
            .expect("insert m1");

        vault
            .conn()
            .execute(
                "INSERT INTO message_revisions(
                    id, msg, seq, content_hash, observed_at, time_precision, state, status
                 ) VALUES ('r1', 'm1', 1, X'0102', ?1, 'ms', 'current', 'complete')",
                params![now],
            )
            .expect("insert r1");

        let second_current = vault.conn().execute(
            "INSERT INTO message_revisions(
                id, msg, seq, content_hash, observed_at, time_precision, state, status
             ) VALUES ('r2', 'm1', 2, X'0304', ?1, 'ms', 'current', 'complete')",
            params![now],
        );
        assert!(second_current.is_err());

        let bad_json = vault.conn().execute(
            "INSERT INTO content_blocks(
                rev, ord, kind, body, visibility, searchable, availability, metadata_json
             ) VALUES ('r1', 0, 'text', 'hello', 'normal', 1, 'full', '{not-json')",
            [],
        );
        assert!(bad_json.is_err());

        vault
            .conn()
            .execute(
                "INSERT INTO content_blocks(
                    rev, ord, kind, body, visibility, searchable, availability
                 ) VALUES ('r1', 0, 'text', '中文分词验证', 'normal', 1, 'full')",
                [],
            )
            .expect("insert valid block");

        vault
            .conn()
            .execute("INSERT INTO search_docs(conv, rev) VALUES ('c1', 'r1')", [])
            .expect("insert search_docs");
        let doc_rowid = vault.conn().last_insert_rowid();
        let tokens = "c2e4b8ade69687 c2e69687e58886 c2e58886e8af8d";

        vault
            .conn()
            .execute(
                "INSERT INTO search_fts(rowid, tokens) VALUES (?1, ?2)",
                params![doc_rowid, tokens],
            )
            .expect("insert fts");

        let hit_count: i64 = vault
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM search_fts WHERE search_fts MATCH 'c2e58886e8af8d'",
                [],
                |row| row.get(0),
            )
            .expect("fts query");
        assert_eq!(hit_count, 1);

        vault
            .conn()
            .execute(
                "INSERT INTO search_fts(search_fts, rowid, tokens) VALUES('delete', ?1, ?2)",
                params![doc_rowid, tokens],
            )
            .expect("fts exact-token delete");

        let hit_after: i64 = vault
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM search_fts WHERE search_fts MATCH 'c2e58886e8af8d'",
                [],
                |row| row.get(0),
            )
            .expect("fts query after delete");
        assert_eq!(hit_after, 0);

        vault
            .conn()
            .execute("DELETE FROM conversations WHERE id = 'c1'", [])
            .expect("cascade delete conv");
        let remaining_blocks: i64 = vault
            .conn()
            .query_row("SELECT COUNT(*) FROM content_blocks", [], |row| row.get(0))
            .expect("count blocks");
        assert_eq!(remaining_blocks, 0);

        vault.close().expect("close");
    }

    #[test]
    fn analyzer_version_mismatch_marks_index_rebuild_required() {
        let tmp = TempDir::new().expect("tempdir");
        let vault_dir = tmp.path().join("vault");

        let vault = Vault::open(&vault_dir).expect("init");
        vault
            .conn()
            .execute(
                "UPDATE index_metadata SET tokenizer_version = 'cq-tok-v0' WHERE id = 1",
                [],
            )
            .expect("simulate older tokenizer");
        vault.close().expect("close");

        let reopened = Vault::open(&vault_dir).expect("reopen");
        let health = reopened.health().expect("health");
        assert_eq!(health.fts.index_status, "rebuild_required");
        reopened.close().expect("close");
    }

    #[cfg(unix)]
    #[test]
    fn unix_private_permissions_and_symlink_rejection() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let tmp = TempDir::new().expect("tempdir");
        let vault_dir = tmp.path().join("vault");

        let vault = Vault::open(&vault_dir).expect("open");
        let dir_mode = fs::metadata(&vault_dir).unwrap().permissions().mode() & 0o777;
        let db_mode = fs::metadata(vault_dir.join(DB_FILENAME))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let lock_mode = fs::metadata(vault_dir.join(LOCK_FILENAME))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;

        assert_eq!(dir_mode, 0o700);
        assert_eq!(db_mode, 0o600);
        assert_eq!(lock_mode, 0o600);
        vault.close().expect("close");

        let link_path = tmp.path().join("vault-link");
        symlink(&vault_dir, &link_path).expect("create symlink");
        let err = Vault::open(&link_path).err().expect("symlink must fail");
        assert!(matches!(err, CoreError::SymlinkRejected));
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_test_vectors() {
        let hex = |bytes: &[u8]| -> String {
            let mut s = String::with_capacity(bytes.len() * 2);
            for b in bytes {
                use std::fmt::Write as _;
                let _ = write!(&mut s, "{b:02x}");
            }
            s
        };
        // RFC 4231 Test Case 1
        let k1 = [0x0bu8; 20];
        let m1 = b"Hi There";
        assert_eq!(
            hex(&hmac_sha256(&k1, m1)),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // RFC 4231 Test Case 2 ("Jefe")
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // RFC 4231 Test Case 3
        let k3 = [0xaau8; 20];
        let m3 = [0xddu8; 50];
        assert_eq!(
            hex(&hmac_sha256(&k3, &m3)),
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
        );
        // RFC 4231 Test Case 6 (key > 64-byte block size)
        let k6 = [0xaau8; 131];
        let m6 = b"Test Using Larger Than Block-Size Key - Hash Key First";
        assert_eq!(
            hex(&hmac_sha256(&k6, m6)),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }
}
