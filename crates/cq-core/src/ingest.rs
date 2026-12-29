//! Transactional, safety-bounded streaming ingestion pipeline over `Vault` (FRAMEWORK_V2 §5).
//!
//! Enforces:
//! - Source file snapshot stability & symlink rejection
//! - Two-pass streaming preflight + bounded-batch commit (never holds whole archive in RAM, B2-06)
//! - Keyed domain-separated HMAC-SHA256 account tags & legacy tag protection (B2-07)
//! - Whole-package safe fast-skip and item-level idempotency
//! - Iterative DFS cycle detection over incoming and combined DB ∪ incoming graphs (B2-06)
//! - Atomic per-batch commits with structured `PartialImportFailure` reporting (B2-05)
//! - Sibling branch preservation, same-content timestamp advancement (B2-03),
//!   strictly-newer-only title/active_node switching (B2-04), old-package protection,
//!   and deduplicated conflict recording without touching `conversation_user_state`

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use chrono::Utc;
use cq_protocol::WebCaptureReport;
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::adapters::{
    self, CanonicalBlock, CanonicalConversation, CanonicalMessage, SourceHeader,
};
use crate::backup::{
    compute_deletion_marker_tag, primary_conv_marker_namespace, LAST_DELETION_EVENT_META_KEY,
};
use crate::domain::{
    Completeness, CoreError, FileImportOptions, IdentityQuality, ImportPreview, ImportReport,
    ImportRunStatus, IngestLimits, ManualPasteRequest, TimePrecision,
};
use crate::search;
use crate::storage::{ct_eq, hmac_sha256, Vault};

const KEYED_TAG_MAGIC: &[u8; 4] = b"CQK1";
const KEYED_TAG_LEN: usize = 36;
const MAX_WARNING_CODES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileSnapshot {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    len: u64,
    modified: Option<std::time::SystemTime>,
    sha256: Vec<u8>,
}

impl FileSnapshot {
    fn capture(path: &Path) -> Result<Self, CoreError> {
        let meta =
            fs::symlink_metadata(path).map_err(|e| CoreError::from_io(&e, "stat_import_file"))?;
        if meta.file_type().is_symlink() {
            return Err(CoreError::SymlinkRejected);
        }
        if !meta.file_type().is_file() {
            return Err(CoreError::InvalidInput("import path is not a regular file"));
        }

        let mut file = File::open(path).map_err(|e| CoreError::from_io(&e, "hash_import_file"))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 16 * 1024];
        let mut total: u64 = 0;
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| CoreError::from_io(&e, "read_import_hash"))?;
            if n == 0 {
                break;
            }
            total = total
                .checked_add(n as u64)
                .ok_or(CoreError::SecurityLimitExceeded(
                    "source file size overflow",
                ))?;
            hasher.update(&buf[..n]);
        }

        let post_meta =
            fs::symlink_metadata(path).map_err(|e| CoreError::from_io(&e, "restat_import_file"))?;
        if post_meta.len() != meta.len() || post_meta.len() != total {
            return Err(CoreError::SourceFileChanged);
        }
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            if post_meta.dev() != meta.dev() || post_meta.ino() != meta.ino() {
                return Err(CoreError::SourceFileChanged);
            }
            (meta.dev(), meta.ino())
        };

        Ok(Self {
            #[cfg(unix)]
            dev,
            #[cfg(unix)]
            ino,
            len: meta.len(),
            modified: meta.modified().ok(),
            sha256: hasher.finalize().to_vec(),
        })
    }

    fn verify_unchanged(&self, path: &Path) -> Result<(), CoreError> {
        let meta =
            fs::symlink_metadata(path).map_err(|e| CoreError::from_io(&e, "verify_import_file"))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(CoreError::SourceFileChanged);
        }
        if meta.len() != self.len || meta.modified().ok() != self.modified {
            return Err(CoreError::SourceFileChanged);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.dev() != self.dev || meta.ino() != self.ino {
                return Err(CoreError::SourceFileChanged);
            }
        }
        Ok(())
    }

    /// Strict content-level stability check catching equal-length same-mtime overwrites (B3-02).
    fn verify_unchanged_with_hash(&self, path: &Path) -> Result<(), CoreError> {
        self.verify_unchanged(path)?;
        let fresh = Self::capture(path)?;
        if !ct_eq(&fresh.sha256, &self.sha256) {
            return Err(CoreError::SourceFileChanged);
        }
        Ok(())
    }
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

fn verify_expected_source_sha256(
    actual_sha256: &[u8],
    expected_hex: Option<&str>,
) -> Result<(), CoreError> {
    let Some(expected) = expected_hex else {
        return Ok(());
    };
    let expected_clean = expected.trim().to_ascii_lowercase();
    let actual_hex = hex_encode_lower(actual_sha256);
    if expected_clean.len() != actual_hex.len()
        || !ct_eq(actual_hex.as_bytes(), expected_clean.as_bytes())
    {
        return Err(CoreError::SourceFileChanged);
    }
    Ok(())
}

