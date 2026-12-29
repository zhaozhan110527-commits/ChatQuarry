//! Single-conversation permanent deletion with keyed re-import blocking, manual consistent
//! plaintext backup (`VACUUM INTO` + ZIP manifest + SHA-256), and isolated verified restore
//! with automatic pre-restore backup and atomic rollback (FRAMEWORK_V2 §8, CONFIRM_V01 §2 & §5).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::domain::{
    BackupManifest, BackupReport, CoreError, DeleteConversationPreview, DeleteConversationReport,
    DeleteConversationRequest, RestoreOptions, RestorePreview, RestoreReport,
    ScopeDeletionMarkerSummary, VaultRecordCounts, PLAINTEXT_BACKUP_WARNING_EN,
    PLAINTEXT_BACKUP_WARNING_ZH,
};
use crate::search;
use crate::storage::{
    ct_eq, hmac_sha256, reject_if_symlink, set_private_dir_perms, set_private_file_perms, Vault,
    DB_FILENAME,
};
use crate::{
    CURRENT_INDEX_VERSION, CURRENT_NORMALIZATION_VERSION, CURRENT_SCHEMA_VERSION,
    CURRENT_TOKENIZER_VERSION, MIN_COMPATIBLE_SCHEMA_VERSION,
};

pub const BACKUP_FORMAT_V1: &str = "chatquarry-backup-v1";
pub(crate) const LAST_DELETION_EVENT_META_KEY: &str = "last_deletion_event_at";

const MAX_BACKUP_MANIFEST_BYTES: usize = 256 * 1024;
const MAX_BACKUP_UNCOMPRESSED_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB
const MAX_BACKUP_COMPRESSION_RATIO: u64 = 100;

fn append_len_framed(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn hex_encode_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn sha256_file(path: &Path) -> Result<(u64, String), CoreError> {
    reject_if_symlink(path)?;
    let mut file = File::open(path).map_err(|e| CoreError::from_io(&e, "open_file_for_sha256"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| CoreError::from_io(&e, "read_file_for_sha256"))?;
        if n == 0 {
            break;
        }
        total = total
            .checked_add(n as u64)
            .ok_or(CoreError::SecurityLimitExceeded("file size overflow"))?;
        hasher.update(&buf[..n]);
    }
    Ok((total, hex_encode_lower(&hasher.finalize())))
}

/// Computes the domain-separated, length-framed keyed HMAC-SHA256 deletion marker tag (FRAMEWORK_V2 §8).
///
/// Stores ZERO plaintext native IDs in `deletion_markers`.
pub fn compute_deletion_marker_tag(
    secret: &[u8; 32],
    vault_id: &str,
    scope_id: &str,
    namespace: &str,
    source_id: &str,
) -> Vec<u8> {
    let mut msg = Vec::with_capacity(
        64 + vault_id.len() + scope_id.len() + namespace.len() + source_id.len(),
    );
    append_len_framed(&mut msg, "cq-del-hmac-v1");
    append_len_framed(&mut msg, vault_id);
    append_len_framed(&mut msg, scope_id);
    append_len_framed(&mut msg, namespace);
    append_len_framed(&mut msg, source_id);
    hmac_sha256(secret, &msg).to_vec()
}

/// Canonical primary namespace for conversation native IDs in deletion markers.
pub(crate) fn primary_conv_marker_namespace(platform: &str) -> String {
    format!("{}:conv", platform.trim().to_ascii_lowercase())
}

/// RAII private temporary directory created outside `vault_dir`, cleaned up automatically on Drop.
struct PrivateStagingDir {
    path: PathBuf,
}

impl PrivateStagingDir {
    fn create(prefix: &str) -> Result<Self, CoreError> {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).map_err(|e| CoreError::from_io(&e, "create_staging_dir"))?;
        set_private_dir_perms(&dir)?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateStagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn collect_vault_counts(conn: &Connection) -> Result<VaultRecordCounts, CoreError> {
    let scopes: i64 = conn
        .query_row("SELECT COUNT(*) FROM account_scopes", [], |r| r.get(0))
        .map_err(|e| CoreError::from_sqlite(&e, "count_backup_scopes"))?;
    let conversations: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM conversations c
             LEFT JOIN conversation_user_state us ON us.conv = c.id
             WHERE us.deleted_at IS NULL",
            [],
            |r| r.get(0),
        )
        .map_err(|e| CoreError::from_sqlite(&e, "count_backup_convs"))?;
    let messages: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages m
             JOIN conversations c ON c.id = m.conv
             LEFT JOIN conversation_user_state us ON us.conv = c.id
             WHERE m.structural = 0 AND us.deleted_at IS NULL",
            [],
            |r| r.get(0),
        )
        .map_err(|e| CoreError::from_sqlite(&e, "count_backup_msgs"))?;
    let revisions: i64 = conn
        .query_row("SELECT COUNT(*) FROM message_revisions", [], |r| r.get(0))
        .map_err(|e| CoreError::from_sqlite(&e, "count_backup_revs"))?;
    let branches: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM (
                 SELECT conv, parent_id
                 FROM messages
                 WHERE parent_id IS NOT NULL
                 GROUP BY conv, parent_id
                 HAVING COUNT(*) > 1
             )",
            [],
            |r| r.get(0),
        )
        .map_err(|e| CoreError::from_sqlite(&e, "count_backup_branches"))?;
    let favorites: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM conversation_user_state
             WHERE favorite = 1 AND deleted_at IS NULL",
            [],
            |r| r.get(0),
        )
        .map_err(|e| CoreError::from_sqlite(&e, "count_backup_favorites"))?;
    let deletion_markers: i64 = conn
        .query_row("SELECT COUNT(*) FROM deletion_markers", [], |r| r.get(0))
        .map_err(|e| CoreError::from_sqlite(&e, "count_backup_markers"))?;

    Ok(VaultRecordCounts {
        scopes: scopes as usize,
        conversations: conversations as usize,
        messages: messages as usize,
        revisions: revisions as usize,
        branches: branches as usize,
        favorites: favorites as usize,
        deletion_markers: deletion_markers as usize,
    })
}

