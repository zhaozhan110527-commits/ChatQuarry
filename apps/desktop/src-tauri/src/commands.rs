//! Allowlisted, typed Tauri IPC commands bridging React WebView to `cq-core`.
//!
//! Security boundaries (FRAMEWORK_V2 §7):
//! - Frontend NEVER accesses SQLite, raw filesystem, shell, or arbitrary URLs directly.
//! - File imports use short-lived backend-scoped `ImportFileHandle` tokens validated on every call.
//! - Errors returned over IPC are strictly sanitized (zero personal paths, titles, emails, or content)
//!   while preserving structured fields for `PartialImportFailure` and `LegacyAccountTagReconfirmationRequired`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::ipc_server::LocalIpcServer;

use cq_core::adapters;
use cq_core::domain::{
    AccountScope, AccountScopeView, BackupReport, BlockChunkResponse, ConversationListRequest,
    ConversationListResponse, CopyFormat, CoreError, DeleteConversationPreview,
    DeleteConversationReport, DeleteConversationRequest, DemoClearResult, DemoLoadResult,
    ExportBranchOptions, ExportMarkdownRequest, ExportReport, FileImportOptions, ImportPreview,
    ImportReport, ImportRunStatus, IngestLimits, ManualPasteRequest, MessageBlocksPageRequest,
    MessageBlocksPageResponse, MessageWindowRequest, MessageWindowResponse, RestoreOptions,
    RestorePreview, RestoreReport, ScopeDeletionMarkerSummary, SearchQuery, SearchResponse,
    VaultHealth,
};
use cq_core::storage::Vault;
use serde::{Deserialize, Serialize};
use tauri::State;

const STAGED_HANDLE_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_STAGED_HANDLES: usize = 32;

/// Optional structured partial-failure / interruption details boxed to keep `CommandError` compact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialFailureDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_status: Option<ImportRunStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committed_conversations: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_at_conversation: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

/// Structured, sanitized IPC error payload returned to the React shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandError {
    pub code: String,
    pub message: String,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub details: Option<Box<PartialFailureDetails>>,
}

impl CommandError {
    pub fn simple(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    pub fn from_core(err: CoreError) -> Self {
        match err {
            CoreError::PartialImportFailure {
                run_id,
                status,
                committed_conversations,
                failed_at_conversation,
                reason,
            } => {
                let reason_code = core_error_code(&reason).to_string();
                let msg = format!(
                    "partial import failure after {committed_conversations} conversations at index {failed_at_conversation} ({reason_code})"
                );
                Self {
                    code: "partial_import_failure".to_string(),
                    message: msg,
                    details: Some(Box::new(PartialFailureDetails {
                        run_id: Some(run_id),
                        run_status: Some(status),
                        committed_conversations: Some(committed_conversations),
                        failed_at_conversation: Some(failed_at_conversation),
                        reason_code: Some(reason_code),
                    })),
                }
            }
            CoreError::Interrupted {
                run_id,
                committed_conversations,
            } => Self {
                code: "import_interrupted".to_string(),
                message: format!(
                    "import interrupted after {committed_conversations} conversations"
                ),
                details: Some(Box::new(PartialFailureDetails {
                    run_id: Some(run_id),
                    run_status: Some(ImportRunStatus::Interrupted),
                    committed_conversations: Some(committed_conversations),
                    failed_at_conversation: None,
                    reason_code: None,
                })),
            },
            other => {
                let code = core_error_code(&other).to_string();
                let message = other.to_string();
                Self::simple(code, message)
            }
        }
    }
}

fn core_error_code(err: &CoreError) -> &'static str {
    match err {
        CoreError::VaultLocked => "vault_locked",
        CoreError::UnsupportedFutureSchema { .. } => "unsupported_future_schema",
        CoreError::SchemaIntegrityMismatch(_) => "schema_integrity_mismatch",
        CoreError::UnrecognizedVaultDirectory => "unrecognized_vault_directory",
        CoreError::SymlinkRejected => "symlink_rejected",
        CoreError::Fts5Unavailable(_) => "fts5_unavailable",
        CoreError::InvalidInput(_) => "invalid_input",
        CoreError::AccountScopeConflict => "account_scope_conflict",
        CoreError::NotFound(_) => "not_found",
        CoreError::UnsupportedFormat(_) => "unsupported_format",
        CoreError::SecurityLimitExceeded(_) => "security_limit_exceeded",
        CoreError::MalformedInput(_) => "malformed_input",
        CoreError::SourceFileChanged => "source_file_changed",
        CoreError::CycleDetected => "cycle_detected",
        CoreError::OwnershipViolation(_) => "ownership_violation",
        CoreError::Interrupted { .. } => "import_interrupted",
        CoreError::PartialImportFailure { .. } => "partial_import_failure",
        CoreError::IdentityKeyUnavailable => "identity_key_unavailable",
        CoreError::LegacyAccountTagReconfirmationRequired => {
            "legacy_account_tag_reconfirmation_required"
        }
        CoreError::QueryLimitExceeded(_) => "query_limit_exceeded",
        CoreError::StaleSearchCursor => "stale_search_cursor",
        CoreError::DemoScopeViolation => "demo_scope_violation",
        CoreError::BackupCorrupt(_) => "backup_corrupt",
        CoreError::FileAlreadyExists => "file_already_exists",
        CoreError::BranchSelectionRequired { .. } => "branch_selection_required",
        CoreError::EventPayloadMismatch => "event_id_payload_mismatch",
        CoreError::EventIdMismatch => "event_id_mismatch",
        CoreError::Database { .. } => "database_error",
        CoreError::Io { .. } => "io_error",
    }
}