struct ScopeRow {
    id: String,
    platform: String,
    account_tag: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AccountTagAction {
    None,
    BindNew(Vec<u8>),
    UpgradeLegacy(Vec<u8>),
}

struct ActiveDeletionGuard {
    vault_id: String,
    /// Retired demo markers: (original demo scope id, tags). Only populated
    /// when importing into a demo scope, so personal scopes stay isolated.
    retired_demo: search::RetiredDemoMarkers,
    secret: [u8; 32],
    tags: HashSet<Vec<u8>>,
}

impl Drop for ActiveDeletionGuard {
    fn drop(&mut self) {
        for b in self.secret.iter_mut() {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}

impl ActiveDeletionGuard {
    fn blocks_conversation(
        &self,
        scope_id: &str,
        platform: &str,
        conv: &CanonicalConversation,
    ) -> bool {
        // Current scope markers plus retired demo markers (keyed by their
        // original scope id, which is part of the HMAC).
        let variants = std::iter::once((scope_id, &self.tags))
            .chain(self.retired_demo.iter().map(|(s, _, t)| (s.as_str(), t)));
        for (variant_scope, tags) in variants {
            if let Some(nid) = conv
                .native_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let primary_ns = primary_conv_marker_namespace(platform);
                let tag = compute_deletion_marker_tag(
                    &self.secret,
                    &self.vault_id,
                    variant_scope,
                    &primary_ns,
                    nid,
                );
                if tags.contains(&tag) {
                    return true;
                }
            }
            for (ns, sid, iq) in &conv.source_refs {
                if *iq != IdentityQuality::Native {
                    continue;
                }
                let ns_t = ns.trim();
                let sid_t = sid.trim();
                if ns_t.is_empty() || sid_t.is_empty() {
                    continue;
                }
                let tag = compute_deletion_marker_tag(
                    &self.secret,
                    &self.vault_id,
                    variant_scope,
                    ns_t,
                    sid_t,
                );
                if tags.contains(&tag) {
                    return true;
                }
            }
        }
        false
    }
}

fn load_scope_deletion_tags(
    conn: &rusqlite::Connection,
    scope_id: &str,
) -> Result<HashSet<Vec<u8>>, CoreError> {
    let mut stmt = conn
        .prepare("SELECT tag FROM deletion_markers WHERE scope = ?1")
        .map_err(|e| CoreError::from_sqlite(&e, "prepare_load_scope_deletion_tags"))?;
    let rows = stmt
        .query_map(params![scope_id], |r| r.get::<_, Vec<u8>>(0))
        .map_err(|e| CoreError::from_sqlite(&e, "query_load_scope_deletion_tags"))?;
    let mut out = HashSet::new();
    for row in rows {
        out.insert(row.map_err(|e| CoreError::from_sqlite(&e, "read_scope_deletion_tag"))?);
    }
    Ok(out)
}

#[derive(Default)]
struct BatchCounters {
    inserted_conversations: usize,
    updated_conversations: usize,
    skipped_conversations: usize,
    blocked_by_deletion_marker: usize,
    inserted_messages: usize,
    updated_messages: usize,
    conflict_revisions: usize,
    skipped_messages: usize,
}

enum Pass2Abort {
    Interrupted,
    Failed {
        failed_conv_idx: usize,
        err: CoreError,
    },
}

fn now_utc_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn append_len_framed(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

/// Computes a versioned, domain-separated HMAC-SHA256 account tag keyed by the vault's
/// external secret key (FRAMEWORK_V2 §5.1, B2-07). Never stores emails or raw account IDs.
pub fn compute_account_tag(
    secret: &[u8; 32],
    vault_id: &str,
    platform: &str,
    raw_account_id: &str,
) -> Vec<u8> {
    let mut msg = Vec::with_capacity(64 + vault_id.len() + platform.len() + raw_account_id.len());
    append_len_framed(&mut msg, "cq-acct-hmac-v1");
    append_len_framed(&mut msg, vault_id);
    append_len_framed(&mut msg, platform);
    append_len_framed(&mut msg, raw_account_id);
    let mac = hmac_sha256(secret, &msg);

    let mut out = Vec::with_capacity(KEYED_TAG_LEN);
    out.extend_from_slice(KEYED_TAG_MAGIC);
    out.extend_from_slice(&mac);
    out
}

/// Computes the legacy unkeyed SHA-256 tag format strictly for recognizing pre-B2-07 tags
/// so the engine can require explicit user reconfirmation rather than silently rebinding.
pub fn compute_legacy_unkeyed_account_tag(
    vault_id: &str,
    platform: &str,
    raw_account_id: &str,
) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(b"cq-acct-v1\0");
    hasher.update(vault_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(platform.as_bytes());
    hasher.update(b"\0");
    hasher.update(raw_account_id.as_bytes());
    hasher.finalize().to_vec()
}

fn is_keyed_account_tag(tag: &[u8]) -> bool {
    tag.len() == KEYED_TAG_LEN && &tag[..4] == KEYED_TAG_MAGIC
}

/// Computes canonical SHA-256 content hash over blocks (NFC + unified `\n`, preserving code spaces).
pub fn compute_blocks_hash(blocks: &[CanonicalBlock]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(b"cq-rev-v1\0");
    hasher.update((blocks.len() as u64).to_le_bytes());
    for block in blocks {
        hash_len_str(&mut hasher, &block.kind);
        hash_len_str(&mut hasher, block.language.as_deref().unwrap_or(""));
        hash_len_str(&mut hasher, block.visibility.as_str());
        hash_len_str(&mut hasher, block.availability.as_str());
        if let Some(ref body) = block.body {
            let normalized = normalize_text_for_hash(body);
            hash_len_str(&mut hasher, &normalized);
        } else {
            hasher.update(b"\x00");
        }
    }
    hasher.finalize().to_vec()
}

fn hash_len_str(hasher: &mut Sha256, s: &str) {
    hasher.update((s.len() as u64).to_le_bytes());
    hasher.update(s.as_bytes());
}

fn normalize_text_for_hash(s: &str) -> String {
    let unified = s.replace("\r\n", "\n").replace('\r', "\n");
    unified.nfc().collect()
}

fn compute_options_tag(
    explicit_platform: Option<&str>,
    title_override: Option<&str>,
    is_demo: bool,
    confirm_legacy_tag_upgrade: bool,
) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(b"cq-opts-v2\0");
    hash_len_str(&mut hasher, explicit_platform.unwrap_or(""));
    hash_len_str(&mut hasher, title_override.unwrap_or(""));
    hasher.update([u8::from(is_demo), u8::from(confirm_legacy_tag_upgrade)]);
    hasher.finalize().to_vec()
}

fn push_warning(dest: &mut Vec<String>, code: &str) {
    if dest.len() < MAX_WARNING_CODES && !dest.iter().any(|w| w == code) {
        dest.push(code.to_string());
    }
}

fn merge_warnings(dest: &mut Vec<String>, src: &[String]) {
    for w in src {
        push_warning(dest, w);
    }
}

fn estimate_conv_payload_bytes(conv: &CanonicalConversation) -> usize {
    let mut total = conv.title.len();
    for msg in &conv.messages {
        for block in &msg.blocks {
            if let Some(ref body) = block.body {
                total = total.saturating_add(body.len());
            }
            total = total.saturating_add(block.metadata_json.len());
        }
    }
    total
}

fn load_scope(conn: &rusqlite::Connection, scope_id: &str) -> Result<ScopeRow, CoreError> {
    conn.query_row(
        "SELECT id, platform, account_tag FROM account_scopes WHERE id = ?1",
        params![scope_id],
        |row| {
            Ok(ScopeRow {
                id: row.get(0)?,
                platform: row.get(1)?,
                account_tag: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(|e| CoreError::from_sqlite(&e, "load_account_scope"))?
    .ok_or(CoreError::NotFound("account_scope"))
}

fn check_scope_compatibility(
    vault: &Vault,
    scope: &ScopeRow,
    header: &SourceHeader,
    confirm_legacy_tag_upgrade: bool,
    is_demo: bool,
) -> Result<AccountTagAction, CoreError> {
    // Isolate demo scopes from real user imports (CONFIRM_V01 §2 & §3).
    if !is_demo && vault.is_demo_scope(&scope.id)? {
        return Err(CoreError::DemoScopeViolation);
    }

    let is_manual_adapter = header.adapter_id == adapters::manual::ADAPTER_ID;
    if !is_manual_adapter && !scope.platform.eq_ignore_ascii_case(&header.platform) {
        return Err(CoreError::OwnershipViolation(
            "account scope platform does not match import platform",
        ));
    }
    if is_manual_adapter
        && !scope.platform.eq_ignore_ascii_case("manual")
        && !scope.platform.eq_ignore_ascii_case(&header.platform)
    {
        return Err(CoreError::OwnershipViolation(
            "manual import platform does not match account scope platform",
        ));
    }

    let Some(ref raw_acct) = header.strong_account_id else {
        return Ok(AccountTagAction::None);
    };

    // B2-07: Strong account binding & verification strictly requires the vault's external secret key.
    let (_key_ver, secret) = vault.identity_key_secret()?;
    let keyed_tag = compute_account_tag(secret, vault.vault_id(), &header.platform, raw_acct);
    let legacy_tag =
        compute_legacy_unkeyed_account_tag(vault.vault_id(), &header.platform, raw_acct);

    if let Some(ref existing_tag) = scope.account_tag {
        if is_keyed_account_tag(existing_tag) {
            if ct_eq(existing_tag, &keyed_tag) {
                return Ok(AccountTagAction::None);
            }
            return Err(CoreError::AccountScopeConflict);
        }

        // Legacy unkeyed 32-byte tag detected: verify match, NEVER silently rebind!
        if !ct_eq(existing_tag, &legacy_tag) {
            return Err(CoreError::AccountScopeConflict);
        }
        if !confirm_legacy_tag_upgrade {
            return Err(CoreError::LegacyAccountTagReconfirmationRequired);
        }

        // Before upgrading this scope to the keyed HMAC tag, verify no OTHER scope owns it.
        let other_keyed_owner: Option<String> = vault
            .conn()
            .query_row(
                "SELECT id FROM account_scopes WHERE platform = ?1 AND account_tag = ?2 AND id <> ?3",
                params![&scope.platform, &keyed_tag, &scope.id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "check_keyed_tag_owner_upgrade"))?;
        if other_keyed_owner.is_some() {
            return Err(CoreError::AccountScopeConflict);
        }
        return Ok(AccountTagAction::UpgradeLegacy(keyed_tag));
    }

    // Unbound scope: ensure no OTHER scope for this platform already owns either keyed or legacy tag.
    let other_owner: Option<String> = vault
        .conn()
        .query_row(
            "SELECT id FROM account_scopes
             WHERE platform = ?1 AND id <> ?2 AND (account_tag = ?3 OR account_tag = ?4)",
            params![&scope.platform, &scope.id, &keyed_tag, &legacy_tag],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| CoreError::from_sqlite(&e, "check_account_tag_owner"))?;

    if other_owner.is_some() {
        return Err(CoreError::AccountScopeConflict);
    }

    Ok(AccountTagAction::BindNew(keyed_tag))
}

/// Validates a single incoming conversation's node keys, structural invariants, active_node,
/// and multi-node acyclicity using **iterative** 3-color DFS (O(1) call stack, B2-06),
/// returning node indices in topological parent-before-child order.
fn validate_and_sort_incoming_messages(
    conv: &CanonicalConversation,
) -> Result<Vec<usize>, CoreError> {
    let n = conv.messages.len();
    let mut key_to_idx: HashMap<&str, usize> = HashMap::with_capacity(n);
    let mut seen_native_ids: HashSet<&str> = HashSet::with_capacity(n);

    for (idx, msg) in conv.messages.iter().enumerate() {
        if msg.local_key.trim().is_empty() {
            return Err(CoreError::MalformedInput("empty message local_key"));
        }
        if key_to_idx.insert(msg.local_key.as_str(), idx).is_some() {
            return Err(CoreError::MalformedInput("duplicate message node key"));
        }
        if let Some(ref nid) = msg.native_id {
            if !seen_native_ids.insert(nid.as_str()) {
                return Err(CoreError::MalformedInput("duplicate message native_id"));
            }
        }
        if msg.structural && !msg.blocks.is_empty() {
            return Err(CoreError::MalformedInput(
                "structural placeholder node must not carry content blocks",
            ));
        }
        if !msg.structural && msg.blocks.is_empty() {
            return Err(CoreError::MalformedInput(
                "non-structural message must carry at least one block",
            ));
        }
    }

    if let Some(ref active_key) = conv.active_node_key {
        if !key_to_idx.contains_key(active_key.as_str()) {
            return Err(CoreError::OwnershipViolation(
                "active_node references unknown node outside conversation",
            ));
        }
    }

    // Build parent index vector and verify no self-loops or dangling references.
    let mut parent_of: Vec<Option<usize>> = vec![None; n];
    for (idx, msg) in conv.messages.iter().enumerate() {
        if let Some(ref pk) = msg.parent_key {
            let Some(&p_idx) = key_to_idx.get(pk.as_str()) else {
                return Err(CoreError::MalformedInput(
                    "message parent_key references missing node",
                ));
            };
            if p_idx == idx {
                return Err(CoreError::CycleDetected);
            }
            parent_of[idx] = Some(p_idx);
        }
    }

    // Iterative 3-color DFS cycle detection + topological parent-before-child ordering.
    // 0 = unvisited, 1 = visiting (on explicit stack), 2 = visited.
    let mut color = vec![0u8; n];
    let mut order = Vec::with_capacity(n);
    let mut stack: Vec<(usize, bool)> = Vec::new();

    for start in 0..n {
        if color[start] != 0 {
            continue;
        }
        stack.push((start, false));
        while let Some((u, post)) = stack.pop() {
            if post {
                color[u] = 2;
                order.push(u);
                continue;
            }
            if color[u] == 2 {
                continue;
            }
            if color[u] == 1 {
                return Err(CoreError::CycleDetected);
            }
            color[u] = 1;
            stack.push((u, true));
            if let Some(p) = parent_of[u] {
                match color[p] {
                    1 => return Err(CoreError::CycleDetected),
                    0 => stack.push((p, false)),
                    _ => {}
                }
            }
        }
    }

    Ok(order)
}

/// Validates combined DB ∪ incoming parent links inside an existing conversation have no cycles
/// using **iterative** 3-color DFS (O(1) call stack, B2-06).
fn verify_combined_graph_acyclic(
    tx: &Transaction<'_>,
    conv_id: &str,
    incoming_edges: &[(String, Option<String>)],
) -> Result<(), CoreError> {
    let mut parents_of: HashMap<String, Vec<String>> = HashMap::new();
    {
        let mut stmt = tx
            .prepare("SELECT id, parent_id FROM messages WHERE conv = ?1")
            .map_err(|e| CoreError::from_sqlite(&e, "load_existing_graph"))?;
        let rows = stmt
            .query_map(params![conv_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(|e| CoreError::from_sqlite(&e, "query_existing_graph"))?;
        for r in rows {
            let (id, pid) = r.map_err(|e| CoreError::from_sqlite(&e, "read_graph_row"))?;
            let entry = parents_of.entry(id).or_default();
            if let Some(p) = pid {
                if !entry.contains(&p) {
                    entry.push(p);
                }
            }
        }
    }

    for (id, pid) in incoming_edges {
        if let Some(ref p) = pid {
            if p == id {
                return Err(CoreError::CycleDetected);
            }
        }
        let entry = parents_of.entry(id.clone()).or_default();
        if let Some(p) = pid {
            if !entry.contains(p) {
                entry.push(p.clone());
            }
        }
    }

    // Iterative 3-color DFS over the union directed graph: 0 = unvisited, 1 = visiting, 2 = visited.
    let mut color: HashMap<&str, u8> = HashMap::with_capacity(parents_of.len());
    let mut stack: Vec<(&str, usize)> = Vec::new();

    for key in parents_of.keys() {
        if color.get(key.as_str()).copied().unwrap_or(0) != 0 {
            continue;
        }
        color.insert(key.as_str(), 1);
        stack.push((key.as_str(), 0));

        while let Some((node, next_idx)) = stack.last_mut() {
            let Some(parents) = parents_of.get(*node) else {
                return Err(CoreError::OwnershipViolation(
                    "node does not belong to conversation",
                ));
            };
            if *next_idx < parents.len() {
                let p = parents[*next_idx].as_str();
                *next_idx += 1;
                if !parents_of.contains_key(p) {
                    return Err(CoreError::OwnershipViolation(
                        "parent node does not belong to conversation",
                    ));
                }
                match color.get(p).copied().unwrap_or(0) {
                    1 => return Err(CoreError::CycleDetected),
                    0 => {
                        color.insert(p, 1);
                        stack.push((p, 0));
                    }
                    _ => {}
                }
            } else {
                color.insert(*node, 2);
                stack.pop();
            }
        }
    }

    Ok(())
}

fn can_fast_skip(
    conn: &rusqlite::Connection,
    scope_id: &str,
    source_kind: &str,
    adapter_version: &str,
    file_tag: &[u8],
    options_tag: &[u8],
) -> Result<bool, CoreError> {
    let prior_completed: Option<i64> = conn
        .query_row(
            "SELECT completed_at
             FROM import_runs
             WHERE scope = ?1
               AND source_kind = ?2
               AND adapter_version = ?3
               AND file_tag = ?4
               AND options_tag = ?5
               AND status = 'committed'
               AND completed_at IS NOT NULL
             ORDER BY completed_at DESC
             LIMIT 1",
            params![
                scope_id,
                source_kind,
                adapter_version,
                file_tag,
                options_tag
            ],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| CoreError::from_sqlite(&e, "check_fast_skip_run"))?;

    let Some(completed_at) = prior_completed else {
        return Ok(false);
    };

    let deletions_since: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM deletion_markers WHERE scope = ?1 AND created_at >= ?2",
            params![scope_id, completed_at],
            |row| row.get(0),
        )
        .map_err(|e| CoreError::from_sqlite(&e, "check_fast_skip_deletions"))?;
    if deletions_since > 0 {
        return Ok(false);
    }

    // Also disable fast-skip when any conversation was deleted or deletion markers were cleared
    // after this prior run completed (so explicit allow-reimport actually re-imports!).
    let last_del_event: Option<i64> = conn
        .query_row(
            "SELECT value FROM vault_meta WHERE key = ?1",
            params![LAST_DELETION_EVENT_META_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| CoreError::from_sqlite(&e, "check_fast_skip_del_event"))?
        .and_then(|s| s.parse::<i64>().ok());
    if last_del_event.is_some_and(|t| t >= completed_at) {
        return Ok(false);
    }

    let undos_since: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM import_runs
             WHERE scope = ?1 AND status = 'undone' AND COALESCE(completed_at, started_at) >= ?2",
            params![scope_id, completed_at],
            |row| row.get(0),
        )
        .map_err(|e| CoreError::from_sqlite(&e, "check_fast_skip_undos"))?;

    Ok(undos_since == 0)
}

impl Vault {
    /// Loads active keyed deletion markers for `scope_id`.
    ///
    /// If markers exist for this scope while the external vault identity key is unavailable,
    /// fails closed with `CoreError::IdentityKeyUnavailable` so deletion protection is never bypassed.
    fn load_active_deletion_guard(
        &self,
        scope_id: &str,
    ) -> Result<Option<ActiveDeletionGuard>, CoreError> {
        let tags = load_scope_deletion_tags(self.conn(), scope_id)?;
        let retired_demo = if self.is_demo_scope(scope_id)? {
            search::load_demo_retired_markers(self.conn())?
        } else {
            Vec::new()
        };
        if tags.is_empty() && retired_demo.iter().all(|(_, _, t)| t.is_empty()) {
            return Ok(None);
        }
        let (_key_ver, secret) = self.identity_key_secret()?;
        Ok(Some(ActiveDeletionGuard {
            retired_demo,
            vault_id: self.vault_id().to_string(),
            secret: *secret,
            tags,
        }))
    }

    /// Parses and validates an import file in a single streaming pass without retaining
    /// conversation bodies or mutating the database (FRAMEWORK_V2 §5.1, B2-01, B2-06).
    pub fn preview_file_import(
        &self,
        path: impl AsRef<Path>,
        opts: &FileImportOptions,
    ) -> Result<ImportPreview, CoreError> {
        let path = path.as_ref();
        let snapshot = FileSnapshot::capture(path)?;
        let scope = load_scope(self.conn(), &opts.scope_id)?;
        let mut warning_codes: Vec<String> = Vec::new();
        let preview_guard = match self.load_active_deletion_guard(&scope.id) {
            Ok(g) => g,
            Err(CoreError::IdentityKeyUnavailable) => {
                push_warning(
                    &mut warning_codes,
                    "identity_key_unavailable_deletion_markers_present",
                );
                None
            }
            Err(e) => return Err(e),
        };

        let mut conversation_count = 0usize;
        let mut total_messages = 0usize;
        let mut any_blocked_by_deletion_marker = false;

        let header = adapters::stream_parse_file(
            path,
            &opts.limits,
            opts.is_demo,
            opts.explicit_platform.as_deref(),
            opts.title_override.as_deref(),
            |_idx, conv| {
                validate_and_sort_incoming_messages(&conv)?;
                if let Some(ref guard) = preview_guard {
                    if guard.blocks_conversation(&scope.id, &scope.platform, &conv) {
                        any_blocked_by_deletion_marker = true;
                    }
                }
                conversation_count += 1;
                total_messages += conv.messages.iter().filter(|m| !m.structural).count();
                merge_warnings(&mut warning_codes, &conv.warnings);
                for m in &conv.messages {
                    merge_warnings(&mut warning_codes, &m.warnings);
                }
                Ok(())
            },
        )?;
        snapshot.verify_unchanged_with_hash(path)?;
        if any_blocked_by_deletion_marker {
            push_warning(
                &mut warning_codes,
                "contains_previously_deleted_conversations",
            );
        }
        merge_warnings(&mut warning_codes, &header.warnings);

        let scope_conflict = match check_scope_compatibility(
            self,
            &scope,
            &header,
            opts.confirm_legacy_tag_upgrade,
            opts.is_demo,
        ) {
            Ok(_) => false,
            Err(CoreError::AccountScopeConflict) | Err(CoreError::OwnershipViolation(_)) => true,
            Err(CoreError::LegacyAccountTagReconfirmationRequired) => {
                push_warning(
                    &mut warning_codes,
                    "legacy_account_tag_reconfirmation_required",
                );
                true
            }
            Err(e) => return Err(e),
        };

        Ok(ImportPreview {
            detected_platform: header.platform,
            adapter_id: header.adapter_id,
            adapter_version: header.adapter_version,
            source_kind: header.source_kind,
            disclosure: header.disclosure,
            is_demo: opts.is_demo,
            conversation_count,
            message_count: total_messages,
            has_strong_account_tag: header.strong_account_id.is_some(),
            scope_conflict,
            source_sha256: hex_encode_lower(&snapshot.sha256),
            warning_codes,
        })
    }

    /// Previews a bounded in-memory `.txt`/`.md` byte payload with identical validation,
    /// platform/scope checks, and SHA-256 content binding as `preview_file_import` (B3-05).
    pub fn preview_text_bytes_import(
        &self,
        file_name: &str,
        raw: &[u8],
        opts: &FileImportOptions,
    ) -> Result<ImportPreview, CoreError> {
        let scope = load_scope(self.conn(), &opts.scope_id)?;
        let platform = opts
            .explicit_platform
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("manual");
        let parsed = adapters::manual::parse_text_or_markdown_bytes(
            file_name,
            raw,
            platform,
            opts.title_override.as_deref(),
            &opts.limits,
            opts.is_demo,
        )?;
        let mut conversation_count = 0usize;
        let mut total_messages = 0usize;
        let mut warning_codes = parsed.warnings.clone();
        for conv in &parsed.conversations {
            validate_and_sort_incoming_messages(conv)?;
            conversation_count += 1;
            total_messages += conv.messages.iter().filter(|m| !m.structural).count();
            merge_warnings(&mut warning_codes, &conv.warnings);
            for m in &conv.messages {
                merge_warnings(&mut warning_codes, &m.warnings);
            }
        }
        let header = SourceHeader {
            platform: parsed.platform,
            adapter_id: parsed.adapter_id,
            adapter_version: parsed.adapter_version,
            source_kind: parsed.source_kind,
            disclosure: parsed.disclosure,
            strong_account_id: parsed.strong_account_id,
            warnings: parsed.warnings,
        };
        let scope_conflict = match check_scope_compatibility(
            self,
            &scope,
            &header,
            opts.confirm_legacy_tag_upgrade,
            opts.is_demo,
        ) {
            Ok(_) => false,
            Err(CoreError::AccountScopeConflict) | Err(CoreError::OwnershipViolation(_)) => true,
            Err(CoreError::LegacyAccountTagReconfirmationRequired) => {
                push_warning(
                    &mut warning_codes,
                    "legacy_account_tag_reconfirmation_required",
                );
                true
            }
            Err(e) => return Err(e),
        };
        let file_sha256 = Sha256::digest(raw).to_vec();
        Ok(ImportPreview {
            detected_platform: header.platform,
            adapter_id: header.adapter_id,
            adapter_version: header.adapter_version,
            source_kind: header.source_kind,
            disclosure: header.disclosure,
            is_demo: opts.is_demo,
            conversation_count,
            message_count: total_messages,
            has_strong_account_tag: header.strong_account_id.is_some(),
            scope_conflict,
            source_sha256: hex_encode_lower(&file_sha256),
            warning_codes,
        })
    }

    /// Commits a bounded `.txt`/`.md` byte payload through the exact same file-fingerprint,
    /// fast-skip, scope-compatibility, and `expected_source_sha256` pipeline as `ingest_file` (B3-05).
    pub fn ingest_text_bytes(
        &mut self,
        file_name: &str,
        raw: &[u8],
        opts: &FileImportOptions,
    ) -> Result<ImportReport, CoreError> {
        let file_sha256 = Sha256::digest(raw).to_vec();
        verify_expected_source_sha256(&file_sha256, opts.expected_source_sha256.as_deref())?;

        let scope = load_scope(self.conn(), &opts.scope_id)?;
        let platform = opts
            .explicit_platform
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("manual");
        let parsed = adapters::manual::parse_text_or_markdown_bytes(
            file_name,
            raw,
            platform,
            opts.title_override.as_deref(),
            &opts.limits,
            opts.is_demo,
        )?;
        let header = SourceHeader {
            platform: parsed.platform,
            adapter_id: parsed.adapter_id,
            adapter_version: parsed.adapter_version,
            source_kind: parsed.source_kind,
            disclosure: parsed.disclosure,
            strong_account_id: parsed.strong_account_id,
            warnings: parsed.warnings,
        };

        let tag_action = check_scope_compatibility(
            self,
            &scope,
            &header,
            opts.confirm_legacy_tag_upgrade,
            opts.is_demo,
        )?;
        let deletion_guard = self.load_active_deletion_guard(&scope.id)?;

        let options_tag = compute_options_tag(
            opts.explicit_platform.as_deref(),
            opts.title_override.as_deref(),
            opts.is_demo,
            opts.confirm_legacy_tag_upgrade,
        );

        let mut batch_buf = Vec::with_capacity(parsed.conversations.len());
        let mut batch_bytes = 0usize;
        let mut preflight_visible_msgs = 0usize;
        let mut warning_codes = header.warnings.clone();
        for (idx, conv) in parsed.conversations.into_iter().enumerate() {
            let order = validate_and_sort_incoming_messages(&conv)?;
            preflight_visible_msgs += conv.messages.iter().filter(|m| !m.structural).count();
            merge_warnings(&mut warning_codes, &conv.warnings);
            batch_bytes = batch_bytes.saturating_add(estimate_conv_payload_bytes(&conv));
            batch_buf.push((idx, conv, order));
        }
        let preflight_convs = batch_buf.len();

        if opts.allow_fast_skip
            && opts.interrupt_after_batches.is_none()
            && tag_action == AccountTagAction::None
            && can_fast_skip(
                self.conn(),
                &scope.id,
                &header.source_kind,
                &header.adapter_version,
                &file_sha256,
                &options_tag,
            )?
        {
            return Ok(ImportReport {
                run_id: String::new(),
                status: ImportRunStatus::Committed,
                platform: header.platform,
                adapter_id: header.adapter_id,
                adapter_version: header.adapter_version,
                source_kind: header.source_kind,
                disclosure: header.disclosure,
                is_demo: opts.is_demo,
                fast_skipped: true,
                committed_conversations: 0,
                inserted_conversations: 0,
                updated_conversations: 0,
                skipped_conversations: preflight_convs,
                inserted_messages: 0,
                updated_messages: 0,
                conflict_revisions: 0,
                skipped_messages: preflight_visible_msgs,
                peak_retained_batch_bytes: 0,
                warning_codes,
            });
        }

        let run_id = self.begin_import_run(
            &scope.id,
            &header.source_kind,
            &header.adapter_version,
            Some(&file_sha256),
            Some(&options_tag),
        )?;

        let mut totals = BatchCounters::default();
        let mut committed_conversations = 0usize;
        let mut next_item_ordinal = 0i64;
        let mut tag_applied = tag_action == AccountTagAction::None;

        if let Err(abort) = self.flush_streaming_batch(
            &run_id,
            &scope.id,
            &header,
            Some(&file_sha256),
            &tag_action,
            &mut tag_applied,
            deletion_guard.as_ref(),
            &batch_buf,
            0,
            None,
            None,
            &mut committed_conversations,
            &mut next_item_ordinal,
            &mut totals,
            &mut warning_codes,
        ) {
            return self.handle_pass2_abort(&run_id, committed_conversations, abort);
        }

        self.finalize_run(&run_id, ImportRunStatus::Committed, committed_conversations)?;

        Ok(ImportReport {
            run_id,
            status: ImportRunStatus::Committed,
            platform: header.platform,
            adapter_id: header.adapter_id,
            adapter_version: header.adapter_version,
            source_kind: header.source_kind,
            disclosure: header.disclosure,
            is_demo: opts.is_demo,
            fast_skipped: false,
            committed_conversations,
            inserted_conversations: totals.inserted_conversations,
            updated_conversations: totals.updated_conversations,
            skipped_conversations: totals.skipped_conversations,
            inserted_messages: totals.inserted_messages,
            updated_messages: totals.updated_messages,
            conflict_revisions: totals.conflict_revisions,
            skipped_messages: totals.skipped_messages,
            peak_retained_batch_bytes: batch_bytes,
            warning_codes,
        })
    }

    /// Imports a local file (ZIP/JSON/TXT/MD) via two-pass streaming preflight + bounded atomic batches.
    ///
    /// Pass 1 validates every archive entry, JSON boundary, and conversation graph while dropping
    /// each conversation immediately (zero writes on bad tail). Pass 2 streams the same verified
    /// file snapshot into bounded atomic transactions (`<= 100` convs / `<= 8 MiB`), releasing each
    /// batch immediately on commit (B2-05, B2-06).
    pub fn ingest_file(
        &mut self,
        path: impl AsRef<Path>,
        opts: &FileImportOptions,
    ) -> Result<ImportReport, CoreError> {
        self.ingest_file_with_batch_hook(path.as_ref(), opts, |_| {})
    }

    fn ingest_file_with_batch_hook<H>(
        &mut self,
        path: &Path,
        opts: &FileImportOptions,
        mut on_after_batch_committed: H,
    ) -> Result<ImportReport, CoreError>
    where
        H: FnMut(usize),
    {
        let snapshot = FileSnapshot::capture(path)?;
        // B3-02: Enforce cryptographic content match against previewed handle BEFORE any DB write or binding.
        verify_expected_source_sha256(&snapshot.sha256, opts.expected_source_sha256.as_deref())?;
        let scope = load_scope(self.conn(), &opts.scope_id)?;

        // Pass 1: Global safety & graph preflight (O(1 conversation) memory).
        let mut preflight_convs = 0usize;
        let mut preflight_visible_msgs = 0usize;
        let mut preflight_warnings: Vec<String> = Vec::new();
        let header = adapters::stream_parse_file(
            path,
            &opts.limits,
            opts.is_demo,
            opts.explicit_platform.as_deref(),
            opts.title_override.as_deref(),
            |_idx, conv| {
                validate_and_sort_incoming_messages(&conv)?;
                preflight_convs += 1;
                preflight_visible_msgs += conv.messages.iter().filter(|m| !m.structural).count();
                merge_warnings(&mut preflight_warnings, &conv.warnings);
                for m in &conv.messages {
                    merge_warnings(&mut preflight_warnings, &m.warnings);
                }
                Ok(())
            },
        )?;
        snapshot.verify_unchanged_with_hash(path)?;
        merge_warnings(&mut preflight_warnings, &header.warnings);

        let tag_action = check_scope_compatibility(
            self,
            &scope,
            &header,
            opts.confirm_legacy_tag_upgrade,
            opts.is_demo,
        )?;
        let deletion_guard = self.load_active_deletion_guard(&scope.id)?;

        let options_tag = compute_options_tag(
            opts.explicit_platform.as_deref(),
            opts.title_override.as_deref(),
            opts.is_demo,
            opts.confirm_legacy_tag_upgrade,
        );

        // Safe whole-package fast-skip check (never skips if legacy tag upgrade is pending).
        if opts.allow_fast_skip
            && opts.interrupt_after_batches.is_none()
            && tag_action == AccountTagAction::None
            && can_fast_skip(
                self.conn(),
                &scope.id,
                &header.source_kind,
                &header.adapter_version,
                &snapshot.sha256,
                &options_tag,
            )?
        {
            return Ok(ImportReport {
                run_id: String::new(),
                status: ImportRunStatus::Committed,
                platform: header.platform,
                adapter_id: header.adapter_id,
                adapter_version: header.adapter_version,
                source_kind: header.source_kind,
                disclosure: header.disclosure,
                is_demo: opts.is_demo,
                fast_skipped: true,
                committed_conversations: 0,
                inserted_conversations: 0,
                updated_conversations: 0,
                skipped_conversations: preflight_convs,
                inserted_messages: 0,
                updated_messages: 0,
                conflict_revisions: 0,
                skipped_messages: preflight_visible_msgs,
                peak_retained_batch_bytes: 0,
                warning_codes: preflight_warnings,
            });
        }

        // Pass 2: Stream the verified snapshot into bounded atomic commit batches.
        let run_id = self.begin_import_run(
            &scope.id,
            &header.source_kind,
            &header.adapter_version,
            Some(&snapshot.sha256),
            Some(&options_tag),
        )?;

        let max_batch_convs = opts.limits.max_batch_conversations.max(1);
        let max_batch_bytes = opts.limits.max_batch_payload_bytes.max(1);

        let mut totals = BatchCounters::default();
        let mut warning_codes = header.warnings.clone();
        let mut committed_conversations: usize = 0;
        let mut next_item_ordinal: i64 = 0;
        let mut tag_applied = tag_action == AccountTagAction::None;
        let mut batch_idx: usize = 0;
        let mut batch_buf: Vec<(usize, CanonicalConversation, Vec<usize>)> = Vec::new();
        let mut batch_bytes: usize = 0;
        let mut peak_retained_batch_bytes: usize = 0;
        let mut pass2_abort: Option<Pass2Abort> = None;

        let stream_res = adapters::stream_parse_file(
            path,
            &opts.limits,
            opts.is_demo,
            opts.explicit_platform.as_deref(),
            opts.title_override.as_deref(),
            |conv_idx, conv| {
                let order = validate_and_sort_incoming_messages(&conv)?;
                let conv_bytes = estimate_conv_payload_bytes(&conv);

                if !batch_buf.is_empty()
                    && (batch_buf.len() >= max_batch_convs
                        || batch_bytes.saturating_add(conv_bytes) > max_batch_bytes)
                {
                    if let Err(abort) = self.flush_streaming_batch(
                        &run_id,
                        &scope.id,
                        &header,
                        Some(&snapshot.sha256),
                        &tag_action,
                        &mut tag_applied,
                        deletion_guard.as_ref(),
                        &batch_buf,
                        batch_idx,
                        opts.interrupt_after_batches,
                        Some((path, &snapshot)),
                        &mut committed_conversations,
                        &mut next_item_ordinal,
                        &mut totals,
                        &mut warning_codes,
                    ) {
                        pass2_abort = Some(abort);
                        return Err(CoreError::Interrupted {
                            run_id: run_id.clone(),
                            committed_conversations,
                        });
                    }
                    batch_buf.clear();
                    batch_bytes = 0;
                    on_after_batch_committed(batch_idx);
                    batch_idx += 1;
                }

                batch_buf.push((conv_idx, conv, order));
                batch_bytes = batch_bytes.saturating_add(conv_bytes);
                peak_retained_batch_bytes = peak_retained_batch_bytes.max(batch_bytes);

                // Legal oversized single conversation (> 8 MiB, <= 64 MiB) commits in its own exclusive tx.
                if conv_bytes > max_batch_bytes {
                    if let Err(abort) = self.flush_streaming_batch(
                        &run_id,
                        &scope.id,
                        &header,
                        Some(&snapshot.sha256),
                        &tag_action,
                        &mut tag_applied,
                        deletion_guard.as_ref(),
                        &batch_buf,
                        batch_idx,
                        opts.interrupt_after_batches,
                        Some((path, &snapshot)),
                        &mut committed_conversations,
                        &mut next_item_ordinal,
                        &mut totals,
                        &mut warning_codes,
                    ) {
                        pass2_abort = Some(abort);
                        return Err(CoreError::Interrupted {
                            run_id: run_id.clone(),
                            committed_conversations,
                        });
                    }
                    batch_buf.clear();
                    batch_bytes = 0;
                    on_after_batch_committed(batch_idx);
                    batch_idx += 1;
                }

                Ok(())
            },
        );

        // Handle any abort that happened inside the streaming callback or parser in Pass 2.
        if let Some(abort) = pass2_abort {
            batch_buf.clear();
            return self.handle_pass2_abort(&run_id, committed_conversations, abort);
        }

        if let Err(parse_err) = stream_res {
            let failed_at = batch_buf
                .first()
                .map_or(committed_conversations, |(idx, _, _)| *idx);
            batch_buf.clear();
            // If the source file changed mid-Pass-2, diagnose as SourceFileChanged accurately.
            let real_err = match snapshot.verify_unchanged(path) {
                Err(changed) => changed,
                Ok(()) => parse_err,
            };
            return self.handle_pass2_abort(
                &run_id,
                committed_conversations,
                Pass2Abort::Failed {
                    failed_conv_idx: failed_at,
                    err: real_err,
                },
            );
        }

        // Flush remaining conversations in the final batch.
        if !batch_buf.is_empty() {
            if let Err(abort) = self.flush_streaming_batch(
                &run_id,
                &scope.id,
                &header,
                Some(&snapshot.sha256),
                &tag_action,
                &mut tag_applied,
                deletion_guard.as_ref(),
                &batch_buf,
                batch_idx,
                opts.interrupt_after_batches,
                Some((path, &snapshot)),
                &mut committed_conversations,
                &mut next_item_ordinal,
                &mut totals,
                &mut warning_codes,
            ) {
                batch_buf.clear();
                return self.handle_pass2_abort(&run_id, committed_conversations, abort);
            }
            batch_buf.clear();
            on_after_batch_committed(batch_idx);
        }

        // Final cryptographic snapshot verification before marking run committed (B2-05, B3-02).
        if let Err(err) = snapshot.verify_unchanged_with_hash(path) {
            return self.handle_pass2_abort(
                &run_id,
                committed_conversations,
                Pass2Abort::Failed {
                    failed_conv_idx: committed_conversations,
                    err,
                },
            );
        }

        self.finalize_run(&run_id, ImportRunStatus::Committed, committed_conversations)?;

        Ok(ImportReport {
            run_id,
            status: ImportRunStatus::Committed,
            platform: header.platform,
            adapter_id: header.adapter_id,
            adapter_version: header.adapter_version,
            source_kind: header.source_kind,
            disclosure: header.disclosure,
            is_demo: opts.is_demo,
            fast_skipped: false,
            committed_conversations,
            inserted_conversations: totals.inserted_conversations,
            updated_conversations: totals.updated_conversations,
            skipped_conversations: totals.skipped_conversations,
            inserted_messages: totals.inserted_messages,
            updated_messages: totals.updated_messages,
            conflict_revisions: totals.conflict_revisions,
            skipped_messages: totals.skipped_messages,
            peak_retained_batch_bytes,
            warning_codes,
        })
    }

    /// Archives a user-submitted manual paste (Fragment / Q&A / Document).
    pub fn ingest_manual(
        &mut self,
        req: &ManualPasteRequest,
        limits: &crate::domain::IngestLimits,
    ) -> Result<ImportReport, CoreError> {
        let scope = load_scope(self.conn(), &req.scope_id)?;
        let parsed = adapters::manual::parse_manual_paste(req, limits)?;
        let header = SourceHeader {
            platform: parsed.platform,
            adapter_id: parsed.adapter_id,
            adapter_version: parsed.adapter_version,
            source_kind: parsed.source_kind,
            disclosure: parsed.disclosure,
            strong_account_id: parsed.strong_account_id,
            warnings: parsed.warnings,
        };
        let _ = check_scope_compatibility(self, &scope, &header, false, req.is_demo)?;
        let deletion_guard = self.load_active_deletion_guard(&scope.id)?;

        let mut batch_buf = Vec::with_capacity(parsed.conversations.len());
        let mut batch_bytes = 0usize;
        for (idx, conv) in parsed.conversations.into_iter().enumerate() {
            let order = validate_and_sort_incoming_messages(&conv)?;
            batch_bytes = batch_bytes.saturating_add(estimate_conv_payload_bytes(&conv));
            batch_buf.push((idx, conv, order));
        }

        let run_id = self.begin_import_run(
            &scope.id,
            &header.source_kind,
            &header.adapter_version,
            None,
            None,
        )?;

        let mut totals = BatchCounters::default();
        let mut warning_codes = header.warnings.clone();
        let mut committed_conversations = 0usize;
        let mut next_item_ordinal = 0i64;
        let mut tag_applied = true;

        if let Err(abort) = self.flush_streaming_batch(
            &run_id,
            &scope.id,
            &header,
            None,
            &AccountTagAction::None,
            &mut tag_applied,
            deletion_guard.as_ref(),
            &batch_buf,
            0,
            None,
            None,
            &mut committed_conversations,
            &mut next_item_ordinal,
            &mut totals,
            &mut warning_codes,
        ) {
            return self.handle_pass2_abort(&run_id, committed_conversations, abort);
        }

        self.finalize_run(&run_id, ImportRunStatus::Committed, committed_conversations)?;

        Ok(ImportReport {
            run_id,
            status: ImportRunStatus::Committed,
            platform: header.platform,
            adapter_id: header.adapter_id,
            adapter_version: header.adapter_version,
            source_kind: header.source_kind,
            disclosure: header.disclosure,
            is_demo: req.is_demo,
            fast_skipped: false,
            committed_conversations,
            inserted_conversations: totals.inserted_conversations,
            updated_conversations: totals.updated_conversations,
            skipped_conversations: totals.skipped_conversations,
            inserted_messages: totals.inserted_messages,
            updated_messages: totals.updated_messages,
            conflict_revisions: totals.conflict_revisions,
            skipped_messages: totals.skipped_messages,
            peak_retained_batch_bytes: batch_bytes,
            warning_codes,
        })
    }

    /// Internal helper used by `Vault::load_demo_archive` to ingest embedded synthetic demo JSON.
    pub(crate) fn ingest_json_bytes_demo(
        &mut self,
        bytes: &[u8],
        opts: &FileImportOptions,
    ) -> Result<ImportReport, CoreError> {
        let scope = load_scope(self.conn(), &opts.scope_id)?;
        let mut convs = Vec::new();
        let platform = opts
            .explicit_platform
            .as_deref()
            .ok_or(CoreError::InvalidInput("demo platform required"))?;

        let header = match platform {
            "chatgpt" => adapters::chatgpt::stream_json_reader(
                std::io::Cursor::new(bytes),
                &opts.limits,
                true,
                &mut |idx, conv| {
                    let order = validate_and_sort_incoming_messages(&conv)?;
                    convs.push((idx, conv, order));
                    Ok(())
                },
            )?,
            "deepseek" => adapters::deepseek::stream_json_reader(
                std::io::Cursor::new(bytes),
                &opts.limits,
                true,
                &mut |idx, conv| {
                    let order = validate_and_sort_incoming_messages(&conv)?;
                    convs.push((idx, conv, order));
                    Ok(())
                },
            )?,
            "claude" => adapters::claude::stream_json_reader(
                std::io::Cursor::new(bytes),
                &opts.limits,
                true,
                &mut |idx, conv| {
                    let order = validate_and_sort_incoming_messages(&conv)?;
                    convs.push((idx, conv, order));
                    Ok(())
                },
            )?,
            _ => return Err(CoreError::UnsupportedFormat("unsupported demo platform")),
        };

        let _ = check_scope_compatibility(self, &scope, &header, false, true)?;
        let deletion_guard = self.load_active_deletion_guard(&scope.id)?;
        let file_tag = Sha256::digest(bytes).to_vec();
        let options_tag = compute_options_tag(Some(platform), None, true, false);
        let run_id = self.begin_import_run(
            &scope.id,
            &header.source_kind,
            &header.adapter_version,
            Some(&file_tag),
            Some(&options_tag),
        )?;

        let mut totals = BatchCounters::default();
        let mut warning_codes = header.warnings.clone();
        let mut committed_conversations = 0usize;
        let mut next_item_ordinal = 0i64;
        let mut tag_applied = true;
        let batch_bytes: usize = convs
            .iter()
            .map(|(_, c, _)| estimate_conv_payload_bytes(c))
            .sum();

        if let Err(abort) = self.flush_streaming_batch(
            &run_id,
            &scope.id,
            &header,
            Some(&file_tag),
            &AccountTagAction::None,
            &mut tag_applied,
            deletion_guard.as_ref(),
            &convs,
            0,
            None,
            None,
            &mut committed_conversations,
            &mut next_item_ordinal,
            &mut totals,
            &mut warning_codes,
        ) {
            return self.handle_pass2_abort(&run_id, committed_conversations, abort);
        }

        self.finalize_run(&run_id, ImportRunStatus::Committed, committed_conversations)?;

        Ok(ImportReport {
            run_id,
            status: ImportRunStatus::Committed,
            platform: header.platform,
            adapter_id: header.adapter_id,
            adapter_version: header.adapter_version,
            source_kind: header.source_kind,
            disclosure: header.disclosure,
            is_demo: true,
            fast_skipped: false,
            committed_conversations,
            inserted_conversations: totals.inserted_conversations,
            updated_conversations: totals.updated_conversations,
            skipped_conversations: totals.skipped_conversations,
            inserted_messages: totals.inserted_messages,
            updated_messages: totals.updated_messages,
            conflict_revisions: totals.conflict_revisions,
            skipped_messages: totals.skipped_messages,
            peak_retained_batch_bytes: batch_bytes,
            warning_codes,
        })
    }

    fn begin_import_run(
        &mut self,
        scope_id: &str,
        source_kind: &str,
        adapter_version: &str,
        file_tag: Option<&[u8]>,
        options_tag: Option<&[u8]>,
    ) -> Result<String, CoreError> {
        let run_id = Uuid::new_v4().to_string();
        let started_at = now_utc_ms();
        let tx = self
            .conn_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::from_sqlite(&e, "begin_run_header_tx"))?;
        tx.execute(
            "INSERT INTO import_runs(
                id, scope, source_kind, adapter_version, file_tag, options_tag,
                status, checkpoint, started_at, completed_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'running', 0, ?7, NULL)",
            params![
                &run_id,
                scope_id,
                source_kind,
                adapter_version,
                file_tag,
                options_tag,
                started_at
            ],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "insert_import_run"))?;
        tx.commit()
            .map_err(|e| CoreError::from_sqlite(&e, "commit_run_header_tx"))?;
        Ok(run_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn flush_streaming_batch(
        &mut self,
        run_id: &str,
        scope_id: &str,
        header: &SourceHeader,
        file_tag: Option<&[u8]>,
        tag_action: &AccountTagAction,
        tag_applied: &mut bool,
        deletion_guard: Option<&ActiveDeletionGuard>,
        batch: &[(usize, CanonicalConversation, Vec<usize>)],
        batch_idx: usize,
        interrupt_after_batches: Option<usize>,
        snapshot_guard: Option<(&Path, &FileSnapshot)>,
        committed_conversations: &mut usize,
        next_item_ordinal: &mut i64,
        totals: &mut BatchCounters,
        warning_codes: &mut Vec<String>,
    ) -> Result<(), Pass2Abort> {
        let first_conv_idx = batch
            .first()
            .map_or(*committed_conversations, |(idx, _, _)| *idx);

        if let Some((path, snap)) = snapshot_guard {
            let check = if batch_idx == 0 {
                snap.verify_unchanged_with_hash(path)
            } else {
                snap.verify_unchanged(path)
            };
            if let Err(err) = check {
                return Err(Pass2Abort::Failed {
                    failed_conv_idx: first_conv_idx,
                    err,
                });
            }
        }

        let mut batch_counters = BatchCounters::default();
        let mut batch_warnings = Vec::new();
        let mut current_conv_idx = first_conv_idx;

        let batch_result: Result<(), Pass2Abort> = (|| {
            let tx = self
                .conn_mut()
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| Pass2Abort::Failed {
                    failed_conv_idx: current_conv_idx,
                    err: CoreError::from_sqlite(&e, "begin_ingest_batch_tx"),
                })?;

            // Bind or explicitly upgrade strong account tag on the first committed batch.
            if !*tag_applied {
                match tag_action {
                    AccountTagAction::BindNew(tag) => {
                        tx.execute(
                            "UPDATE account_scopes SET account_tag = ?1, updated_at = ?2
                             WHERE id = ?3 AND account_tag IS NULL",
                            params![tag, now_utc_ms(), scope_id],
                        )
                        .map_err(|e| Pass2Abort::Failed {
                            failed_conv_idx: current_conv_idx,
                            err: CoreError::from_sqlite(&e, "bind_scope_account_tag"),
                        })?;
                    }
                    AccountTagAction::UpgradeLegacy(tag) => {
                        tx.execute(
                            "UPDATE account_scopes SET account_tag = ?1, updated_at = ?2
                             WHERE id = ?3",
                            params![tag, now_utc_ms(), scope_id],
                        )
                        .map_err(|e| Pass2Abort::Failed {
                            failed_conv_idx: current_conv_idx,
                            err: CoreError::from_sqlite(&e, "upgrade_legacy_account_tag"),
                        })?;
                    }
                    AccountTagAction::None => {}
                }
            }

            let mut local_ordinal = *next_item_ordinal;
            for (conv_idx, conv, order) in batch {
                current_conv_idx = *conv_idx;
                ingest_single_conversation(
                    &tx,
                    run_id,
                    scope_id,
                    &header.platform,
                    &header.source_kind,
                    file_tag,
                    deletion_guard,
                    *conv_idx,
                    conv,
                    order,
                    &mut local_ordinal,
                    &mut batch_counters,
                    &mut batch_warnings,
                )
                .map_err(|err| Pass2Abort::Failed {
                    failed_conv_idx: current_conv_idx,
                    err,
                })?;
            }

            let new_checkpoint = *committed_conversations + batch.len();
            tx.execute(
                "UPDATE import_runs SET checkpoint = ?1 WHERE id = ?2",
                params![new_checkpoint as i64, run_id],
            )
            .map_err(|e| Pass2Abort::Failed {
                failed_conv_idx: current_conv_idx,
                err: CoreError::from_sqlite(&e, "update_run_checkpoint"),
            })?;

            // Deterministic interruption point: aborts BEFORE commit so SQLite rolls back
            // every write in this batch cleanly while preserving all prior committed batches.
            if interrupt_after_batches == Some(batch_idx) {
                return Err(Pass2Abort::Interrupted);
            }

            tx.commit().map_err(|e| Pass2Abort::Failed {
                failed_conv_idx: current_conv_idx,
                err: CoreError::from_sqlite(&e, "commit_ingest_batch_tx"),
            })?;
            *next_item_ordinal = local_ordinal;
            Ok(())
        })();

        batch_result?;

        *tag_applied = true;
        *committed_conversations += batch.len();
        totals.inserted_conversations += batch_counters.inserted_conversations;
        totals.updated_conversations += batch_counters.updated_conversations;
        totals.skipped_conversations += batch_counters.skipped_conversations;
        totals.inserted_messages += batch_counters.inserted_messages;
        totals.updated_messages += batch_counters.updated_messages;
        totals.conflict_revisions += batch_counters.conflict_revisions;
        totals.skipped_messages += batch_counters.skipped_messages;
        merge_warnings(warning_codes, &batch_warnings);
        Ok(())
    }

    fn handle_pass2_abort(
        &mut self,
        run_id: &str,
        committed_conversations: usize,
        abort: Pass2Abort,
    ) -> Result<ImportReport, CoreError> {
        match abort {
            Pass2Abort::Interrupted => {
                self.finalize_run(
                    run_id,
                    ImportRunStatus::Interrupted,
                    committed_conversations,
                )?;
                Err(CoreError::Interrupted {
                    run_id: run_id.to_string(),
                    committed_conversations,
                })
            }
            Pass2Abort::Failed {
                failed_conv_idx,
                err,
            } => {
                if committed_conversations > 0 {
                    // B2-05: Always report structured run_id, committed range, failing index,
                    // sanitized reason, and consistent `partial` status in DB and error!
                    self.finalize_run(run_id, ImportRunStatus::Partial, committed_conversations)?;
                    Err(CoreError::PartialImportFailure {
                        run_id: run_id.to_string(),
                        status: ImportRunStatus::Partial,
                        committed_conversations,
                        failed_at_conversation: failed_conv_idx,
                        reason: Box::new(err),
                    })
                } else {
                    self.finalize_run(run_id, ImportRunStatus::Failed, 0)?;
                    Err(err)
                }
            }
        }
    }

    /// Atomically ingests a single `chatquarry-web-capture-v1` browser extension payload
    /// inside ONE SQLite immediate transaction (convenience wrapper with no outer transport event_id).
    pub fn ingest_web_capture(
        &mut self,
        raw_json: &[u8],
        scope_id: &str,
        limits: &IngestLimits,
    ) -> Result<WebCaptureReport, CoreError> {
        self.ingest_web_capture_with_expected_event_id(raw_json, scope_id, None, limits)
    }

    /// Atomically ingests a single `chatquarry-web-capture-v1` browser extension payload
    /// inside ONE SQLite immediate transaction:
    /// - When `expected_outer_event_id` is supplied (chunked IPC), strictly binds the outer
    ///   transport event_id to the inner canonical payload event_id (EXT-B07).
    /// - Enforces strict payload validation, scope/platform ownership, demo-scope isolation,
    ///   and keyed deletion-marker protection decoupled from client diagnostics (EXT-B04).
    /// - Enforces transactional `event_id` idempotency preserving original outcome semantics
    ///   (blocked events replay as `blocked_by_deletion_marker`; deleted-since-commit replays
    ///   as `duplicate_event_deleted`, EXT-B05).
    pub fn ingest_web_capture_with_expected_event_id(
        &mut self,
        raw_json: &[u8],
        scope_id: &str,
        expected_outer_event_id: Option<&str>,
        limits: &IngestLimits,
    ) -> Result<WebCaptureReport, CoreError> {
        let payload_sha256 = Sha256::digest(raw_json).to_vec();
        let parsed = adapters::web_capture::parse_web_capture_bytes(raw_json, limits, false)?;

        // EXT-B07: Bind outer transport event_id strictly to canonical inner payload event_id.
        if let Some(outer_raw) = expected_outer_event_id {
            let outer_uuid =
                Uuid::parse_str(outer_raw.trim()).map_err(|_| CoreError::EventIdMismatch)?;
            if outer_uuid.to_string() != parsed.event_id {
                return Err(CoreError::EventIdMismatch);
            }
        }

        let scope = load_scope(self.conn(), scope_id)?;
        let _tag_action = check_scope_compatibility(self, &scope, &parsed.header, false, false)?;
        let deletion_guard = self.load_active_deletion_guard(&scope.id)?;
        let order = validate_and_sort_incoming_messages(&parsed.conversation)?;

        let event_key = parsed.event_id.as_bytes();
        let now = now_utc_ms();

        let tx = self
            .conn_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::from_sqlite(&e, "begin_web_capture_tx"))?;

        // 1. Transactional event-level idempotency check (FRAMEWORK_V2 §7, EXT-B05).
        let existing_event: Option<(String, Option<Vec<u8>>)> = tx
            .query_row(
                "SELECT id, file_tag
                 FROM import_runs
                 WHERE scope = ?1
                   AND source_kind = ?2
                   AND options_tag = ?3
                   AND status = 'committed'
                 LIMIT 1",
                params![&scope.id, &parsed.header.source_kind, event_key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "lookup_web_capture_event_id"))?;

        if let Some((prev_run_id, prev_sha)) = existing_event {
            let matches = prev_sha
                .as_deref()
                .is_some_and(|s| ct_eq(s, &payload_sha256));
            if !matches {
                return Err(CoreError::EventPayloadMismatch);
            }

            // Replay exact original business outcome recorded in `import_items` (EXT-B05).
            let prev_action: Option<String> = tx
                .query_row(
                    "SELECT action FROM import_items WHERE run = ?1 ORDER BY ordinal ASC LIMIT 1",
                    params![&prev_run_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| CoreError::from_sqlite(&e, "lookup_dup_event_action"))?;

            let visible_msgs = parsed
                .conversation
                .messages
                .iter()
                .filter(|m| !m.structural)
                .count();

            if prev_action.as_deref() == Some("blocked_by_deletion_marker") {
                let mut warnings = parsed.header.warnings;
                push_warning(&mut warnings, "skipped_deleted_conversation");
                return Ok(WebCaptureReport {
                    status: "blocked_by_deletion_marker".to_string(),
                    event_id: parsed.event_id,
                    platform: parsed.header.platform,
                    scope_id: scope.id,
                    conv_id: None,
                    inserted_conversations: 0,
                    updated_conversations: 0,
                    skipped_conversations: 1,
                    inserted_messages: 0,
                    updated_messages: 0,
                    skipped_messages: visible_msgs,
                    conflict_revisions: 0,
                    warning_codes: warnings,
                });
            }

            let existing_conv_id: Option<String> = match parsed.conversation.native_id.as_deref() {
                Some(nid) => tx
                    .query_row(
                        "SELECT id FROM conversations WHERE scope = ?1 AND native_id = ?2",
                        params![&scope.id, nid],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| CoreError::from_sqlite(&e, "lookup_dup_event_conv"))?,
                None => None,
            };

            let mut warnings = parsed.header.warnings;
            let replay_status = if existing_conv_id.is_some() {
                "duplicate_event".to_string()
            } else {
                push_warning(&mut warnings, "previously_saved_conversation_now_deleted");
                "duplicate_event_deleted".to_string()
            };

            return Ok(WebCaptureReport {
                status: replay_status,
                event_id: parsed.event_id,
                platform: parsed.header.platform,
                scope_id: scope.id,
                conv_id: existing_conv_id,
                inserted_conversations: 0,
                updated_conversations: 0,
                skipped_conversations: 1,
                inserted_messages: 0,
                updated_messages: 0,
                skipped_messages: visible_msgs,
                conflict_revisions: 0,
                warning_codes: warnings,
            });
        }

        // 2. Create import_runs row, execute canonical ingest_single_conversation, and commit atomically.
        let run_id = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO import_runs(
                id, scope, source_kind, adapter_version, file_tag, options_tag,
                status, checkpoint, started_at, completed_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'running', 0, ?7, NULL)",
            params![
                &run_id,
                &scope.id,
                &parsed.header.source_kind,
                &parsed.header.adapter_version,
                &payload_sha256,
                event_key,
                now
            ],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "insert_web_capture_run"))?;

        let mut item_ordinal: i64 = 0;
        let mut counters = BatchCounters::default();
        let mut warning_codes = parsed.header.warnings.clone();

        ingest_single_conversation(
            &tx,
            &run_id,
            &scope.id,
            &parsed.header.platform,
            &parsed.header.source_kind,
            Some(&payload_sha256),
            deletion_guard.as_ref(),
            0,
            &parsed.conversation,
            &order,
            &mut item_ordinal,
            &mut counters,
            &mut warning_codes,
        )?;

        tx.execute(
            "UPDATE import_runs
             SET status = 'committed', checkpoint = 1, completed_at = ?1
             WHERE id = ?2",
            params![now_utc_ms(), &run_id],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "commit_web_capture_run"))?;

        // EXT-B04: Derive deletion-blocked outcome strictly from internal DB counter,
        // NEVER from client-extensible warning strings!
        let blocked = counters.blocked_by_deletion_marker > 0;

        let conv_id: Option<String> = if blocked {
            None
        } else if let Some(nid) = parsed.conversation.native_id.as_deref() {
            tx.query_row(
                "SELECT id FROM conversations WHERE scope = ?1 AND native_id = ?2",
                params![&scope.id, nid],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "resolve_web_capture_conv_id"))?
        } else {
            None
        };

        tx.commit()
            .map_err(|e| CoreError::from_sqlite(&e, "commit_web_capture_tx"))?;

        Ok(WebCaptureReport {
            status: if blocked {
                "blocked_by_deletion_marker".to_string()
            } else {
                "committed".to_string()
            },
            event_id: parsed.event_id,
            platform: parsed.header.platform,
            scope_id: scope.id,
            conv_id,
            inserted_conversations: counters.inserted_conversations,
            updated_conversations: counters.updated_conversations,
            skipped_conversations: counters.skipped_conversations,
            inserted_messages: counters.inserted_messages,
            updated_messages: counters.updated_messages,
            skipped_messages: counters.skipped_messages,
            conflict_revisions: counters.conflict_revisions,
            warning_codes,
        })
    }