fn verify_sqlite_integrity_and_graph(
    conn: &Connection,
    allow_recoverable_fts_error: bool,
) -> Result<bool, CoreError> {
    let integrity_rows: Vec<String> = {
        let mut stmt = conn
            .prepare("PRAGMA integrity_check")
            .map_err(|e| CoreError::from_sqlite(&e, "backup_pragma_integrity_check"))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| CoreError::from_sqlite(&e, "backup_query_integrity_check"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::from_sqlite(&e, "backup_collect_integrity_check"))?
    };
    let mut fts_only_error = false;
    if !(integrity_rows.len() == 1 && integrity_rows[0].eq_ignore_ascii_case("ok")) {
        let only_fts_inverted_err = allow_recoverable_fts_error
            && !integrity_rows.is_empty()
            && integrity_rows.iter().all(|msg| {
                msg.eq_ignore_ascii_case("malformed inverted index for FTS5 table main.search_fts")
            });
        if only_fts_inverted_err {
            fts_only_error = true;
        } else {
            return Err(CoreError::BackupCorrupt("sqlite integrity_check failed"));
        }
    }

    let mut fk_stmt = conn
        .prepare("PRAGMA foreign_key_check")
        .map_err(|e| CoreError::from_sqlite(&e, "backup_pragma_fk_check"))?;
    let mut fk_rows = fk_stmt
        .query([])
        .map_err(|e| CoreError::from_sqlite(&e, "backup_query_fk_check"))?;
    if fk_rows
        .next()
        .map_err(|e| CoreError::from_sqlite(&e, "backup_next_fk_check"))?
        .is_some()
    {
        return Err(CoreError::BackupCorrupt("sqlite foreign_key_check failed"));
    }

    // Verify all message parent graphs are acyclic and active_node belongs to the same conversation.
    let mut msg_stmt = conn
        .prepare("SELECT conv, id, parent_id FROM messages")
        .map_err(|e| CoreError::from_sqlite(&e, "backup_prepare_msg_graph"))?;
    let mut by_conv: HashMap<String, HashMap<String, Option<String>>> = HashMap::new();
    let msg_rows = msg_stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(|e| CoreError::from_sqlite(&e, "backup_query_msg_graph"))?;
    for row in msg_rows {
        let (conv_id, msg_id, parent_id) =
            row.map_err(|e| CoreError::from_sqlite(&e, "backup_read_msg_graph"))?;
        by_conv
            .entry(conv_id)
            .or_default()
            .insert(msg_id, parent_id);
    }

    for parents_map in by_conv.values() {
        let mut color: HashMap<&str, u8> = HashMap::with_capacity(parents_map.len());
        for start in parents_map.keys() {
            if color.get(start.as_str()).copied().unwrap_or(0) != 0 {
                continue;
            }
            let mut stack: Vec<(&str, bool)> = vec![(start.as_str(), false)];
            while let Some((node, done)) = stack.pop() {
                if done {
                    color.insert(node, 2);
                    continue;
                }
                match color.get(node).copied().unwrap_or(0) {
                    1 => return Err(CoreError::CycleDetected),
                    2 => continue,
                    _ => {}
                }
                color.insert(node, 1);
                stack.push((node, true));
                if let Some(Some(parent)) = parents_map.get(node) {
                    if !parents_map.contains_key(parent.as_str()) {
                        return Err(CoreError::BackupCorrupt(
                            "message parent belongs to another conversation or is missing",
                        ));
                    }
                    if color.get(parent.as_str()).copied().unwrap_or(0) == 1 {
                        return Err(CoreError::CycleDetected);
                    }
                    if color.get(parent.as_str()).copied().unwrap_or(0) == 0 {
                        stack.push((parent.as_str(), false));
                    }
                }
            }
        }
    }

    let mut conv_stmt = conn
        .prepare("SELECT id, active_node FROM conversations WHERE active_node IS NOT NULL")
        .map_err(|e| CoreError::from_sqlite(&e, "backup_check_active_node"))?;
    let conv_rows = conv_stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| CoreError::from_sqlite(&e, "backup_query_active_node"))?;
    for row in conv_rows {
        let (conv_id, active_id) =
            row.map_err(|e| CoreError::from_sqlite(&e, "backup_read_active_node"))?;
        let belongs = by_conv
            .get(&conv_id)
            .is_some_and(|m| m.contains_key(&active_id));
        if !belongs {
            return Err(CoreError::BackupCorrupt(
                "conversation active_node references nonexistent or foreign message",
            ));
        }
    }

    Ok(fts_only_error)
}