enum StagedSource {
    Path(PathBuf),
    TextBytes { file_name: String, bytes: Vec<u8> },
}

struct StagedFileHandle {
    source: StagedSource,
    source_sha256: String,
    scope_id: String,
    explicit_platform: Option<String>,
    title_override: Option<String>,
    created_at: Instant,
}

/// Preview response returning a short-lived backend handle (never exposes full paths on error).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedImportPreview {
    pub handle_id: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub preview: ImportPreview,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PreviewFileRequest {
    pub path: String,
    pub scope_id: String,
    #[serde(default)]
    pub explicit_platform: Option<String>,
    #[serde(default)]
    pub title_override: Option<String>,
    #[serde(default)]
    pub confirm_legacy_tag_upgrade: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PreviewTextBytesRequest {
    pub file_name: String,
    pub bytes: Vec<u8>,
    pub scope_id: String,
    #[serde(default)]
    pub explicit_platform: Option<String>,
    #[serde(default)]
    pub title_override: Option<String>,
    #[serde(default)]
    pub confirm_legacy_tag_upgrade: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CommitFileRequest {
    pub handle_id: String,
    #[serde(default)]
    pub confirm_legacy_tag_upgrade: bool,
}

const MAX_STAGED_RESTORE_HANDLES: usize = 16;

struct StagedRestoreHandle {
    backup_path: PathBuf,
    backup_sha256: String,
    created_at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedRestorePreview {
    pub handle_id: String,
    pub file_name: String,
    pub preview: RestorePreview,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ConfirmDeleteConversationRequest {
    pub conv_id: String,
    #[serde(default = "default_true")]
    pub block_reimport: bool,
    pub user_confirmed: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CommitRestoreRequest {
    pub handle_id: String,
    #[serde(default = "default_true")]
    pub preserve_current_deletion_markers: bool,
    pub user_confirmed: bool,
}

fn default_true() -> bool {
    true
}

pub(crate) enum VaultSlot {
    Open(Vault),
    Closed,
    Failed(CommandError),
}

pub struct AppState {
    vault: Arc<Mutex<VaultSlot>>,
    staged_handles: Mutex<HashMap<String, StagedFileHandle>>,
    staged_restore_handles: Mutex<HashMap<String, StagedRestoreHandle>>,
    ipc_server: Mutex<Option<LocalIpcServer>>,
    #[cfg_attr(not(test), allow(dead_code))]
    ipc_status: String,
}

impl AppState {
    pub fn open_at(vault_dir: PathBuf) -> Self {
        let mut opened_ok = false;
        let slot = match Vault::open(&vault_dir) {
            Ok(mut vault) => {
                // B3-01: Upgrade/rebuild drifted or historical unindexed vaults automatically on open.
                // If rebuild fails, keep the vault open in `rebuild_required` canonical-fallback mode so
                // reading, searching, and explicit retry remain available.
                if vault.needs_index_rebuild().unwrap_or(false) {
                    let _ = vault.rebuild_search_index();
                }
                opened_ok = true;
                VaultSlot::Open(vault)
            }
            Err(err) => VaultSlot::Failed(CommandError::from_core(err)),
        };
        let vault_arc = Arc::new(Mutex::new(slot));
        let (ipc_server, ipc_status) = if opened_ok {
            match cq_protocol::runtime_dir_for_vault(&vault_dir) {
                Ok(rdir) => match LocalIpcServer::start(rdir, Arc::clone(&vault_arc)) {
                    Ok(srv) => (Some(srv), "active".to_string()),
                    Err(err) => (None, format!("error:{}", err.code())),
                },
                Err(err) => (None, format!("error:{}", err.code())),
            }
        } else {
            (None, "disabled".to_string())
        };
        Self {
            vault: vault_arc,
            staged_handles: Mutex::new(HashMap::new()),
            staged_restore_handles: Mutex::new(HashMap::new()),
            ipc_server: Mutex::new(ipc_server),
            ipc_status,
        }
    }

    #[cfg(test)]
    pub fn ipc_runtime_dir(&self) -> Option<PathBuf> {
        self.ipc_server
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.runtime_dir().clone()))
    }

    #[cfg(test)]
    pub fn ipc_status(&self) -> &str {
        &self.ipc_status
    }

    pub fn rebuild_search_index(&self) -> Result<usize, CommandError> {
        self.with_vault_mut(|v| v.rebuild_search_index())
    }

    pub fn failed(err: CommandError) -> Self {
        Self {
            vault: Arc::new(Mutex::new(VaultSlot::Failed(err))),
            staged_handles: Mutex::new(HashMap::new()),
            staged_restore_handles: Mutex::new(HashMap::new()),
            ipc_server: Mutex::new(None),
            ipc_status: "disabled".to_string(),
        }
    }

    fn with_vault<T, F>(&self, f: F) -> Result<T, CommandError>
    where
        F: FnOnce(&Vault) -> Result<T, CoreError>,
    {
        let guard = self
            .vault
            .lock()
            .map_err(|_| CommandError::simple("lock_poisoned", "vault state lock poisoned"))?;
        match &*guard {
            VaultSlot::Open(vault) => f(vault).map_err(CommandError::from_core),
            VaultSlot::Closed => Err(CommandError::simple("vault_closed", "vault is closed")),
            VaultSlot::Failed(err) => Err(err.clone()),
        }
    }

    fn with_vault_mut<T, F>(&self, f: F) -> Result<T, CommandError>
    where
        F: FnOnce(&mut Vault) -> Result<T, CoreError>,
    {
        let mut guard = self
            .vault
            .lock()
            .map_err(|_| CommandError::simple("lock_poisoned", "vault state lock poisoned"))?;
        match &mut *guard {
            VaultSlot::Open(vault) => f(vault).map_err(CommandError::from_core),
            VaultSlot::Closed => Err(CommandError::simple("vault_closed", "vault is closed")),
            VaultSlot::Failed(err) => Err(err.clone()),
        }
    }

    pub fn health(&self) -> Result<VaultHealth, CommandError> {
        self.with_vault(|v| v.health())
    }

    pub fn list_account_scopes(&self) -> Result<Vec<AccountScopeView>, CommandError> {
        self.with_vault(|v| v.list_account_scope_views())
    }

    pub fn create_account_scope(
        &self,
        platform: &str,
        display_name: &str,
    ) -> Result<AccountScope, CommandError> {
        self.with_vault_mut(|v| v.create_account_scope(platform, display_name, None))
    }

    pub fn preview_import_file(
        &self,
        req: PreviewFileRequest,
    ) -> Result<StagedImportPreview, CommandError> {
        let trimmed_path = req.path.trim();
        if trimmed_path.is_empty() {
            return Err(CommandError::simple(
                "invalid_input",
                "file path must not be empty",
            ));
        }
        let path = PathBuf::from(trimmed_path);
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| CommandError::from_core(CoreError::from_io(&e, "stat_stage_file")))?;
        if meta.file_type().is_symlink() {
            return Err(CommandError::from_core(CoreError::SymlinkRejected));
        }
        if !meta.file_type().is_file() {
            return Err(CommandError::from_core(CoreError::InvalidInput(
                "import path must be a regular file",
            )));
        }

        let mut opts = FileImportOptions::for_scope(&req.scope_id);
        opts.explicit_platform = req
            .explicit_platform
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        opts.title_override = req
            .title_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        opts.confirm_legacy_tag_upgrade = req.confirm_legacy_tag_upgrade;
        opts.is_demo = false; // Real user files are NEVER marked as demo data.

        let preview = self.with_vault(|v| v.preview_file_import(&path, &opts))?;
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("import-file")
            .to_string();

        let handle_id = cq_core::new_opaque_id();
        let staged = StagedFileHandle {
            source: StagedSource::Path(path),
            source_sha256: preview.source_sha256.clone(),
            scope_id: req.scope_id,
            explicit_platform: opts.explicit_platform,
            title_override: opts.title_override,
            created_at: Instant::now(),
        };

        self.insert_staged_handle(handle_id.clone(), staged)?;

        Ok(StagedImportPreview {
            handle_id,
            file_name,
            size_bytes: meta.len(),
            preview,
        })
    }

    /// Previews a user-selected `.txt` / `.md` file's raw bytes through the unified file-import
    /// validation, scope check, SHA-256 fingerprint, and single-use handle flow (B3-05).
    pub fn preview_import_text_bytes(
        &self,
        req: PreviewTextBytesRequest,
    ) -> Result<StagedImportPreview, CommandError> {
        let limits = IngestLimits::default();
        let max_bytes = adapters::manual::text_file_max_bytes(&limits);
        if req.bytes.len() > max_bytes {
            return Err(CommandError::from_core(CoreError::SecurityLimitExceeded(
                "text file exceeds single block byte limit",
            )));
        }

        let clean_name = Path::new(req.file_name.trim())
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if clean_name.is_empty() {
            return Err(CommandError::simple(
                "invalid_input",
                "file name must not be empty",
            ));
        }
        let ext = Path::new(&clean_name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "txt" | "md" | "markdown") {
            return Err(CommandError::from_core(CoreError::UnsupportedFormat(
                "only .txt, .md, and .markdown files are supported by text byte preview",
            )));
        }

        let mut opts = FileImportOptions::for_scope(&req.scope_id);
        opts.explicit_platform = req
            .explicit_platform
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        opts.title_override = req
            .title_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        opts.confirm_legacy_tag_upgrade = req.confirm_legacy_tag_upgrade;
        opts.is_demo = false;

        let size_bytes = req.bytes.len() as u64;
        let preview =
            self.with_vault(|v| v.preview_text_bytes_import(&clean_name, &req.bytes, &opts))?;

        let handle_id = cq_core::new_opaque_id();
        let staged = StagedFileHandle {
            source: StagedSource::TextBytes {
                file_name: clean_name.clone(),
                bytes: req.bytes,
            },
            source_sha256: preview.source_sha256.clone(),
            scope_id: req.scope_id,
            explicit_platform: opts.explicit_platform,
            title_override: opts.title_override,
            created_at: Instant::now(),
        };

        self.insert_staged_handle(handle_id.clone(), staged)?;

        Ok(StagedImportPreview {
            handle_id,
            file_name: clean_name,
            size_bytes,
            preview,
        })
    }

    fn insert_staged_handle(
        &self,
        handle_id: String,
        staged: StagedFileHandle,
    ) -> Result<(), CommandError> {
        let mut handles = self
            .staged_handles
            .lock()
            .map_err(|_| CommandError::simple("lock_poisoned", "staged handle lock poisoned"))?;
        prune_expired_handles(&mut handles);
        // Cap simultaneous in-memory byte handles to bound RAM.
        if matches!(staged.source, StagedSource::TextBytes { .. }) {
            let text_handles: Vec<(String, Instant)> = handles
                .iter()
                .filter(|(_, h)| matches!(h.source, StagedSource::TextBytes { .. }))
                .map(|(k, h)| (k.clone(), h.created_at))
                .collect();
            if text_handles.len() >= 4 {
                if let Some((oldest_k, _)) = text_handles.into_iter().min_by_key(|(_, t)| *t) {
                    handles.remove(&oldest_k);
                }
            }
        }
        if handles.len() >= MAX_STAGED_HANDLES {
            if let Some(oldest_key) = handles
                .iter()
                .min_by_key(|(_, h)| h.created_at)
                .map(|(k, _)| k.clone())
            {
                handles.remove(&oldest_key);
            }
        }
        handles.insert(handle_id, staged);
        Ok(())
    }

    pub fn commit_import_file(&self, req: CommitFileRequest) -> Result<ImportReport, CommandError> {
        let handle = {
            let mut handles = self.staged_handles.lock().map_err(|_| {
                CommandError::simple("lock_poisoned", "staged handle lock poisoned")
            })?;
            prune_expired_handles(&mut handles);
            handles.remove(req.handle_id.trim()).ok_or_else(|| {
                CommandError::simple(
                    "handle_expired",
                    "staged import handle is invalid or expired; please preview the file again",
                )
            })?
        };

        let mut opts = FileImportOptions::for_scope(&handle.scope_id);
        opts.explicit_platform = handle.explicit_platform.clone();
        opts.title_override = handle.title_override.clone();
        opts.confirm_legacy_tag_upgrade = req.confirm_legacy_tag_upgrade;
        opts.expected_source_sha256 = Some(handle.source_sha256.clone());
        opts.is_demo = false;

        let res = match &handle.source {
            StagedSource::Path(path) => self.with_vault_mut(|v| v.ingest_file(path, &opts)),
            StagedSource::TextBytes { file_name, bytes } => {
                self.with_vault_mut(|v| v.ingest_text_bytes(file_name, bytes, &opts))
            }
        };
        if let Err(ref err) = res {
            // Retain handle ONLY when user explicitly needs to confirm legacy tag upgrade;
            // any content change (`source_file_changed`) or other error invalidates the handle permanently (B3-02).
            if err.code == "legacy_account_tag_reconfirmation_required" {
                if let Ok(mut handles) = self.staged_handles.lock() {
                    handles.insert(req.handle_id, handle);
                }
            }
        }
        res
    }

    pub fn discard_staged_handle(&self, handle_id: &str) -> Result<(), CommandError> {
        let mut handles = self
            .staged_handles
            .lock()
            .map_err(|_| CommandError::simple("lock_poisoned", "staged handle lock poisoned"))?;
        handles.remove(handle_id.trim());
        Ok(())
    }

    pub fn ingest_manual_paste(
        &self,
        mut req: ManualPasteRequest,
    ) -> Result<ImportReport, CommandError> {
        // Real user manual pastes are never flagged as demo data.
        req.is_demo = false;
        self.with_vault_mut(|v| v.ingest_manual(&req, &IngestLimits::default()))
    }

    pub fn load_demo_archive(&self) -> Result<DemoLoadResult, CommandError> {
        self.with_vault_mut(|v| v.load_demo_archive())
    }

    pub fn clear_demo_archive(&self) -> Result<DemoClearResult, CommandError> {
        self.with_vault_mut(|v| v.clear_demo_archive())
    }

    pub fn search_archive(&self, query: SearchQuery) -> Result<SearchResponse, CommandError> {
        self.with_vault(|v| v.search(&query))
    }

    pub fn list_conversations(
        &self,
        req: ConversationListRequest,
    ) -> Result<ConversationListResponse, CommandError> {
        self.with_vault(|v| v.list_conversations(&req))
    }

    pub fn get_messages_window(
        &self,
        req: MessageWindowRequest,
    ) -> Result<MessageWindowResponse, CommandError> {
        self.with_vault(|v| v.get_messages_window(&req))
    }

    pub fn get_message_blocks_page(
        &self,
        req: MessageBlocksPageRequest,
    ) -> Result<MessageBlocksPageResponse, CommandError> {
        self.with_vault(|v| v.get_message_blocks_page(&req))
    }

    pub fn get_block_chunk(
        &self,
        rev_id: &str,
        ord: i64,
        start_char: usize,
        max_chars: usize,
    ) -> Result<BlockChunkResponse, CommandError> {
        self.with_vault(|v| v.get_block_chunk(rev_id, ord, start_char, max_chars))
    }

    pub fn get_message_copy_text(
        &self,
        msg_id: &str,
        format: CopyFormat,
    ) -> Result<String, CommandError> {
        self.with_vault(|v| v.get_message_copy_text(msg_id, format))
    }

    pub fn set_conversation_favorite(
        &self,
        conv_id: &str,
        favorite: bool,
    ) -> Result<bool, CommandError> {
        self.with_vault_mut(|v| v.set_conversation_favorite(conv_id, favorite))
    }

    pub fn list_export_branch_options(
        &self,
        conv_id: &str,
    ) -> Result<ExportBranchOptions, CommandError> {
        self.with_vault(|v| v.list_export_branch_options(conv_id))
    }

    pub fn export_conversation_markdown(
        &self,
        req: ExportMarkdownRequest,
    ) -> Result<ExportReport, CommandError> {
        self.with_vault(|v| v.export_conversation_markdown(&req))
    }

    pub fn preview_delete_conversation(
        &self,
        conv_id: &str,
    ) -> Result<DeleteConversationPreview, CommandError> {
        self.with_vault(|v| v.preview_delete_conversation(conv_id))
    }

    pub fn delete_conversation(
        &self,
        req: ConfirmDeleteConversationRequest,
    ) -> Result<DeleteConversationReport, CommandError> {
        if !req.user_confirmed {
            return Err(CommandError::simple(
                "confirmation_required",
                "explicit user confirmation is required before permanently deleting a conversation",
            ));
        }
        let core_req = DeleteConversationRequest {
            conv_id: req.conv_id,
            block_reimport: req.block_reimport,
        };
        self.with_vault_mut(|v| v.delete_conversation(&core_req))
    }

    pub fn list_deletion_marker_summary(
        &self,
    ) -> Result<Vec<ScopeDeletionMarkerSummary>, CommandError> {
        self.with_vault(|v| v.list_deletion_marker_summary())
    }

    pub fn clear_deletion_markers(
        &self,
        scope_id: &str,
        user_confirmed: bool,
    ) -> Result<usize, CommandError> {
        if !user_confirmed {
            return Err(CommandError::simple(
                "confirmation_required",
                "explicit user confirmation is required before clearing deletion markers",
            ));
        }
        self.with_vault_mut(|v| v.clear_deletion_markers(scope_id))
    }

    pub fn create_backup(&self, dest_path: &str) -> Result<BackupReport, CommandError> {
        let trimmed = dest_path.trim();
        if trimmed.is_empty() {
            return Err(CommandError::simple(
                "invalid_input",
                "backup destination path must not be empty",
            ));
        }
        self.with_vault_mut(|v| v.create_backup(Path::new(trimmed)))
    }

    pub fn preview_restore_backup(&self, path: &str) -> Result<StagedRestorePreview, CommandError> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(CommandError::simple(
                "invalid_input",
                "backup path must not be empty",
            ));
        }
        let backup_path = PathBuf::from(trimmed);
        let preview = self.with_vault(|v| v.preview_restore_backup(&backup_path))?;
        let file_name = backup_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("backup.zip")
            .to_string();

        let handle_id = cq_core::new_opaque_id();
        let staged = StagedRestoreHandle {
            backup_path,
            backup_sha256: preview.backup_sha256.clone(),
            created_at: Instant::now(),
        };
        {
            let mut handles = self.staged_restore_handles.lock().map_err(|_| {
                CommandError::simple("lock_poisoned", "staged restore handle lock poisoned")
            })?;
            prune_expired_restore_handles(&mut handles);
            if handles.len() >= MAX_STAGED_RESTORE_HANDLES {
                if let Some(oldest_k) = handles
                    .iter()
                    .min_by_key(|(_, h)| h.created_at)
                    .map(|(k, _)| k.clone())
                {
                    handles.remove(&oldest_k);
                }
            }
            handles.insert(handle_id.clone(), staged);
        }

        Ok(StagedRestorePreview {
            handle_id,
            file_name,
            preview,
        })
    }

    pub fn commit_restore_backup(
        &self,
        req: CommitRestoreRequest,
    ) -> Result<RestoreReport, CommandError> {
        if !req.user_confirmed {
            return Err(CommandError::simple(
                "confirmation_required",
                "explicit user confirmation is required before restoring a backup",
            ));
        }
        let handle = {
            let mut handles = self.staged_restore_handles.lock().map_err(|_| {
                CommandError::simple("lock_poisoned", "staged restore handle lock poisoned")
            })?;
            prune_expired_restore_handles(&mut handles);
            handles.remove(req.handle_id.trim()).ok_or_else(|| {
                CommandError::simple(
                    "handle_expired",
                    "staged restore handle is invalid or expired; please verify the backup again",
                )
            })?
        };

        let opts = RestoreOptions {
            preserve_current_deletion_markers: req.preserve_current_deletion_markers,
            pre_restore_backup_dir: None,
            expected_backup_sha256: Some(handle.backup_sha256),
            ..RestoreOptions::default()
        };
        let report = self.with_vault_mut(|v| v.restore_from_backup(&handle.backup_path, &opts))?;

        // Invalidate any stale staged import handles from before the restore!
        if let Ok(mut import_handles) = self.staged_handles.lock() {
            import_handles.clear();
        }
        Ok(report)
    }

    pub fn discard_restore_handle(&self, handle_id: &str) -> Result<(), CommandError> {
        let mut handles = self.staged_restore_handles.lock().map_err(|_| {
            CommandError::simple("lock_poisoned", "staged restore handle lock poisoned")
        })?;
        handles.remove(handle_id.trim());
        Ok(())
    }

    pub fn shutdown(&self) {
        if let Ok(mut ipc) = self.ipc_server.lock() {
            if let Some(mut srv) = ipc.take() {
                srv.stop();
            }
        }
        if let Ok(mut handles) = self.staged_handles.lock() {
            handles.clear();
        }
        if let Ok(mut restore_handles) = self.staged_restore_handles.lock() {
            restore_handles.clear();
        }
        if let Ok(mut guard) = self.vault.lock() {
            let previous = std::mem::replace(&mut *guard, VaultSlot::Closed);
            if let VaultSlot::Open(vault) = previous {
                let _ = vault.close();
            }
        }
    }
}

