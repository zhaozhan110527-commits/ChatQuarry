//! Core local archive engine for ChatQuarry.
//!
//! Provides canonical domain definitions, SQLite Schema v1 storage engine,
//! streaming safety-bounded ingestion pipeline, and platform adapters.

pub mod adapters;
pub mod backup;
pub mod domain;
pub mod export;
pub mod ingest;
pub mod search;
pub mod storage;

use std::path::PathBuf;

use crate::domain::CoreError;

/// Current SQLite schema version (`PRAGMA user_version`).
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// Minimum application schema version compatible with this core build.
pub const MIN_COMPATIBLE_SCHEMA_VERSION: u32 = 1;

/// Current search index structure version.
///
/// Bumped to v2 in Batch 3 when live contentless FTS5 indexing (`search_docs` + `search_fts`)
/// became active, ensuring Batch 1/2 vaults reliably trigger transactional index rebuilds (B3-01).
pub const CURRENT_INDEX_VERSION: u32 = 2;

/// Current search analyzer/tokenizer version.
pub const CURRENT_TOKENIZER_VERSION: &str = "cq-tok-v3";

/// Current text normalization version.
pub const CURRENT_NORMALIZATION_VERSION: &str = "cq-norm-v1";

/// Generates a random opaque UUIDv4 token for short-lived backend handles.
pub fn new_opaque_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Resolves the OS-standard local private directory for the default ChatQuarry vault.
///
/// - macOS: `~/Library/Application Support/ChatQuarry/vault`
/// - Windows: `%LOCALAPPDATA%\ChatQuarry\vault` (never Roaming)
/// - Linux: `$XDG_DATA_HOME/chatquarry/vault` or `~/.local/share/chatquarry/vault`
pub fn default_vault_dir() -> Result<PathBuf, CoreError> {
    let base = directories::BaseDirs::new().ok_or(CoreError::Io {
        kind: std::io::ErrorKind::NotFound,
        context: "resolve_os_local_data_dir",
    })?;

    #[cfg(target_os = "macos")]
    let app_dir = base.data_local_dir().join("ChatQuarry");

    #[cfg(target_os = "windows")]
    let app_dir = base.data_local_dir().join("ChatQuarry");

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let app_dir = base.data_local_dir().join("chatquarry");

    Ok(app_dir.join("vault"))
}