fn check_fts_needs_rebuild_on_ro(conn: &Connection) -> Result<bool, CoreError> {
    let (idx_ver, tok_ver, norm_ver, status): (u32, String, String, String) = conn
        .query_row(
            "SELECT index_version, tokenizer_version, normalization_version, status
             FROM index_metadata WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(|_| CoreError::BackupCorrupt("missing index_metadata in backup"))?;
    if idx_ver != CURRENT_INDEX_VERSION
        || tok_ver != CURRENT_TOKENIZER_VERSION
        || norm_ver != CURRENT_NORMALIZATION_VERSION
        || status != "ready"
    {
        return Ok(true);
    }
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
                           SELECT 1 FROM search_docs sd WHERE sd.conv = c.id AND sd.rev IS NULL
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
            |r| r.get(0),
        )
        .map_err(|e| CoreError::from_sqlite(&e, "backup_check_missing_search_docs"))?;
    if missing_docs != 0 {
        return Ok(true);
    }

    let doc_cnt: i64 = conn
        .query_row("SELECT COUNT(*) FROM search_docs", [], |r| r.get(0))
        .map_err(|e| CoreError::from_sqlite(&e, "backup_count_search_docs"))?;
    if doc_cnt > 0 {
        let has_docsize: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'search_fts_docsize'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "backup_check_docsize"))?;
        if has_docsize == 1 {
            let fts_cnt: i64 = conn
                .query_row("SELECT COUNT(*) FROM search_fts_docsize", [], |r| r.get(0))
                .map_err(|e| CoreError::from_sqlite(&e, "backup_count_docsize"))?;
            if fts_cnt < doc_cnt {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

struct VerifiedBackupStaging {
    _staging: PrivateStagingDir,
    db_path: PathBuf,
    backup_sha256: String,
    manifest: BackupManifest,
    fts_rebuild_needed: bool,
}

fn extract_and_verify_backup_zip(backup_path: &Path) -> Result<VerifiedBackupStaging, CoreError> {
    reject_if_symlink(backup_path)?;
    let meta = fs::symlink_metadata(backup_path)
        .map_err(|e| CoreError::from_io(&e, "stat_backup_archive"))?;
    if meta.file_type().is_symlink() {
        return Err(CoreError::SymlinkRejected);
    }
    if !meta.file_type().is_file() {
        return Err(CoreError::InvalidInput("backup path is not a regular file"));
    }

    let (_pkg_size, backup_sha256) = sha256_file(backup_path)?;

    let file =
        File::open(backup_path).map_err(|e| CoreError::from_io(&e, "open_backup_archive"))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|_| CoreError::BackupCorrupt("not a valid zip backup archive"))?;

    if archive.is_empty() || archive.len() > 8 {
        return Err(CoreError::BackupCorrupt(
            "unexpected entry count in backup archive",
        ));
    }

    let mut seen_names: HashSet<String> = HashSet::new();
    let mut manifest_idx: Option<usize> = None;
    let mut db_idx: Option<usize> = None;

    for i in 0..archive.len() {
        let entry = archive
            .by_index_raw(i)
            .map_err(|_| CoreError::BackupCorrupt("unreadable zip entry header"))?;
        if entry.encrypted() {
            return Err(CoreError::BackupCorrupt(
                "encrypted zip backup not supported in v0.1",
            ));
        }
        let raw_name = entry.name().to_string();
        if raw_name.starts_with('/')
            || raw_name.starts_with('\\')
            || raw_name.contains("..")
            || raw_name.contains('\\')
            || raw_name.contains(':')
        {
            return Err(CoreError::BackupCorrupt(
                "unsafe entry path in backup archive",
            ));
        }
        if let Some(mode) = entry.unix_mode() {
            if (mode & 0o170000) == 0o120000 {
                return Err(CoreError::SymlinkRejected);
            }
        }
        if !seen_names.insert(raw_name.clone()) {
            return Err(CoreError::BackupCorrupt(
                "duplicate entry in backup archive",
            ));
        }
        match raw_name.as_str() {
            "manifest.json" => manifest_idx = Some(i),
            DB_FILENAME => db_idx = Some(i),
            _ => {
                return Err(CoreError::BackupCorrupt(
                    "unexpected file entry inside backup archive",
                ));
            }
        }
    }

    let m_idx = manifest_idx.ok_or(CoreError::BackupCorrupt("missing manifest.json"))?;
    let d_idx = db_idx.ok_or(CoreError::BackupCorrupt("missing archive.sqlite3"))?;

    // 1. Read and validate manifest.json within strict byte limit.
    let manifest: BackupManifest = {
        let mut entry = archive
            .by_index(m_idx)
            .map_err(|_| CoreError::BackupCorrupt("cannot open manifest.json"))?;
        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = entry
                .read(&mut buf)
                .map_err(|_| CoreError::BackupCorrupt("failed reading manifest.json"))?;
            if n == 0 {
                break;
            }
            if raw.len().saturating_add(n) > MAX_BACKUP_MANIFEST_BYTES {
                return Err(CoreError::SecurityLimitExceeded(
                    "backup manifest exceeds byte limit",
                ));
            }
            raw.extend_from_slice(&buf[..n]);
        }
        serde_json::from_slice(&raw)
            .map_err(|_| CoreError::BackupCorrupt("malformed manifest.json"))?
    };

    if manifest.format != BACKUP_FORMAT_V1 {
        return Err(CoreError::BackupCorrupt("unsupported backup format"));
    }
    if manifest.schema_version > CURRENT_SCHEMA_VERSION {
        return Err(CoreError::UnsupportedFutureSchema {
            found: manifest.schema_version,
            supported: CURRENT_SCHEMA_VERSION,
        });
    }
    if manifest.min_compatible_schema > CURRENT_SCHEMA_VERSION {
        return Err(CoreError::UnsupportedFutureSchema {
            found: manifest.min_compatible_schema,
            supported: CURRENT_SCHEMA_VERSION,
        });
    }
    if manifest.db_file != DB_FILENAME || manifest.includes_identity_key {
        return Err(CoreError::BackupCorrupt(
            "unexpected backup manifest security fields",
        ));
    }

    // 2. Stream-extract archive.sqlite3 into isolated private staging dir while checking size,
    //    compression ratio, and cryptographic SHA-256 against manifest.json!
    let staging = PrivateStagingDir::create("cq-restore-stage")?;
    let db_path = staging.path().join(DB_FILENAME);
    {
        let mut entry = archive
            .by_index(d_idx)
            .map_err(|_| CoreError::BackupCorrupt("cannot open archive.sqlite3"))?;
        let compressed_size = entry.compressed_size();
        let mut out_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&db_path)
            .map_err(|e| CoreError::from_io(&e, "create_staged_restore_db"))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 32 * 1024];
        let mut total_read: u64 = 0;

        loop {
            let n = entry
                .read(&mut buf)
                .map_err(|_| CoreError::BackupCorrupt("corrupt zip payload for archive.sqlite3"))?;
            if n == 0 {
                break;
            }
            total_read = total_read
                .checked_add(n as u64)
                .ok_or(CoreError::SecurityLimitExceeded("backup size overflow"))?;
            if total_read > MAX_BACKUP_UNCOMPRESSED_BYTES {
                return Err(CoreError::SecurityLimitExceeded(
                    "backup database exceeds uncompressed limit",
                ));
            }
            if compressed_size == 0 && total_read > 0 {
                return Err(CoreError::SecurityLimitExceeded(
                    "zero compressed size with non-empty backup data",
                ));
            }
            if compressed_size > 0
                && total_read > 1024 * 1024
                && total_read / compressed_size > MAX_BACKUP_COMPRESSION_RATIO
            {
                return Err(CoreError::SecurityLimitExceeded(
                    "backup archive exceeded compression ratio limit",
                ));
            }
            hasher.update(&buf[..n]);
            out_file
                .write_all(&buf[..n])
                .map_err(|e| CoreError::from_io(&e, "write_staged_restore_db"))?;
        }
        out_file
            .sync_all()
            .map_err(|e| CoreError::from_io(&e, "sync_staged_restore_db"))?;
        set_private_file_perms(&db_path)?;

        let actual_sha256 = hex_encode_lower(&hasher.finalize());
        if total_read != manifest.db_size_bytes
            || !ct_eq(
                actual_sha256.as_bytes(),
                manifest.db_sha256.trim().to_ascii_lowercase().as_bytes(),
            )
        {
            return Err(CoreError::BackupCorrupt(
                "backup archive.sqlite3 checksum or size mismatch",
            ));
        }
    }

    // 3. Strictly READ-ONLY SQLite schema, integrity, FK, graph, vault_id, and manifest count verification.
    let ro_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let ro_conn = Connection::open_with_flags(&db_path, ro_flags)
        .map_err(|_| CoreError::BackupCorrupt("extracted file is not a valid sqlite database"))?;

    let db_vault_id = Vault::inspect_verified_v1_schema(&ro_conn)?;
    if db_vault_id != manifest.vault_id {
        return Err(CoreError::BackupCorrupt(
            "backup manifest vault_id does not match database",
        ));
    }

    let fts_integrity_error = verify_sqlite_integrity_and_graph(&ro_conn, true)?;

    let actual_counts = collect_vault_counts(&ro_conn)?;
    if actual_counts != manifest.counts {
        return Err(CoreError::BackupCorrupt(
            "backup manifest counts do not match database contents",
        ));
    }

    let fts_rebuild_needed = fts_integrity_error || check_fts_needs_rebuild_on_ro(&ro_conn)?;
    drop(ro_conn);

    Ok(VerifiedBackupStaging {
        _staging: staging,
        db_path,
        backup_sha256,
        manifest,
        fts_rebuild_needed,
    })
}