impl Drop for AppState {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn prune_expired_handles(handles: &mut HashMap<String, StagedFileHandle>) {
    let now = Instant::now();
    handles.retain(|_, h| now.duration_since(h.created_at) < STAGED_HANDLE_TTL);
}

fn prune_expired_restore_handles(handles: &mut HashMap<String, StagedRestoreHandle>) {
    let now = Instant::now();
    handles.retain(|_, h| now.duration_since(h.created_at) < STAGED_HANDLE_TTL);
}

/// Validates a user-confirmed external URL strictly (http/https only, no userinfo/control chars).
pub fn validate_external_url_for_open(raw_url: &str) -> Result<String, CommandError> {
    adapters::sanitize_source_url(Some(raw_url)).ok_or_else(|| {
        CommandError::simple(
            "unsafe_url_rejected",
            "only standard http:// or https:// URLs without credentials may be opened",
        )
    })
}

fn open_validated_url_in_os(valid_url: &str) -> Result<(), CommandError> {
    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open").arg(valid_url).status();
    #[cfg(target_os = "windows")]
    let status = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", valid_url])
        .status();
    #[cfg(all(unix, not(target_os = "macos")))]
    let status = std::process::Command::new("xdg-open")
        .arg(valid_url)
        .status();

    match status {
        Ok(s) if s.success() => Ok(()),
        _ => Err(CommandError::simple(
            "open_url_failed",
            "system browser failed to open URL",
        )),
    }
}

#[tauri::command]
pub fn get_vault_health(state: State<'_, AppState>) -> Result<VaultHealth, CommandError> {
    state.health()
}

#[tauri::command]
pub fn list_account_scopes(
    state: State<'_, AppState>,
) -> Result<Vec<AccountScopeView>, CommandError> {
    state.list_account_scopes()
}

#[tauri::command]
pub fn create_account_scope(
    state: State<'_, AppState>,
    platform: String,
    display_name: String,
) -> Result<AccountScope, CommandError> {
    state.create_account_scope(&platform, &display_name)
}

#[tauri::command]
pub fn preview_import_file(
    state: State<'_, AppState>,
    req: PreviewFileRequest,
) -> Result<StagedImportPreview, CommandError> {
    state.preview_import_file(req)
}

#[tauri::command]
pub fn preview_import_text_bytes(
    state: State<'_, AppState>,
    req: PreviewTextBytesRequest,
) -> Result<StagedImportPreview, CommandError> {
    state.preview_import_text_bytes(req)
}

#[tauri::command]
pub fn rebuild_search_index(state: State<'_, AppState>) -> Result<usize, CommandError> {
    state.rebuild_search_index()
}

#[tauri::command]
pub fn commit_import_file(
    state: State<'_, AppState>,
    req: CommitFileRequest,
) -> Result<ImportReport, CommandError> {
    state.commit_import_file(req)
}

#[tauri::command]
pub fn discard_staged_handle(
    state: State<'_, AppState>,
    handle_id: String,
) -> Result<(), CommandError> {
    state.discard_staged_handle(&handle_id)
}

#[tauri::command]
pub fn ingest_manual_paste(
    state: State<'_, AppState>,
    req: ManualPasteRequest,
) -> Result<ImportReport, CommandError> {
    state.ingest_manual_paste(req)
}

#[tauri::command]
pub fn load_demo_archive(state: State<'_, AppState>) -> Result<DemoLoadResult, CommandError> {
    state.load_demo_archive()
}

#[tauri::command]
pub fn clear_demo_archive(state: State<'_, AppState>) -> Result<DemoClearResult, CommandError> {
    state.clear_demo_archive()
}

#[tauri::command]
pub fn search_archive(
    state: State<'_, AppState>,
    query: SearchQuery,
) -> Result<SearchResponse, CommandError> {
    state.search_archive(query)
}

#[tauri::command]
pub fn list_conversations(
    state: State<'_, AppState>,
    req: ConversationListRequest,
) -> Result<ConversationListResponse, CommandError> {
    state.list_conversations(req)
}

#[tauri::command]
pub fn get_messages_window(
    state: State<'_, AppState>,
    req: MessageWindowRequest,
) -> Result<MessageWindowResponse, CommandError> {
    state.get_messages_window(req)
}

#[tauri::command]
pub fn get_message_blocks_page(
    state: State<'_, AppState>,
    req: MessageBlocksPageRequest,
) -> Result<MessageBlocksPageResponse, CommandError> {
    state.get_message_blocks_page(req)
}

#[tauri::command]
pub fn get_block_chunk(
    state: State<'_, AppState>,
    rev_id: String,
    ord: i64,
    start_char: usize,
    max_chars: usize,
) -> Result<BlockChunkResponse, CommandError> {
    state.get_block_chunk(&rev_id, ord, start_char, max_chars)
}

#[tauri::command]
pub fn get_message_copy_text(
    state: State<'_, AppState>,
    msg_id: String,
    format: CopyFormat,
) -> Result<String, CommandError> {
    state.get_message_copy_text(&msg_id, format)
}

#[tauri::command]
pub fn set_conversation_favorite(
    state: State<'_, AppState>,
    conv_id: String,
    favorite: bool,
) -> Result<bool, CommandError> {
    state.set_conversation_favorite(&conv_id, favorite)
}

#[tauri::command]
pub fn list_export_branch_options(
    state: State<'_, AppState>,
    conv_id: String,
) -> Result<ExportBranchOptions, CommandError> {
    state.list_export_branch_options(&conv_id)
}

#[tauri::command]
pub fn export_conversation_markdown(
    state: State<'_, AppState>,
    req: ExportMarkdownRequest,
) -> Result<ExportReport, CommandError> {
    state.export_conversation_markdown(req)
}

#[tauri::command]
pub fn preview_delete_conversation(
    state: State<'_, AppState>,
    conv_id: String,
) -> Result<DeleteConversationPreview, CommandError> {
    state.preview_delete_conversation(&conv_id)
}

#[tauri::command]
pub fn delete_conversation(
    state: State<'_, AppState>,
    req: ConfirmDeleteConversationRequest,
) -> Result<DeleteConversationReport, CommandError> {
    state.delete_conversation(req)
}

#[tauri::command]
pub fn list_deletion_marker_summary(
    state: State<'_, AppState>,
) -> Result<Vec<ScopeDeletionMarkerSummary>, CommandError> {
    state.list_deletion_marker_summary()
}

#[tauri::command]
pub fn clear_deletion_markers(
    state: State<'_, AppState>,
    scope_id: String,
    user_confirmed: bool,
) -> Result<usize, CommandError> {
    state.clear_deletion_markers(&scope_id, user_confirmed)
}

#[tauri::command]
pub fn create_backup(
    state: State<'_, AppState>,
    dest_path: String,
) -> Result<BackupReport, CommandError> {
    state.create_backup(&dest_path)
}

#[tauri::command]
pub fn preview_restore_backup(
    state: State<'_, AppState>,
    path: String,
) -> Result<StagedRestorePreview, CommandError> {
    state.preview_restore_backup(&path)
}

#[tauri::command]
pub fn commit_restore_backup(
    state: State<'_, AppState>,
    req: CommitRestoreRequest,
) -> Result<RestoreReport, CommandError> {
    state.commit_restore_backup(req)
}

#[tauri::command]
pub fn discard_restore_handle(
    state: State<'_, AppState>,
    handle_id: String,
) -> Result<(), CommandError> {
    state.discard_restore_handle(&handle_id)
}

#[tauri::command]
pub fn open_external_url(url: String, user_confirmed: bool) -> Result<(), CommandError> {
    if !user_confirmed {
        return Err(CommandError::simple(
            "confirmation_required",
            "explicit user confirmation is required before opening external URLs",
        ));
    }
    let validated = validate_external_url_for_open(&url)?;
    open_validated_url_in_os(&validated)
}

/// Helper used by tests to inspect whether a path exists safely without bypassing `AppState`.
#[allow(dead_code)]
pub fn _assert_path_is_file(p: &Path) -> bool {
    p.is_file()
}