    fn finalize_run(
        &mut self,
        run_id: &str,
        status: ImportRunStatus,
        committed_conversations: usize,
    ) -> Result<(), CoreError> {
        let tx = self
            .conn_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::from_sqlite(&e, "begin_finalize_run_tx"))?;
        tx.execute(
            "UPDATE import_runs
             SET status = ?1, checkpoint = ?2, completed_at = ?3
             WHERE id = ?4",
            params![
                status.as_str(),
                committed_conversations as i64,
                now_utc_ms(),
                run_id
            ],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "finalize_import_run"))?;
        tx.commit()
            .map_err(|e| CoreError::from_sqlite(&e, "commit_finalize_run_tx"))?;
        Ok(())
    }
}

struct ExistingConvRow {
    id: String,
    title: String,
    updated_at: Option<i64>,
    completeness: String,
    active_node: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn ingest_single_conversation(
    tx: &Transaction<'_>,
    run_id: &str,
    scope_id: &str,
    platform: &str,
    source_kind: &str,
    file_tag: Option<&[u8]>,
    deletion_guard: Option<&ActiveDeletionGuard>,
    conv_ordinal: usize,
    conv: &CanonicalConversation,
    topo_order: &[usize],
    item_ordinal: &mut i64,
    counters: &mut BatchCounters,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    let now = now_utc_ms();

    // 0. Enforce keyed re-import deletion protection before creating or updating any row (FRAMEWORK_V2 §8).
    if let Some(guard) = deletion_guard {
        if guard.blocks_conversation(scope_id, platform, conv) {
            counters.skipped_conversations += 1;
            counters.blocked_by_deletion_marker += 1;
            counters.skipped_messages += conv.messages.iter().filter(|m| !m.structural).count();
            push_warning(warnings, "skipped_deleted_conversation");
            let ord = *item_ordinal;
            *item_ordinal += 1;
            tx.execute(
                "INSERT INTO import_items(run, ordinal, conv, msg, rev, action, error_code)
                 VALUES (?1, ?2, NULL, NULL, NULL, 'blocked_by_deletion_marker', NULL)",
                params![run_id, ord],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "insert_blocked_deletion_item"))?;
            return Ok(());
        }
    }