fn resolve_backup_dest_path(dest: &Path, prefix: &str) -> Result<(String, PathBuf), CoreError> {
    if dest.as_os_str().is_empty() {
        return Err(CoreError::InvalidInput("backup destination path is empty"));
    }
    reject_if_symlink(dest)?;

    match fs::symlink_metadata(dest) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(CoreError::SymlinkRejected);
            }
            if meta.file_type().is_dir() {
                let ts = Utc::now().format("%Y%m%d-%H%M%S");
                for idx in 0..=999usize {
                    let fname = if idx == 0 {
                        format!("{prefix}-{ts}.zip")
                    } else {
                        format!("{prefix}-{ts}-{idx}.zip")
                    };
                    let candidate = dest.join(&fname);
                    reject_if_symlink(&candidate)?;
                    if !candidate.exists() {
                        return Ok((fname, candidate));
                    }
                }
                return Err(CoreError::FileAlreadyExists);
            }
            // Existing file -> refuse to silently overwrite!
            Err(CoreError::FileAlreadyExists)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let parent = dest
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .ok_or(CoreError::InvalidInput("backup parent directory invalid"))?;
            reject_if_symlink(parent)?;
            let parent_meta = fs::symlink_metadata(parent)
                .map_err(|err| CoreError::from_io(&err, "stat_backup_parent_dir"))?;
            if parent_meta.file_type().is_symlink() {
                return Err(CoreError::SymlinkRejected);
            }
            if !parent_meta.file_type().is_dir() {
                return Err(CoreError::InvalidInput(
                    "backup parent path is not a directory",
                ));
            }
            let fname = dest
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("backup.zip")
                .to_string();
            Ok((fname, dest.to_path_buf()))
        }
        Err(e) => Err(CoreError::from_io(&e, "stat_backup_dest")),
    }
}

type DeletionMarkerRow = (String, Vec<u8>, i64, i64);

struct MarkerScopeSnapshot {
    id: String,
    platform: String,
    display_name: String,
    account_tag: Option<Vec<u8>>,
    created_at: i64,
    updated_at: i64,
}

#[derive(Default)]
struct MarkerCarryoverPlan {
    scopes_to_insert: Vec<MarkerScopeSnapshot>,
    preservable_markers: Vec<DeletionMarkerRow>,
    unpreservable_marker_count: usize,
}