    merge_warnings(warnings, &conv.warnings);

    // 1. Resolve existing conversation within THIS scope only (never across scopes!).
    let mut existing_conv: Option<ExistingConvRow> = None;

    if let Some(ref nid) = conv.native_id {
        existing_conv = tx
            .query_row(
                "SELECT id, title, updated_at, completeness, active_node
                 FROM conversations
                 WHERE scope = ?1 AND native_id = ?2",
                params![scope_id, nid],
                |row| {
                    Ok(ExistingConvRow {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        updated_at: row.get(2)?,
                        completeness: row.get(3)?,
                        active_node: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "lookup_conv_by_native_id"))?;
    } else if !conv.source_refs.is_empty() {
        for (ns, sid, _) in &conv.source_refs {
            let mut stmt = tx
                .prepare(
                    "SELECT DISTINCT c.id, c.title, c.updated_at, c.completeness, c.active_node
                     FROM source_refs sr
                     JOIN conversations c ON c.id = sr.conv
                     WHERE c.scope = ?1 AND sr.msg IS NULL AND sr.namespace = ?2 AND sr.source_id = ?3",
                )
                .map_err(|e| CoreError::from_sqlite(&e, "prepare_lookup_conv_ref"))?;
            let matches: Vec<ExistingConvRow> = stmt
                .query_map(params![scope_id, ns, sid], |row| {
                    Ok(ExistingConvRow {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        updated_at: row.get(2)?,
                        completeness: row.get(3)?,
                        active_node: row.get(4)?,
                    })
                })
                .map_err(|e| CoreError::from_sqlite(&e, "query_lookup_conv_ref"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::from_sqlite(&e, "collect_lookup_conv_ref"))?;
            if matches.len() == 1 {
                existing_conv = matches.into_iter().next();
                break;
            } else if matches.len() > 1 {
                push_warning(warnings, "ambiguous_source_ref");
                break;
            }
        }
    } else if let Some(ftag) = file_tag {
        // Un-ID'd file retry (TXT/MD): deduplicate only exact same (scope, file_tag, ordinal).
        let file_ref_id = format!("{}:{}", hex_prefix(ftag, 16), conv_ordinal);
        existing_conv = tx
            .query_row(
                "SELECT c.id, c.title, c.updated_at, c.completeness, c.active_node
                 FROM source_refs sr
                 JOIN conversations c ON c.id = sr.conv
                 WHERE c.scope = ?1 AND sr.msg IS NULL
                   AND sr.namespace = 'file_item' AND sr.source_id = ?2",
                params![scope_id, &file_ref_id],
                |row| {
                    Ok(ExistingConvRow {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        updated_at: row.get(2)?,
                        completeness: row.get(3)?,
                        active_node: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "lookup_file_item_ref"))?;
    }

    let is_new_conv = existing_conv.is_none();
    let existing = existing_conv.unwrap_or_else(|| ExistingConvRow {
        id: Uuid::new_v4().to_string(),
        title: String::new(),
        updated_at: None,
        completeness: String::new(),
        active_node: None,
    });
    let conv_id = existing.id.clone();

    // 2. Insert conversation row if new (active_node set after messages exist).
    if is_new_conv {
        tx.execute(
            "INSERT INTO conversations(
                id, scope, kind, native_id, title, source_url,
                created_at, updated_at, time_precision, source_date,
                first_seen_at, last_seen_at, completeness, active_node
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?12, NULL)",
            params![
                &conv_id,
                scope_id,
                conv.kind.as_str(),
                conv.native_id.as_deref(),
                &conv.title,
                conv.source_url.as_deref(),
                conv.created.utc_ms,
                conv.updated.utc_ms,
                conv.updated.precision.as_str(),
                conv.updated.source_date.as_deref(),
                now,
                conv.completeness.as_str(),
            ],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "insert_conversation"))?;

        // Initialize user state row ONLY once on creation (re-imports never touch this table).
        tx.execute(
            "INSERT OR IGNORE INTO conversation_user_state(
                conv, favorite, archived, local_title, deleted_at, changed_at
             ) VALUES (?1, 0, 0, NULL, NULL, ?2)",
            params![&conv_id, now],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "init_conv_user_state"))?;

        // Incrementally index new conversation title in FTS5 inside the same transaction.
        search::index_conversation_title_tx(tx, &conv_id, &conv.title)?;

        // Record file_item ref for un-ID'd file retries (TXT/MD).
        if conv.native_id.is_none() {
            if let Some(ftag) = file_tag {
                let file_ref_id = format!("{}:{}", hex_prefix(ftag, 16), conv_ordinal);
                tx.execute(
                    "INSERT OR IGNORE INTO source_refs(id, conv, msg, namespace, source_id, identity_quality)
                     VALUES (?1, ?2, NULL, 'file_item', ?3, 'derived')",
                    params![Uuid::new_v4().to_string(), &conv_id, &file_ref_id],
                )
                .map_err(|e| CoreError::from_sqlite(&e, "insert_file_item_ref"))?;
            }
        }
    }

    // Record any adapter-provided conversation source_refs.
    for (ns, sid, iq) in &conv.source_refs {
        tx.execute(
            "INSERT OR IGNORE INTO source_refs(id, conv, msg, namespace, source_id, identity_quality)
             VALUES (?1, ?2, NULL, ?3, ?4, ?5)",
            params![Uuid::new_v4().to_string(), &conv_id, ns, sid, iq.as_str()],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "insert_conv_source_ref"))?;
    }

    // 3. Resolve all incoming message local_keys to DB message IDs and validate combined graph.
    let mut local_to_db_msg_id: HashMap<&str, String> = HashMap::with_capacity(conv.messages.len());
    let mut is_existing_msg: HashMap<&str, bool> = HashMap::with_capacity(conv.messages.len());
    let mut incoming_edges: Vec<(String, Option<String>)> = Vec::with_capacity(conv.messages.len());

    // First pass in topological order so parent DB IDs are resolved before children.
    for &idx in topo_order {
        let msg = &conv.messages[idx];
        let parent_db_id = msg
            .parent_key
            .as_deref()
            .and_then(|pk| local_to_db_msg_id.get(pk).cloned());

        let found_id: Option<String> = if let Some(ref mnid) = msg.native_id {
            tx.query_row(
                "SELECT id FROM messages WHERE conv = ?1 AND native_id = ?2",
                params![&conv_id, mnid],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "lookup_msg_by_native_id"))?
        } else if !is_new_conv {
            // Un-ID'd message inside an existing conversation (e.g. retried TXT/MD file):
            // only match exact (parent_id, position, role) with identical content_hash!
            let hash = compute_blocks_hash(&msg.blocks);
            tx.query_row(
                "SELECT m.id
                 FROM messages m
                 JOIN message_revisions r ON r.msg = m.id AND r.state = 'current'
                 WHERE m.conv = ?1
                   AND m.native_id IS NULL
                   AND m.parent_id IS ?2
                   AND m.position = ?3
                   AND m.role = ?4
                   AND r.content_hash = ?5
                 LIMIT 1",
                params![
                    &conv_id,
                    parent_db_id.as_deref(),
                    msg.position,
                    &msg.role,
                    &hash
                ],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "lookup_unided_msg"))?
        } else {
            None
        };

        let (db_id, existed) = match found_id {
            Some(id) => (id, true),
            None => (Uuid::new_v4().to_string(), false),
        };
        local_to_db_msg_id.insert(msg.local_key.as_str(), db_id.clone());
        is_existing_msg.insert(msg.local_key.as_str(), existed);
        incoming_edges.push((db_id, parent_db_id));
    }

    if !is_new_conv {
        verify_combined_graph_acyclic(tx, &conv_id, &incoming_edges)?;
    }

    // 4. Write messages, revisions, content_blocks, provenance, and import_items.
    let mut conv_changed = is_new_conv;
    for &idx in topo_order {
        let msg = &conv.messages[idx];
        merge_warnings(warnings, &msg.warnings);
        let db_msg_id = local_to_db_msg_id
            .get(msg.local_key.as_str())
            .expect("resolved msg id");
        let parent_db_id = msg
            .parent_key
            .as_deref()
            .and_then(|pk| local_to_db_msg_id.get(pk).cloned());
        let existed = is_existing_msg[msg.local_key.as_str()];

        if !existed {
            tx.execute(
                "INSERT INTO messages(
                    id, conv, native_id, parent_id, position, role, structural, active,
                    model, created_at, time_precision, source_date, first_seen_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, ?10, ?11, ?12)",
                params![
                    db_msg_id,
                    &conv_id,
                    msg.native_id.as_deref(),
                    parent_db_id.as_deref(),
                    msg.position,
                    &msg.role,
                    i64::from(msg.structural),
                    msg.model.as_deref(),
                    msg.created.utc_ms,
                    msg.created.precision.as_str(),
                    msg.created.source_date.as_deref(),
                    now,
                ],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "insert_message"))?;

            if let Some(ref mnid) = msg.native_id {
                tx.execute(
                    "INSERT OR IGNORE INTO source_refs(id, conv, msg, namespace, source_id, identity_quality)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'native')",
                    params![Uuid::new_v4().to_string(), &conv_id, db_msg_id, platform, mnid],
                )
                .map_err(|e| CoreError::from_sqlite(&e, "insert_msg_source_ref"))?;
            }

            let rev_id = if !msg.structural {
                let rid = insert_revision_and_blocks(tx, db_msg_id, 1, "current", msg, now)?;
                search::index_revision_tx(tx, &conv_id, &rid, &msg.blocks)?;
                counters.inserted_messages += 1;
                conv_changed = true;
                Some(rid)
            } else {
                None
            };

            record_provenance_and_item(
                tx,
                run_id,
                &conv_id,
                Some(db_msg_id),
                rev_id.as_deref(),
                conv.completeness,
                msg.created.quality,
                msg.warnings.first().map(String::as_str),
                "inserted",
                item_ordinal,
                now,
            )?;
        } else {
            // Existing message: handle structural upgrade, skip + timestamp confirmation,
            // newer upgrade, older history, or conflict.
            let was_structural: i64 = tx
                .query_row(
                    "SELECT structural FROM messages WHERE id = ?1 AND conv = ?2",
                    params![db_msg_id, &conv_id],
                    |row| row.get(0),
                )
                .map_err(|e| CoreError::from_sqlite(&e, "read_existing_structural"))?;

            if msg.structural {
                // Never downgrade a real message to structural placeholder.
                continue;
            }

            if was_structural == 1 {
                tx.execute(
                    "UPDATE messages
                     SET structural = 0, role = ?1, model = COALESCE(model, ?2),
                         created_at = COALESCE(created_at, ?3),
                         time_precision = CASE WHEN created_at IS NULL THEN ?4 ELSE time_precision END,
                         source_date = COALESCE(source_date, ?5)
                     WHERE id = ?6 AND conv = ?7",
                    params![
                        &msg.role,
                        msg.model.as_deref(),
                        msg.created.utc_ms,
                        msg.created.precision.as_str(),
                        msg.created.source_date.as_deref(),
                        db_msg_id,
                        &conv_id
                    ],
                )
                .map_err(|e| CoreError::from_sqlite(&e, "upgrade_structural_message"))?;

                let rid = insert_revision_and_blocks(tx, db_msg_id, 1, "current", msg, now)?;
                search::index_revision_tx(tx, &conv_id, &rid, &msg.blocks)?;
                counters.inserted_messages += 1;
                conv_changed = true;

                record_provenance_and_item(
                    tx,
                    run_id,
                    &conv_id,
                    Some(db_msg_id),
                    Some(&rid),
                    conv.completeness,
                    msg.created.quality,
                    msg.warnings.first().map(String::as_str),
                    "upgraded_placeholder",
                    item_ordinal,
                    now,
                )?;
                continue;
            }

            let incoming_hash = compute_blocks_hash(&msg.blocks);
            let cur_rev: Option<(String, Vec<u8>, Option<i64>)> = tx
                .query_row(
                    "SELECT id, content_hash, source_updated_at
                     FROM message_revisions
                     WHERE msg = ?1 AND state = 'current'",
                    params![db_msg_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
                .map_err(|e| CoreError::from_sqlite(&e, "read_current_revision"))?;

            let Some((cur_rev_id, cur_hash, cur_updated_at)) = cur_rev else {
                let rid = insert_revision_and_blocks(tx, db_msg_id, 1, "current", msg, now)?;
                search::index_revision_tx(tx, &conv_id, &rid, &msg.blocks)?;
                counters.inserted_messages += 1;
                conv_changed = true;
                record_provenance_and_item(
                    tx,
                    run_id,
                    &conv_id,
                    Some(db_msg_id),
                    Some(&rid),
                    conv.completeness,
                    msg.created.quality,
                    None,
                    "inserted",
                    item_ordinal,
                    now,
                )?;
                continue;
            };

            // B2-03: Strict message-level timestamp ONLY (NEVER substitute conv.updated!).
            let incoming_ts_opt = effective_msg_updated_ts(msg);
            let incoming_ts = incoming_ts_opt.map(|(t, _)| t);

            if cur_hash == incoming_hash {
                // B2-03: When identical content carries a strictly newer reliable message timestamp
                // (or fills an unknown timestamp), advance `source_updated_at` in-place so stale
                // older payloads arriving later cannot overtake this confirmed revision!
                let advanced = match (incoming_ts_opt, cur_updated_at) {
                    (Some((in_t, in_prec)), Some(cur_t)) if in_t > cur_t => {
                        tx.execute(
                            "UPDATE message_revisions
                             SET source_updated_at = ?1, time_precision = ?2, observed_at = ?3
                             WHERE id = ?4",
                            params![in_t, in_prec.as_str(), now, &cur_rev_id],
                        )
                        .map_err(|e| {
                            CoreError::from_sqlite(&e, "advance_confirmed_revision_timestamp")
                        })?;
                        true
                    }
                    (Some((in_t, in_prec)), None) => {
                        tx.execute(
                            "UPDATE message_revisions
                             SET source_updated_at = ?1, time_precision = ?2, observed_at = ?3
                             WHERE id = ?4",
                            params![in_t, in_prec.as_str(), now, &cur_rev_id],
                        )
                        .map_err(|e| {
                            CoreError::from_sqlite(&e, "fill_confirmed_revision_timestamp")
                        })?;
                        true
                    }
                    _ => false,
                };

                counters.skipped_messages += 1;
                record_provenance_and_item(
                    tx,
                    run_id,
                    &conv_id,
                    Some(db_msg_id),
                    Some(&cur_rev_id),
                    conv.completeness,
                    msg.updated.quality,
                    None,
                    if advanced {
                        "confirmed_timestamp"
                    } else {
                        "skipped"
                    },
                    item_ordinal,
                    now,
                )?;
                continue;
            }

            let max_seq: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(seq), 0) FROM message_revisions WHERE msg = ?1",
                    params![db_msg_id],
                    |row| row.get(0),
                )
                .map_err(|e| CoreError::from_sqlite(&e, "read_max_rev_seq"))?;

            match (incoming_ts, cur_updated_at) {
                (Some(in_t), Some(cur_t)) if in_t > cur_t => {
                    // Newer reliable message timestamp: secure-delete old current from FTS5,
                    // demote current -> history, promote new current, and index new current.
                    search::delete_revision_from_fts_tx(tx, &cur_rev_id)?;
                    tx.execute(
                        "UPDATE message_revisions SET state = 'history' WHERE id = ?1",
                        params![&cur_rev_id],
                    )
                    .map_err(|e| CoreError::from_sqlite(&e, "demote_current_revision"))?;
                    let rid = insert_revision_and_blocks(
                        tx,
                        db_msg_id,
                        max_seq + 1,
                        "current",
                        msg,
                        now,
                    )?;
                    search::index_revision_tx(tx, &conv_id, &rid, &msg.blocks)?;
                    counters.updated_messages += 1;
                    conv_changed = true;
                    record_provenance_and_item(
                        tx,
                        run_id,
                        &conv_id,
                        Some(db_msg_id),
                        Some(&rid),
                        conv.completeness,
                        msg.updated.quality,
                        None,
                        "updated_revision",
                        item_ordinal,
                        now,
                    )?;
                }
                (Some(in_t), Some(cur_t)) if in_t < cur_t => {
                    // Older package: NEVER roll back current! Preserve unseen older text as history.
                    let already_archived: i64 = tx
                        .query_row(
                            "SELECT COUNT(*) FROM message_revisions
                             WHERE msg = ?1 AND content_hash = ?2",
                            params![db_msg_id, &incoming_hash],
                            |row| row.get(0),
                        )
                        .map_err(|e| CoreError::from_sqlite(&e, "check_old_rev_exists"))?;
                    if already_archived == 0 {
                        let rid = insert_revision_and_blocks(
                            tx,
                            db_msg_id,
                            max_seq + 1,
                            "history",
                            msg,
                            now,
                        )?;
                        push_warning(warnings, "older_snapshot_preserved_as_history");
                        record_provenance_and_item(
                            tx,
                            run_id,
                            &conv_id,
                            Some(db_msg_id),
                            Some(&rid),
                            conv.completeness,
                            msg.updated.quality,
                            Some("older_snapshot_preserved_as_history"),
                            "archived_history",
                            item_ordinal,
                            now,
                        )?;
                    } else {
                        counters.skipped_messages += 1;
                    }
                }
                _ => {
                    // Incomparable or equal message timestamps with different content: deduplicated conflict.
                    let dup_conflict: i64 = tx
                        .query_row(
                            "SELECT COUNT(*) FROM message_revisions
                             WHERE msg = ?1 AND state = 'conflict' AND content_hash = ?2",
                            params![db_msg_id, &incoming_hash],
                            |row| row.get(0),
                        )
                        .map_err(|e| CoreError::from_sqlite(&e, "check_dup_conflict"))?;
                    if dup_conflict == 0 {
                        let rid = insert_revision_and_blocks(
                            tx,
                            db_msg_id,
                            max_seq + 1,
                            "conflict",
                            msg,
                            now,
                        )?;
                        counters.conflict_revisions += 1;
                        conv_changed = true;
                        push_warning(warnings, "revision_timestamp_conflict");
                        record_provenance_and_item(
                            tx,
                            run_id,
                            &conv_id,
                            Some(db_msg_id),
                            Some(&rid),
                            conv.completeness,
                            msg.updated.quality,
                            Some("revision_timestamp_conflict"),
                            "conflict_revision",
                            item_ordinal,
                            now,
                        )?;
                    } else {
                        counters.skipped_messages += 1;
                    }
                }
            }
        }
    }

    // 5. Update conversation title, updated_at, completeness, and active_node ONLY with
    //    strictly newer (or missing-to-present) reliable source time evidence (B2-04).
    let incoming_active_db = conv
        .active_node_key
        .as_deref()
        .and_then(|k| local_to_db_msg_id.get(k).cloned());

    let has_strictly_newer_conv_time = match (conv.updated.utc_ms, existing.updated_at) {
        (Some(in_t), Some(cur_t)) => in_t > cur_t,
        (Some(_), None) => true,
        _ => false,
    };

    let mut conv_diag_warning: Option<&'static str> = None;

    let chosen_active = if is_new_conv {
        incoming_active_db
    } else if existing.active_node.is_none() {
        // Filling an empty active_node is allowed.
        incoming_active_db
    } else if has_strictly_newer_conv_time {
        incoming_active_db.or(existing.active_node.clone())
    } else {
        // B2-04: Missing, equal, or older conversation time MUST NOT switch a trusted active_node!
        if incoming_active_db.is_some() && incoming_active_db != existing.active_node {
            push_warning(warnings, "active_node_preserved_without_newer_time");
            conv_diag_warning = Some("active_node_preserved_without_newer_time");
        }
        existing.active_node.clone()
    };

    if is_new_conv {
        if let Some(ref active_id) = chosen_active {
            tx.execute(
                "UPDATE conversations SET active_node = ?1 WHERE id = ?2",
                params![active_id, &conv_id],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "set_initial_active_node"))?;
        }
        counters.inserted_conversations += 1;
        record_provenance_and_item(
            tx,
            run_id,
            &conv_id,
            None,
            None,
            conv.completeness,
            conv.updated.quality,
            conv.warnings.first().map(String::as_str),
            "inserted_conversation",
            item_ordinal,
            now,
        )?;
    } else {
        let merged_completeness = merge_completeness(&existing.completeness, conv.completeness);
        let chosen_title = if existing.title.trim().is_empty() || has_strictly_newer_conv_time {
            &conv.title
        } else {
            if !conv.title.trim().is_empty() && conv.title != existing.title {
                push_warning(warnings, "conversation_title_preserved_without_newer_time");
                conv_diag_warning =
                    conv_diag_warning.or(Some("conversation_title_preserved_without_newer_time"));
            }
            &existing.title
        };

        if has_strictly_newer_conv_time {
            tx.execute(
                "UPDATE conversations
                 SET title = ?1,
                     updated_at = ?2,
                     time_precision = ?3,
                     source_date = ?4,
                     last_seen_at = ?5,
                     completeness = ?6,
                     active_node = ?7
                 WHERE id = ?8",
                params![
                    chosen_title,
                    conv.updated.utc_ms,
                    conv.updated.precision.as_str(),
                    conv.updated.source_date.as_deref(),
                    now,
                    merged_completeness,
                    chosen_active.as_deref(),
                    &conv_id
                ],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "update_conversation_metadata"))?;
        } else {
            tx.execute(
                "UPDATE conversations
                 SET title = ?1,
                     last_seen_at = ?2,
                     completeness = ?3,
                     active_node = ?4
                 WHERE id = ?5",
                params![
                    chosen_title,
                    now,
                    merged_completeness,
                    chosen_active.as_deref(),
                    &conv_id
                ],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "touch_existing_conversation"))?;
        }

        if *chosen_title != existing.title {
            search::reindex_conversation_title_tx(tx, &conv_id, &existing.title, chosen_title)?;
        }

        if conv_changed {
            counters.updated_conversations += 1;
        } else {
            counters.skipped_conversations += 1;
        }
    }

    // 6. Recompute `messages.active` along verified `chosen_active` path.
    recompute_active_branch(tx, &conv_id, chosen_active.as_deref())?;

    if !is_new_conv {
        let _ = source_kind;
        record_provenance_and_item(
            tx,
            run_id,
            &conv_id,
            None,
            None,
            conv.completeness,
            conv.updated.quality,
            conv_diag_warning.or_else(|| conv.warnings.first().map(String::as_str)),
            if conv_changed {
                "updated_conversation"
            } else {
                "skipped_conversation"
            },
            item_ordinal,
            now,
        )?;
    }

    Ok(())
}