/// Computes an exact, zero-guess plan for preserving active same-vault deletion markers
/// across a restore onto an older snapshot that may predate newly created scopes (B4-03).
///
/// - Never guesses or rebinds scopes by display name.
/// - Carries over the exact immutable `account_scopes` row when its `scope.id` is absent
///   from the older snapshot and does not conflict on `(platform, account_tag)`.
/// - Counts any conflicting markers as `unpreservable_marker_count` so default preserve mode
///   fails closed rather than silently dropping deletion protection.
fn plan_marker_carryover(
    live_conn: &Connection,
    staged_conn: &Connection,
) -> Result<MarkerCarryoverPlan, CoreError> {
    let markers: Vec<DeletionMarkerRow> = {
        let mut stmt = live_conn
            .prepare("SELECT scope, tag, key_version, created_at FROM deletion_markers")
            .map_err(|e| CoreError::from_sqlite(&e, "snapshot_current_del_markers"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(|e| CoreError::from_sqlite(&e, "query_current_del_markers"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::from_sqlite(&e, "collect_current_del_markers"))?
    };

    if markers.is_empty() {
        return Ok(MarkerCarryoverPlan::default());
    }

    let mut by_scope: HashMap<String, Vec<DeletionMarkerRow>> = HashMap::new();
    for m in markers {
        by_scope.entry(m.0.clone()).or_default().push(m);
    }

    let mut plan = MarkerCarryoverPlan::default();
    let mut scope_ids: Vec<String> = by_scope.keys().cloned().collect();
    scope_ids.sort();

    for scope_id in scope_ids {
        let scope_markers = by_scope.remove(&scope_id).unwrap_or_default();
        let live_scope: Option<MarkerScopeSnapshot> = live_conn
            .query_row(
                "SELECT id, platform, display_name, account_tag, created_at, updated_at
                 FROM account_scopes WHERE id = ?1",
                params![&scope_id],
                |r| {
                    Ok(MarkerScopeSnapshot {
                        id: r.get(0)?,
                        platform: r.get(1)?,
                        display_name: r.get(2)?,
                        account_tag: r.get(3)?,
                        created_at: r.get(4)?,
                        updated_at: r.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "load_live_marker_scope"))?;

        let Some(live_s) = live_scope else {
            plan.unpreservable_marker_count += scope_markers.len();
            continue;
        };

        let staged_scope: Option<(String, Option<Vec<u8>>)> = staged_conn
            .query_row(
                "SELECT platform, account_tag FROM account_scopes WHERE id = ?1",
                params![&scope_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "check_staged_marker_scope"))?;

        if let Some((staged_platform, staged_tag)) = staged_scope {
            let platform_ok = staged_platform.eq_ignore_ascii_case(&live_s.platform);
            let tag_ok = match (&staged_tag, &live_s.account_tag) {
                (Some(st), Some(lt)) => st == lt,
                _ => true,
            };
            if platform_ok && tag_ok {
                plan.preservable_markers.extend(scope_markers);
            } else {
                plan.unpreservable_marker_count += scope_markers.len();
            }
        } else {
            // Post-backup scope: safe to carry over iff no OTHER scope in the backup already owns
            // the same `(platform, account_tag)`.
            let tag_conflict = if let Some(ref lt) = live_s.account_tag {
                let owner: Option<String> = staged_conn
                    .query_row(
                        "SELECT id FROM account_scopes
                         WHERE platform = ?1 AND account_tag = ?2 AND id <> ?3",
                        params![&live_s.platform, lt, &live_s.id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| CoreError::from_sqlite(&e, "check_staged_scope_tag_conflict"))?;
                owner.is_some()
            } else {
                false
            };

            if tag_conflict {
                plan.unpreservable_marker_count += scope_markers.len();
            } else {
                plan.scopes_to_insert.push(live_s);
                plan.preservable_markers.extend(scope_markers);
            }
        }
    }

    Ok(plan)
}

fn default_pre_restore_backup_dir(vault_dir: &Path) -> Result<PathBuf, CoreError> {
    let parent = vault_dir
        .parent()
        .ok_or(CoreError::InvalidInput("vault directory has no parent"))?;
    let dir = parent.join(".cq-pre-restore-backups");
    reject_if_symlink(&dir)?;
    if !dir.exists() {
        fs::create_dir_all(&dir)
            .map_err(|e| CoreError::from_io(&e, "create_pre_restore_backup_dir"))?;
        set_private_dir_perms(&dir)?;
    }
    Ok(dir)
}

impl Vault {
    /// Non-mutating deletion impact preview for a single conversation (FRAMEWORK_V2 §8).
    pub fn preview_delete_conversation(
        &self,
        conv_id: &str,
    ) -> Result<DeleteConversationPreview, CoreError> {
        let row = self
            .conn()
            .query_row(
                "SELECT c.id, c.scope, s.platform, COALESCE(us.local_title, c.title), c.native_id
                 FROM conversations c
                 JOIN account_scopes s ON s.id = c.scope
                 LEFT JOIN conversation_user_state us ON us.conv = c.id
                 WHERE c.id = ?1 AND us.deleted_at IS NULL",
                params![conv_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "preview_delete_conv"))?
            .ok_or(CoreError::NotFound("conversation"))?;

        let (cid, scope_id, platform, title, native_id) = row;
        let is_demo = self.is_demo_scope(&scope_id)?;

        let message_count: i64 = self
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE conv = ?1 AND structural = 0",
                params![&cid],
                |r| r.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "preview_del_msg_count"))?;
        let revision_count: i64 = self
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM message_revisions r
                 JOIN messages m ON m.id = r.msg
                 WHERE m.conv = ?1",
                params![&cid],
                |r| r.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "preview_del_rev_count"))?;
        let block_count: i64 = self
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM content_blocks cb
                 JOIN message_revisions r ON r.id = cb.rev
                 JOIN messages m ON m.id = r.msg
                 WHERE m.conv = ?1",
                params![&cid],
                |r| r.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "preview_del_block_count"))?;
        let missing_attachment_count: i64 = self
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM content_blocks cb
                 JOIN message_revisions r ON r.id = cb.rev AND r.state = 'current'
                 JOIN messages m ON m.id = r.msg
                 WHERE m.conv = ?1
                   AND cb.availability = 'missing'
                   AND cb.kind IN ('image_ref', 'file_ref')",
                params![&cid],
                |r| r.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "preview_del_missing_att"))?;

        let reliable_ids = self.collect_reliable_conv_ids(&cid, &platform, native_id.as_deref())?;
        let has_reliable_source_id = !reliable_ids.is_empty();
        let identity_key_available = self.identity_key_available();
        let can_block_reimport = has_reliable_source_id && identity_key_available;

        Ok(DeleteConversationPreview {
            conv_id: cid,
            scope_id,
            platform,
            title,
            is_demo,
            message_count: message_count as usize,
            revision_count: revision_count as usize,
            block_count: block_count as usize,
            missing_attachment_count: missing_attachment_count as usize,
            has_reliable_source_id,
            identity_key_available,
            can_block_reimport,
            reliable_id_count: reliable_ids.len(),
        })
    }

    fn collect_reliable_conv_ids(
        &self,
        conv_id: &str,
        platform: &str,
        native_id: Option<&str>,
    ) -> Result<Vec<(String, String)>, CoreError> {
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut out = Vec::new();
        if let Some(nid) = native_id.map(str::trim).filter(|s| !s.is_empty()) {
            let pair = (primary_conv_marker_namespace(platform), nid.to_string());
            if seen.insert(pair.clone()) {
                out.push(pair);
            }
        }
        let mut stmt = self
            .conn()
            .prepare(
                "SELECT namespace, source_id
                 FROM source_refs
                 WHERE conv = ?1 AND msg IS NULL AND identity_quality = 'native'",
            )
            .map_err(|e| CoreError::from_sqlite(&e, "prepare_reliable_conv_refs"))?;
        let rows = stmt
            .query_map(params![conv_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| CoreError::from_sqlite(&e, "query_reliable_conv_refs"))?;
        for row in rows {
            let (ns, sid) =
                row.map_err(|e| CoreError::from_sqlite(&e, "read_reliable_conv_ref"))?;
            let ns_t = ns.trim();
            let sid_t = sid.trim();
            if !ns_t.is_empty() && !sid_t.is_empty() {
                let pair = (ns_t.to_string(), sid_t.to_string());
                if seen.insert(pair.clone()) {
                    out.push(pair);
                }
            }
        }
        Ok(out)
    }

    /// Permanently deletes a single conversation, scrubs its FTS5 postings with `secure-delete`,
    /// removes traceable `import_items` rows, optionally writes keyed HMAC-SHA256 `deletion_markers`,
    /// and attempts `PRAGMA wal_checkpoint(TRUNCATE)` (FRAMEWORK_V2 §8).
    pub fn delete_conversation(
        &mut self,
        req: &DeleteConversationRequest,
    ) -> Result<DeleteConversationReport, CoreError> {
        let preview = self.preview_delete_conversation(&req.conv_id)?;
        let native_id: Option<String> = self
            .conn()
            .query_row(
                "SELECT native_id FROM conversations WHERE id = ?1",
                params![&req.conv_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "load_del_native_id"))?
            .flatten();
        let reliable_ids =
            self.collect_reliable_conv_ids(&req.conv_id, &preview.platform, native_id.as_deref())?;

        let mut warning_codes = Vec::new();
        let mut marker_tags: Vec<(Vec<u8>, u32)> = Vec::new();

        if req.block_reimport {
            if reliable_ids.is_empty() {
                // Never hash short text globally; delete cleanly and report limitation honestly.
                warning_codes.push("no_reliable_source_id_cannot_block_reimport".to_string());
            } else {
                // Key unavailable MUST fail rather than silently generating a fake key or pretending!
                let (key_ver, secret) = self.identity_key_secret()?;
                let vid = self.vault_id().to_string();
                for (ns, sid) in &reliable_ids {
                    let tag = compute_deletion_marker_tag(secret, &vid, &preview.scope_id, ns, sid);
                    marker_tags.push((tag, key_ver));
                }
            }
        }

        let now = Utc::now().timestamp_millis();
        let tx = self
            .conn_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::from_sqlite(&e, "begin_delete_conv_tx"))?;

        // 1. Reconstruct exact tokens and FTS5 secure-delete BEFORE deleting rows!
        search::delete_conversation_from_fts_tx(&tx, &req.conv_id)?;

        // 2. Scrub traceable import_items rows referencing this conversation.
        tx.execute(
            "DELETE FROM import_items WHERE conv = ?1",
            params![&req.conv_id],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "delete_conv_import_items"))?;

        // 3. Break deferred self/cycle FK links explicitly, then delete conversation (cascades
        //    to messages, revisions, content_blocks, source_refs, source_provenance,
        //    conversation_user_state, search_docs with PRAGMA secure_delete=ON).
        tx.execute(
            "UPDATE conversations SET active_node = NULL WHERE id = ?1",
            params![&req.conv_id],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "clear_conv_active_node"))?;
        tx.execute(
            "UPDATE messages SET parent_id = NULL WHERE conv = ?1",
            params![&req.conv_id],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "clear_msg_parent_links"))?;
        let deleted = tx
            .execute(
                "DELETE FROM conversations WHERE id = ?1",
                params![&req.conv_id],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "delete_conversation_row"))?;
        if deleted == 0 {
            return Err(CoreError::NotFound("conversation"));
        }

        // 4. Write keyed HMAC deletion markers for all reliable IDs & aliases.
        let mut markers_written = 0usize;
        for (tag, key_ver) in &marker_tags {
            tx.execute(
                "INSERT OR REPLACE INTO deletion_markers(scope, tag, key_version, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![&preview.scope_id, tag, key_ver, now],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "insert_deletion_marker"))?;
            markers_written += 1;
        }

        // 5. Record deletion event timestamp so whole-package fast-skip never bypasses deletion state.
        tx.execute(
            "INSERT INTO vault_meta(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![LAST_DELETION_EVENT_META_KEY, now.to_string()],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "record_last_deletion_event"))?;

        search::touch_index_metadata_tx(&tx)?;
        tx.commit()
            .map_err(|e| CoreError::from_sqlite(&e, "commit_delete_conv_tx"))?;

        // 6. Attempt WAL TRUNCATE checkpoint and check busy status (FRAMEWORK_V2 §8).
        let (wal_truncated, wal_cleanup_pending) =
            match self
                .conn()
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                }) {
                Ok((busy, _log, _checkpointed)) => (busy == 0, busy != 0),
                Err(_) => (false, true),
            };

        Ok(DeleteConversationReport {
            conv_id: preview.conv_id,
            scope_id: preview.scope_id,
            deleted_messages: preview.message_count,
            deleted_revisions: preview.revision_count,
            markers_written,
            reimport_blocked: markers_written > 0,
            wal_truncated,
            wal_cleanup_pending,
            warning_codes,
        })
    }

    /// Lists per-scope counts of active keyed deletion markers so users can inspect or clear them.
    pub fn list_deletion_marker_summary(
        &self,
    ) -> Result<Vec<ScopeDeletionMarkerSummary>, CoreError> {
        let mut stmt = self
            .conn()
            .prepare(
                "SELECT s.id, s.platform, s.display_name, COUNT(dm.tag)
                 FROM account_scopes s
                 LEFT JOIN deletion_markers dm ON dm.scope = s.id
                 GROUP BY s.id, s.platform, s.display_name
                 ORDER BY s.created_at ASC, s.id ASC",
            )
            .map_err(|e| CoreError::from_sqlite(&e, "prepare_list_deletion_markers"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ScopeDeletionMarkerSummary {
                    scope_id: r.get(0)?,
                    platform: r.get(1)?,
                    display_name: r.get(2)?,
                    marker_count: r.get::<_, i64>(3)? as usize,
                })
            })
            .map_err(|e| CoreError::from_sqlite(&e, "query_list_deletion_markers"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::from_sqlite(&e, "collect_list_deletion_markers"))
    }

    /// Clears re-import deletion markers for `scope_id` (for a demo scope, also that
    /// platform's retired demo markers only) so the user can explicitly allow
    /// re-importing previously deleted conversations (FRAMEWORK_V2 §8).
    pub fn clear_deletion_markers(&mut self, scope_id: &str) -> Result<usize, CoreError> {
        let exists: Option<String> = self
            .conn()
            .query_row(
                "SELECT id FROM account_scopes WHERE id = ?1",
                params![scope_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "check_scope_for_clear_markers"))?;
        if exists.is_none() {
            return Err(CoreError::NotFound("account_scope"));
        }

        let now = Utc::now().timestamp_millis();
        let tx = self
            .conn_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::from_sqlite(&e, "begin_clear_markers_tx"))?;
        let mut removed = tx
            .execute(
                "DELETE FROM deletion_markers WHERE scope = ?1",
                params![scope_id],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "delete_scope_markers"))?;
        // Clearing one demo scope drops only that platform's retired demo
        // markers (subset), never other platforms' or legacy entries, so
        // the user can deliberately bring that platform's demo
        // conversations back without unblocking the rest. The returned
        // count is exactly the markers removed here plus above.
        if crate::search::load_demo_scope_ids(&tx)?.contains(scope_id) {
            let platform: Option<String> = tx
                .query_row(
                    "SELECT platform FROM account_scopes WHERE id = ?1",
                    params![scope_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| CoreError::from_sqlite(&e, "read_scope_platform_for_clear"))?;
            if let Some(platform) = platform {
                let retired = crate::search::load_demo_retired_markers(&tx)?;
                let mut kept = Vec::new();
                for (scope, pf, tags) in retired {
                    if pf.as_deref() == Some(platform.as_str()) {
                        removed += tags.len();
                    } else {
                        kept.push((scope, pf, tags));
                    }
                }
                crate::search::save_demo_retired_markers_tx(&tx, &kept)?;
            }
        }
        // Advance last_deletion_event_at so prior import_runs do NOT fast-skip when user re-imports!
        tx.execute(
            "INSERT INTO vault_meta(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![LAST_DELETION_EVENT_META_KEY, now.to_string()],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "update_del_event_on_clear_markers"))?;
        tx.commit()
            .map_err(|e| CoreError::from_sqlite(&e, "commit_clear_markers_tx"))?;
        Ok(removed)
    }

    /// Creates a consistent, verified, plaintext manual backup ZIP (`VACUUM INTO` + `manifest.json`)
    /// without including the external vault identity key and without overwriting existing files (FRAMEWORK_V2 §8).
    pub fn create_backup(
        &mut self,
        dest_path: impl AsRef<Path>,
    ) -> Result<BackupReport, CoreError> {
        self.create_backup_with_prefix(dest_path.as_ref(), "chatquarry-backup")
    }

    fn create_backup_with_prefix(
        &mut self,
        dest_path: &Path,
        prefix: &str,
    ) -> Result<BackupReport, CoreError> {
        // B4-02: Refuse writing backups inside the active vault directory or its key directory
        // BEFORE creating any temporary/part file or running VACUUM INTO!
        self.reject_if_inside_vault_or_key_dir(
            dest_path,
            "backup destination cannot be inside the active vault directory",
        )?;
        let (file_name, final_path) = resolve_backup_dest_path(dest_path, prefix)?;
        let parent_dir = final_path
            .parent()
            .ok_or(CoreError::InvalidInput("invalid backup parent directory"))?;
        self.reject_if_inside_vault_or_key_dir(
            parent_dir,
            "backup destination cannot be inside the active vault directory",
        )?;

        // 1. Produce a transactionally consistent single-file SQLite snapshot via `VACUUM INTO`.
        let staging = PrivateStagingDir::create("cq-backup-stage")?;
        let snap_path = staging.path().join(DB_FILENAME);
        let snap_str = snap_path
            .to_str()
            .ok_or(CoreError::InvalidInput("staging path is not valid unicode"))?;

        self.conn()
            .execute("VACUUM INTO ?1", params![snap_str])
            .map_err(|e| CoreError::from_sqlite(&e, "vacuum_into_backup_snapshot"))?;
        set_private_file_perms(&snap_path)?;

        // 2. Independently verify the fresh snapshot READ-ONLY (integrity, FK, schema, counts).
        let (db_size_bytes, db_sha256) = sha256_file(&snap_path)?;
        let counts = {
            let ro_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let ro_conn = Connection::open_with_flags(&snap_path, ro_flags)
                .map_err(|e| CoreError::from_sqlite(&e, "open_backup_snapshot_ro"))?;
            let snap_vid = Self::inspect_verified_v1_schema(&ro_conn)?;
            if snap_vid != self.vault_id() {
                return Err(CoreError::SchemaIntegrityMismatch(
                    "backup snapshot vault_id mismatch",
                ));
            }
            verify_sqlite_integrity_and_graph(&ro_conn, false)?;
            collect_vault_counts(&ro_conn)?
        };

        let manifest = BackupManifest {
            format: BACKUP_FORMAT_V1.to_string(),
            created_at_ms: Utc::now().timestamp_millis(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            schema_version: CURRENT_SCHEMA_VERSION,
            min_compatible_schema: MIN_COMPATIBLE_SCHEMA_VERSION,
            vault_id: self.vault_id().to_string(),
            plaintext_backup: true,
            includes_identity_key: false,
            plaintext_warning_zh: PLAINTEXT_BACKUP_WARNING_ZH.to_string(),
            plaintext_warning_en: PLAINTEXT_BACKUP_WARNING_EN.to_string(),
            counts,
            db_file: DB_FILENAME.to_string(),
            db_size_bytes,
            db_sha256,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|_| CoreError::InvalidInput("cannot serialize backup manifest"))?;

        // 3. Package manifest.json + archive.sqlite3 into a temporary .part ZIP on the same volume,
        //    then atomically link into the final non-existing destination (zero overwrites, zero partials!).
        let tmp_zip_path = parent_dir.join(format!(".cq-backup-{}.zip.part", uuid::Uuid::new_v4()));
        reject_if_symlink(&tmp_zip_path)?;

        let pack_res: Result<(), CoreError> = (|| {
            let out_file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_zip_path)
                .map_err(|e| CoreError::from_io(&e, "create_tmp_backup_zip"))?;
            let mut zip = ZipWriter::new(out_file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

            zip.start_file("manifest.json", opts)
                .map_err(|_| CoreError::BackupCorrupt("failed writing backup manifest entry"))?;
            zip.write_all(&manifest_bytes)
                .map_err(|e| CoreError::from_io(&e, "write_backup_manifest_zip"))?;

            zip.start_file(DB_FILENAME, opts)
                .map_err(|_| CoreError::BackupCorrupt("failed writing backup db entry"))?;
            let mut db_reader =
                File::open(&snap_path).map_err(|e| CoreError::from_io(&e, "read_backup_snap"))?;
            std::io::copy(&mut db_reader, &mut zip)
                .map_err(|e| CoreError::from_io(&e, "copy_backup_snap_to_zip"))?;

            let finished = zip
                .finish()
                .map_err(|_| CoreError::BackupCorrupt("failed finalizing backup zip"))?;
            finished
                .sync_all()
                .map_err(|e| CoreError::from_io(&e, "sync_tmp_backup_zip"))?;
            Ok(())
        })();

        if let Err(err) = pack_res {
            let _ = fs::remove_file(&tmp_zip_path);
            return Err(err);
        }
        set_private_file_perms(&tmp_zip_path)?;

        // Non-overwriting placement onto final_path (`hard_link` fails atomically if target appeared).
        reject_if_symlink(&final_path)?;
        match fs::hard_link(&tmp_zip_path, &final_path) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp_zip_path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&tmp_zip_path);
                return Err(CoreError::FileAlreadyExists);
            }
            Err(_) => {
                // Fallback on filesystems without hard_link support (e.g. FAT/exFAT): re-check non-exists.
                if final_path.exists() {
                    let _ = fs::remove_file(&tmp_zip_path);
                    return Err(CoreError::FileAlreadyExists);
                }
                if let Err(ren_err) = fs::rename(&tmp_zip_path, &final_path) {
                    let _ = fs::remove_file(&tmp_zip_path);
                    return Err(CoreError::from_io(&ren_err, "rename_backup_zip"));
                }
            }
        }
        set_private_file_perms(&final_path)?;

        let (package_size_bytes, package_sha256) = sha256_file(&final_path)?;

        Ok(BackupReport {
            backup_path: final_path.display().to_string(),
            file_name,
            package_size_bytes,
            package_sha256,
            manifest,
        })
    }

    /// Verifies a backup package strictly in an isolated temporary directory without modifying the
    /// active vault, surfacing counts, identity-key status, and potential deletion resurrection warnings.
    pub fn preview_restore_backup(
        &self,
        backup_path: impl AsRef<Path>,
    ) -> Result<RestorePreview, CoreError> {
        let verified = extract_and_verify_backup_zip(backup_path.as_ref())?;
        let current_counts = collect_vault_counts(self.conn())?;
        let same_vault_id = verified.manifest.vault_id == self.vault_id();

        let last_del_ms: Option<i64> = self
            .conn()
            .query_row(
                "SELECT value FROM vault_meta WHERE key = ?1",
                params![LAST_DELETION_EVENT_META_KEY],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "read_last_del_event_restore_preview"))?
            .and_then(|s| s.parse::<i64>().ok());

        let may_resurrect_deleted_conversations = current_counts.deletion_markers > 0
            || last_del_ms.is_some_and(|t| t > verified.manifest.created_at_ms);

        let (preserved_scopes_to_carry_over, unpreservable_deletion_markers_count) =
            if same_vault_id && current_counts.deletion_markers > 0 {
                let ro_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
                let staged_ro = Connection::open_with_flags(&verified.db_path, ro_flags)
                    .map_err(|e| CoreError::from_sqlite(&e, "open_staged_for_marker_plan"))?;
                let plan = plan_marker_carryover(self.conn(), &staged_ro)?;
                (plan.scopes_to_insert.len(), plan.unpreservable_marker_count)
            } else {
                (0, 0)
            };

        let identity_key_warning = !same_vault_id || !self.identity_key_available();

        Ok(RestorePreview {
            backup_sha256: verified.backup_sha256,
            manifest: verified.manifest,
            current_counts: current_counts.clone(),
            same_vault_id,
            current_deletion_markers_count: current_counts.deletion_markers,
            preserved_scopes_to_carry_over,
            unpreservable_deletion_markers_count,
            identity_key_warning,
            may_resurrect_deleted_conversations,
            fts_rebuild_will_run: verified.fts_rebuild_needed,
            plaintext_backup_warning_zh: PLAINTEXT_BACKUP_WARNING_ZH.to_string(),
            plaintext_backup_warning_en: PLAINTEXT_BACKUP_WARNING_EN.to_string(),
        })
    }

    /// Restores the vault from a verified backup package in place while holding `VaultLock`:
    /// 1. Validates backup SHA-256, ZIP safety, schema v1, integrity, FKs, graph, and counts in isolation.
    /// 2. Computes same-vault deletion marker preservation plan BEFORE mutating anything (B4-03).
    /// 3. Automatically creates a consistent pre-restore backup of the current live vault outside `vault_dir` (B4-02).
    /// 4. Applies preserved scopes/markers and repairs FTS5 inside staging.
    /// 5. Verifies WAL TRUNCATE checkpoint, swaps atomically on the same volume, verifies reopen,
    ///    and rolls back cleanly without losing committed data on any error (FRAMEWORK_V2 §8, B4-01).
    pub fn restore_from_backup(
        &mut self,
        backup_path: impl AsRef<Path>,
        opts: &RestoreOptions,
    ) -> Result<RestoreReport, CoreError> {
        let backup_path = backup_path.as_ref();
        let verified = extract_and_verify_backup_zip(backup_path)?;

        if let Some(ref expected) = opts.expected_backup_sha256 {
            let exp_clean = expected.trim().to_ascii_lowercase();
            if exp_clean.len() != verified.backup_sha256.len()
                || !ct_eq(verified.backup_sha256.as_bytes(), exp_clean.as_bytes())
            {
                return Err(CoreError::SourceFileChanged);
            }
        }

        // B4-02: Validate custom pre-restore backup dir BEFORE touching anything!
        let pre_backup_dir = match opts.pre_restore_backup_dir {
            Some(ref d) => {
                self.reject_if_inside_vault_or_key_dir(
                    d,
                    "pre-restore backup directory cannot be inside the active vault directory",
                )?;
                d.clone()
            }
            None => default_pre_restore_backup_dir(self.vault_dir())?,
        };

        let same_vault_id = verified.manifest.vault_id == self.vault_id();

        // B4-03: Plan exact same-vault deletion marker carry-over BEFORE creating pre-backup or swapping.
        // If default preserve mode is active and any marker cannot be safely preserved, fail closed!
        let carryover_plan = if same_vault_id && opts.preserve_current_deletion_markers {
            let ro_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let staged_ro = Connection::open_with_flags(&verified.db_path, ro_flags)
                .map_err(|e| CoreError::from_sqlite(&e, "open_staged_plan_ro"))?;
            let plan = plan_marker_carryover(self.conn(), &staged_ro)?;
            if plan.unpreservable_marker_count > 0 {
                return Err(CoreError::AccountScopeConflict);
            }
            plan
        } else {
            MarkerCarryoverPlan::default()
        };

        // Mandatory pre-restore backup of current live vault BEFORE modifying anything!
        let pre_backup = self.create_backup_with_prefix(&pre_backup_dir, "pre-restore")?;

        // Prepare restored DB completely inside the isolated staging directory BEFORE touching live vault.
        let mut preserved_count = 0usize;
        let mut fts_rebuilt = false;
        {
            let rw_flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let mut stage_conn = Connection::open_with_flags(&verified.db_path, rw_flags)
                .map_err(|e| CoreError::from_sqlite(&e, "open_staged_restore_rw"))?;
            stage_conn
                .execute_batch(
                    "PRAGMA foreign_keys = ON;
                     PRAGMA secure_delete = ON;
                     PRAGMA busy_timeout = 5000;",
                )
                .map_err(|e| CoreError::from_sqlite(&e, "configure_staged_restore"))?;

            if !carryover_plan.preservable_markers.is_empty() {
                let tx = stage_conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|e| CoreError::from_sqlite(&e, "begin_merge_markers_tx"))?;

                // Carry over post-backup account_scopes required to preserve their deletion markers (B4-03).
                for sc in &carryover_plan.scopes_to_insert {
                    tx.execute(
                        "INSERT INTO account_scopes(
                            id, platform, display_name, account_tag, created_at, updated_at
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            &sc.id,
                            &sc.platform,
                            &sc.display_name,
                            sc.account_tag.as_deref(),
                            sc.created_at,
                            sc.updated_at
                        ],
                    )
                    .map_err(|e| CoreError::from_sqlite(&e, "carry_over_marker_scope"))?;
                }

                let mut max_created_at: i64 = 0;
                for (scope_id, tag, key_ver, created_at) in &carryover_plan.preservable_markers {
                    tx.execute(
                        "INSERT OR IGNORE INTO deletion_markers(scope, tag, key_version, created_at)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![scope_id, tag, key_ver, created_at],
                    )
                    .map_err(|e| CoreError::from_sqlite(&e, "merge_staged_del_marker"))?;
                    preserved_count += 1;
                    max_created_at = max_created_at.max(*created_at);
                }

                if preserved_count > 0 {
                    let existing_event: i64 = tx
                        .query_row(
                            "SELECT value FROM vault_meta WHERE key = ?1",
                            params![LAST_DELETION_EVENT_META_KEY],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()
                        .map_err(|e| CoreError::from_sqlite(&e, "read_staged_del_event"))?
                        .and_then(|s| s.parse::<i64>().ok())
                        .unwrap_or(0);
                    let new_event = existing_event
                        .max(max_created_at)
                        .max(Utc::now().timestamp_millis());
                    tx.execute(
                        "INSERT INTO vault_meta(key, value) VALUES(?1, ?2)
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        params![LAST_DELETION_EVENT_META_KEY, new_event.to_string()],
                    )
                    .map_err(|e| CoreError::from_sqlite(&e, "update_staged_del_event"))?;
                }
                tx.commit()
                    .map_err(|e| CoreError::from_sqlite(&e, "commit_merge_markers_tx"))?;
            }

            // Verify FTS5 integrity inside staging; rebuild cleanly if drifted or corrupted!
            let fts_ok = !verified.fts_rebuild_needed
                && stage_conn
                    .execute(
                        "INSERT INTO search_fts(search_fts) VALUES('integrity-check')",
                        [],
                    )
                    .is_ok();
            if !fts_ok {
                search::rebuild_search_index_on_conn(&mut stage_conn)?;
                fts_rebuilt = true;
            }

            // Re-verify integrity & FKs strictly after any marker merge / FTS rebuild, and fold WAL cleanly.
            verify_sqlite_integrity_and_graph(&stage_conn, false)?;
            let _ = stage_conn.execute_batch(
                "PRAGMA wal_checkpoint(TRUNCATE);
                 PRAGMA journal_mode = DELETE;",
            );
        }

        // Atomic same-volume swap while holding VaultLock; verifies WAL checkpoint first and
        // rolls back cleanly to the untouched live DB on any failure (B4-01).
        self.swap_database_file_locked(
            &verified.db_path,
            opts.fail_checkpoint_for_test,
            opts.crash_between_renames_for_test,
            opts.fail_swap_for_test,
        )?;

        let final_counts = collect_vault_counts(self.conn())?;
        let identity_key_available = self.identity_key_available();

        Ok(RestoreReport {
            restored_vault_id: self.vault_id().to_string(),
            pre_restore_backup_path: pre_backup.backup_path,
            counts: final_counts,
            preserved_deletion_markers: preserved_count,
            fts_rebuilt,
            identity_key_available,
        })
    }
}