/// Extracts reliable revision timestamp strictly from the message itself (B2-03).
/// NEVER substitutes `conv.updated_at` caused by unrelated messages.
fn effective_msg_updated_ts(msg: &CanonicalMessage) -> Option<(i64, TimePrecision)> {
    if let Some(t) = msg.updated.utc_ms {
        Some((t, msg.updated.precision))
    } else {
        msg.created.utc_ms.map(|t| (t, msg.created.precision))
    }
}

fn merge_completeness(existing: &str, incoming: Completeness) -> &'static str {
    if existing == "full" || incoming == Completeness::Full {
        "full"
    } else if existing == "partial" || incoming == Completeness::Partial {
        "partial"
    } else {
        "unknown"
    }
}

fn insert_revision_and_blocks(
    tx: &Transaction<'_>,
    msg_id: &str,
    seq: i64,
    state: &str,
    msg: &CanonicalMessage,
    observed_at: i64,
) -> Result<String, CoreError> {
    let rev_id = Uuid::new_v4().to_string();
    let content_hash = compute_blocks_hash(&msg.blocks);
    let (source_updated, precision) = match effective_msg_updated_ts(msg) {
        Some((t, prec)) => (Some(t), prec),
        None => (None, TimePrecision::Unknown),
    };

    tx.execute(
        "INSERT INTO message_revisions(
            id, msg, seq, content_hash, observed_at, source_updated_at,
            time_precision, state, status
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            &rev_id,
            msg_id,
            seq,
            &content_hash,
            observed_at,
            source_updated,
            precision.as_str(),
            state,
            &msg.status
        ],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "insert_message_revision"))?;

    for (ord, block) in msg.blocks.iter().enumerate() {
        tx.execute(
            "INSERT INTO content_blocks(
                rev, ord, kind, body, language, mime_type, source_type,
                visibility, searchable, availability, schema_version, metadata_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11)",
            params![
                &rev_id,
                ord as i64,
                &block.kind,
                block.body.as_deref(),
                block.language.as_deref(),
                block.mime_type.as_deref(),
                block.source_type.as_deref(),
                block.visibility.as_str(),
                i64::from(block.searchable),
                block.availability.as_str(),
                &block.metadata_json
            ],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "insert_content_block"))?;
    }

    Ok(rev_id)
}

#[allow(clippy::too_many_arguments)]
fn record_provenance_and_item(
    tx: &Transaction<'_>,
    run_id: &str,
    conv_id: &str,
    msg_id: Option<&str>,
    rev_id: Option<&str>,
    completeness: Completeness,
    time_quality: crate::domain::TimeQuality,
    warning_code: Option<&str>,
    action: &str,
    item_ordinal: &mut i64,
    observed_at: i64,
) -> Result<(), CoreError> {
    tx.execute(
        "INSERT INTO source_provenance(
            run, conv, msg, rev, observed_at, completeness, time_quality, warning_code
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            run_id,
            conv_id,
            msg_id,
            rev_id,
            observed_at,
            completeness.as_str(),
            time_quality.as_str(),
            warning_code
        ],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "insert_source_provenance"))?;

    let ord = *item_ordinal;
    *item_ordinal += 1;
    tx.execute(
        "INSERT INTO import_items(run, ordinal, conv, msg, rev, action, error_code)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![run_id, ord, conv_id, msg_id, rev_id, action, warning_code],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "insert_import_item"))?;

    Ok(())
}

fn recompute_active_branch(
    tx: &Transaction<'_>,
    conv_id: &str,
    active_node: Option<&str>,
) -> Result<(), CoreError> {
    let Some(leaf) = active_node else {
        tx.execute(
            "UPDATE messages SET active = NULL WHERE conv = ?1",
            params![conv_id],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "clear_active_branch"))?;
        return Ok(());
    };

    let mut parent_map: HashMap<String, Option<String>> = HashMap::new();
    {
        let mut stmt = tx
            .prepare("SELECT id, parent_id FROM messages WHERE conv = ?1")
            .map_err(|e| CoreError::from_sqlite(&e, "prepare_active_walk"))?;
        let rows = stmt
            .query_map(params![conv_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(|e| CoreError::from_sqlite(&e, "query_active_walk"))?;
        for r in rows {
            let (id, pid) = r.map_err(|e| CoreError::from_sqlite(&e, "read_active_walk"))?;
            parent_map.insert(id, pid);
        }
    }

    if !parent_map.contains_key(leaf) {
        return Err(CoreError::OwnershipViolation(
            "active_node does not belong to conversation",
        ));
    }

    let mut active_set: HashSet<String> = HashSet::new();
    let mut cur: Option<String> = Some(leaf.to_string());
    while let Some(id) = cur {
        if !active_set.insert(id.clone()) {
            return Err(CoreError::CycleDetected);
        }
        cur = parent_map.get(&id).cloned().flatten();
    }

    tx.execute(
        "UPDATE messages SET active = 0 WHERE conv = ?1",
        params![conv_id],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "reset_active_branch"))?;

    for id in active_set {
        tx.execute(
            "UPDATE messages SET active = 1 WHERE id = ?1 AND conv = ?2",
            params![&id, conv_id],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "set_active_branch_node"))?;
    }

    Ok(())
}

fn hex_prefix(bytes: &[u8], max_bytes: usize) -> String {
    let take = bytes.len().min(max_bytes);
    let mut out = String::with_capacity(take * 2);
    for b in &bytes[..take] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn b2_05_source_file_changed_between_batches_reports_partial_and_recovers_on_retry() {
        let dir = TempDir::new().expect("tempdir");
        let mut vault = Vault::open(dir.path().join("vault")).expect("open vault");
        let scope = vault
            .create_account_scope("chatgpt", "源变化部分提交测试", None)
            .expect("scope");

        let src_path = dir.path().join("mutable_export.json");
        let fixture = fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join("tests/fixtures/chatgpt/export_v2_incremental.json"),
        )
        .expect("read fixture");
        fs::write(&src_path, &fixture).expect("write mutable copy");

        let mut opts = FileImportOptions::for_scope(&scope.id);
        opts.limits.max_batch_conversations = 1;

        // Mutate source file immediately after batch 0 commits (before batch 1 executes).
        let err = vault
            .ingest_file_with_batch_hook(&src_path, &opts, |batch_idx| {
                if batch_idx == 0 {
                    let mut f = fs::OpenOptions::new()
                        .append(true)
                        .open(&src_path)
                        .expect("open for append");
                    f.write_all(b"\n ").expect("append whitespace");
                    f.sync_all().expect("sync");
                }
            })
            .expect_err("source change between batches must fail");

        match err {
            CoreError::PartialImportFailure {
                run_id,
                status,
                committed_conversations,
                failed_at_conversation,
                reason,
            } => {
                assert_eq!(status, ImportRunStatus::Partial);
                assert_eq!(committed_conversations, 1);
                assert_eq!(failed_at_conversation, 1);
                assert!(matches!(*reason, CoreError::SourceFileChanged));

                let (db_status, db_cp): (String, i64) = vault
                    .conn()
                    .query_row(
                        "SELECT status, checkpoint FROM import_runs WHERE id = ?1",
                        params![&run_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .expect("read import_run");
                assert_eq!(db_status, "partial");
                assert_eq!(db_cp, 1);
            }
            other => panic!("expected PartialImportFailure(SourceFileChanged), got {other:?}"),
        }

        let conv_count_after_partial: i64 = vault
            .conn()
            .query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))
            .expect("count convs");
        assert_eq!(conv_count_after_partial, 1);

        // Retry on the stabilized file completes remaining 2 conversations without duplicating batch 0.
        let retry = vault
            .ingest_file(&src_path, &FileImportOptions::for_scope(&scope.id))
            .expect("retry after source change");
        assert_eq!(retry.status, ImportRunStatus::Committed);
        assert!(!retry.fast_skipped);
        assert_eq!(retry.skipped_conversations, 1);
        assert_eq!(retry.inserted_conversations, 2);

        let final_convs: i64 = vault
            .conn()
            .query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))
            .expect("count final convs");
        assert_eq!(final_convs, 3);
    }
}
