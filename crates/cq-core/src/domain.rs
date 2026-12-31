//! Canonical domain types, experimental disclosure metadata, and sanitized errors.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use thiserror::Error;

/// Exact Chinese notice when synthetic fixture tests are still pending (CONFIRM_V01 §3 / B1-06).
pub const EXPERIMENTAL_PENDING_NOTICE_ZH: &str =
    "实验性导入 · 合成样本待测试，尚未验证真实平台导出文件。";

/// Exact English notice when synthetic fixture tests are still pending (CONFIRM_V01 §3 / B1-06).
pub const EXPERIMENTAL_PENDING_NOTICE_EN: &str =
    "Experimental import · Synthetic fixture tests pending. Real platform exports have not been verified.";

/// Exact Chinese notice when some platforms passed synthetic tests and others are pending.
pub const EXPERIMENTAL_PARTIAL_NOTICE_ZH: &str =
    "实验性导入 · 部分平台仅经合成样本测试，其余平台待测试，均尚未验证真实平台导出文件。";

/// Exact English notice when some platforms passed synthetic tests and others are pending.
pub const EXPERIMENTAL_PARTIAL_NOTICE_EN: &str =
    "Experimental import · Some platforms passed synthetic fixture tests while others remain pending. Real platform exports have not been verified.";

/// Exact Chinese experimental notice once synthetic tests have passed (CONFIRM_V01 §3).
pub const EXPERIMENTAL_NOTICE_ZH: &str =
    "实验性导入 · 仅经合成样本测试，尚未验证真实平台导出文件。";

/// Exact English experimental notice once synthetic tests have passed (CONFIRM_V01 §3).
pub const EXPERIMENTAL_NOTICE_EN: &str =
    "Experimental import · Tested with synthetic fixtures only. Real platform exports have not been verified.";

/// Exact Chinese notice once ChatGPT is real-export verified while DeepSeek/Claude stay synthetic-only.
pub const EXPERIMENTAL_MIXED_NOTICE_ZH: &str =
    "实验性导入 · ChatGPT 已通过真实官方导出验证（2026-12-31）；DeepSeek 与 Claude 仅经合成样本测试，尚未验证真实导出文件。";

/// Exact English notice once ChatGPT is real-export verified while DeepSeek/Claude stay synthetic-only.
pub const EXPERIMENTAL_MIXED_NOTICE_EN: &str =
    "Experimental import · ChatGPT verified against a real official export (2026-12-31); DeepSeek and Claude tested with synthetic fixtures only, real exports not yet verified.";

/// Exact Chinese per-platform notice for the real-export-verified ChatGPT adapter.
pub const CHATGPT_REAL_NOTICE_ZH: &str =
    "实验性导入 · ChatGPT 已通过真实官方导出验证（2026-12-31，267 条对话 / 28,508 条消息）；两期增量（S4）尚未验证。";

/// Exact English per-platform notice for the real-export-verified ChatGPT adapter.
pub const CHATGPT_REAL_NOTICE_EN: &str =
    "Experimental import · ChatGPT verified against a real official export (2026-12-31, 267 conversations / 28,508 messages); two-period incremental updates (S4) not yet verified.";

/// Plaintext local vault & backup warning strings (CONFIRM_V01 §2 & FRAMEWORK_V2 §8).
pub const PLAINTEXT_BACKUP_WARNING_ZH: &str =
    "本备份为明文 SQLite 快照，不包含身份密钥，依赖操作系统账号权限与磁盘加密（FileVault / BitLocker）。";

pub const PLAINTEXT_BACKUP_WARNING_EN: &str =
    "This backup is a plaintext SQLite snapshot excluding the vault identity key; rely on OS account permissions and disk encryption (FileVault / BitLocker).";

/// Sanitized core error type.
///
/// By policy (FRAMEWORK_V2 §8 & Appendix B), error messages never include raw
/// conversation content, titles, search terms, credentials, or personal paths.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("vault is currently locked by another active writer")]
    VaultLocked,

    #[error("symlink path rejected for vault security")]
    SymlinkRejected,

    #[error("vault directory contains unrecognized files and was left untouched")]
    UnrecognizedVaultDirectory,

    #[error("unsupported future database schema version {found} (supported <= {supported})")]
    UnsupportedFutureSchema { found: u32, supported: u32 },

    #[error("schema integrity check failed: {0}")]
    SchemaIntegrityMismatch(&'static str),

    #[error("required SQLite FTS5 capability unavailable: {0}")]
    Fts5Unavailable(&'static str),

    #[error("invalid input: {0}")]
    InvalidInput(&'static str),

    #[error("account scope identity already exists for this platform")]
    AccountScopeConflict,

    #[error("record not found: {0}")]
    NotFound(&'static str),

    #[error("unsupported or unrecognized input format: {0}")]
    UnsupportedFormat(&'static str),

    #[error("input exceeded security or resource limit: {0}")]
    SecurityLimitExceeded(&'static str),

    #[error("malformed input: {0}")]
    MalformedInput(&'static str),

    #[error("source file changed during import; please re-validate and retry")]
    SourceFileChanged,

    #[error("message graph cycle detected and rejected")]
    CycleDetected,

    #[error("cross-scope or cross-conversation ownership violation: {0}")]
    OwnershipViolation(&'static str),

    #[error("import interrupted after committing {committed_conversations} conversations")]
    Interrupted {
        run_id: String,
        committed_conversations: usize,
    },

    #[error("import partially failed (status={status:?}) after committing {committed_conversations} conversations at index {failed_at_conversation}: {reason}")]
    PartialImportFailure {
        run_id: String,
        status: ImportRunStatus,
        committed_conversations: usize,
        failed_at_conversation: usize,
        reason: Box<CoreError>,
    },

    #[error("vault identity key is unavailable or mismatched; strong account binding disabled")]
    IdentityKeyUnavailable,

    #[error("legacy unkeyed account tag detected; explicit user reconfirmation required before upgrading")]
    LegacyAccountTagReconfirmationRequired,

    #[error("search query limit exceeded: {0}")]
    QueryLimitExceeded(&'static str),

    #[error("search cursor is stale because the archive changed; please refresh results")]
    StaleSearchCursor,

    #[error("real user imports cannot target an isolated demo scope")]
    DemoScopeViolation,

    #[error("backup package is invalid or corrupt: {0}")]
    BackupCorrupt(&'static str),

    #[error("target file already exists; refusing to overwrite")]
    FileAlreadyExists,

    #[error("conversation has multiple candidate branches without a known active path; select a branch leaf before exporting ({candidate_count} candidates)")]
    BranchSelectionRequired { candidate_count: usize },

    #[error("event_id already committed with a different payload checksum")]
    EventPayloadMismatch,

    #[error("outer transport event_id does not match inner payload event_id")]
    EventIdMismatch,

    #[error("database error during {context} (sqlite code: {code:?})")]
    Database {
        code: Option<i32>,
        context: &'static str,
    },

    #[error("filesystem error during {context} (kind: {kind:?})")]
    Io {
        kind: std::io::ErrorKind,
        context: &'static str,
    },
}

impl CoreError {
    pub fn from_sqlite(err: &rusqlite::Error, context: &'static str) -> Self {
        let code = match err {
            rusqlite::Error::SqliteFailure(ffi_err, _) => Some(ffi_err.extended_code),
            _ => None,
        };
        Self::Database { code, context }
    }

    pub fn from_io(err: &std::io::Error, context: &'static str) -> Self {
        Self::Io {
            kind: err.kind(),
            context,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationKind {
    Thread,
    ActivityStream,
    Fragment,
    Document,
}

impl ConversationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Thread => "thread",
            Self::ActivityStream => "activity_stream",
            Self::Fragment => "fragment",
            Self::Document => "document",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Completeness {
    Full,
    Partial,
    Unknown,
}

impl Completeness {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Partial => "partial",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimePrecision {
    Ms,
    S,
    Day,
    Unknown,
}

impl TimePrecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ms => "ms",
            Self::S => "s",
            Self::Day => "day",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeQuality {
    Exact,
    Approximate,
    Unknown,
}

impl TimeQuality {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Approximate => "approximate",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityQuality {
    Native,
    Derived,
    Unknown,
}

impl IdentityQuality {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Derived => "derived",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionState {
    Current,
    History,
    Conflict,
}

impl RevisionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::History => "history",
            Self::Conflict => "conflict",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockVisibility {
    Normal,
    Collapsed,
    Restricted,
}

impl BlockVisibility {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Collapsed => "collapsed",
            Self::Restricted => "restricted",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockAvailability {
    Full,
    Partial,
    Missing,
    Reference,
}

impl BlockAvailability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Partial => "partial",
            Self::Missing => "missing",
            Self::Reference => "reference",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportRunStatus {
    Queued,
    Running,
    Committed,
    Partial,
    Failed,
    Cancelled,
    Interrupted,
    Undone,
}

impl ImportRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Committed => "committed",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Undone => "undone",
        }
    }
}

/// Machine-readable experimental disclosure metadata (CONFIRM_V01 §3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExperimentalDisclosure {
    pub status: String,
    pub evidence: String,
    pub real_export_verified: bool,
    pub synthetic_tested: bool,
    pub is_demo: bool,
    pub notice_zh: String,
    pub notice_en: String,
}

impl ExperimentalDisclosure {
    /// Disclosure used before synthetic fixture tests for a platform have passed.
    pub fn pending_synthetic(is_demo: bool) -> Self {
        Self {
            status: "experimental".to_string(),
            evidence: "pending_synthetic".to_string(),
            real_export_verified: false,
            synthetic_tested: false,
            is_demo,
            notice_zh: EXPERIMENTAL_PENDING_NOTICE_ZH.to_string(),
            notice_en: EXPERIMENTAL_PENDING_NOTICE_EN.to_string(),
        }
    }

    /// Disclosure for the ChatGPT adapter after real official-export verification
    /// (2026-12-31). Demo data stays synthetic-only: the demo archive is synthetic
    /// fixtures, never a real export.
    pub fn chatgpt_real_export_verified(is_demo: bool) -> Self {
        if is_demo {
            return Self::synthetic_only(true);
        }
        Self {
            status: "experimental".to_string(),
            evidence: "real_export_verified".to_string(),
            real_export_verified: true,
            synthetic_tested: true,
            is_demo: false,
            notice_zh: CHATGPT_REAL_NOTICE_ZH.to_string(),
            notice_en: CHATGPT_REAL_NOTICE_EN.to_string(),
        }
    }

    /// Disclosure used only after a platform's synthetic fixture tests have passed.
    pub fn synthetic_only(is_demo: bool) -> Self {
        Self {
            status: "experimental".to_string(),
            evidence: "synthetic_only".to_string(),
            real_export_verified: false,
            synthetic_tested: true,
            is_demo,
            notice_zh: EXPERIMENTAL_NOTICE_ZH.to_string(),
            notice_en: EXPERIMENTAL_NOTICE_EN.to_string(),
        }
    }
}

/// Per-platform experimental import verification status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformImportReadiness {
    pub platform: String,
    pub display_name: String,
    pub disclosure: ExperimentalDisclosure,
}

/// Aggregate synthetic verification state across planned experimental platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportReadinessState {
    Pending,
    PartialSyntheticTested,
    AllSyntheticTested,
}

/// Authoritative experimental import readiness summary shared from `cq-core` to UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReadinessSummary {
    pub state: ImportReadinessState,
    pub tested_platforms: Vec<String>,
    pub pending_platforms: Vec<String>,
    pub headline_zh: String,
    pub headline_en: String,
    pub platforms: Vec<PlatformImportReadiness>,
}

impl ImportReadinessSummary {
    pub fn from_platforms(platforms: Vec<PlatformImportReadiness>) -> Self {
        let mut tested_platforms = Vec::new();
        let mut pending_platforms = Vec::new();
        for item in &platforms {
            if item.disclosure.synthetic_tested {
                tested_platforms.push(item.platform.clone());
            } else {
                pending_platforms.push(item.platform.clone());
            }
        }

        let any_real_verified = platforms.iter().any(|p| p.disclosure.real_export_verified);
        let (state, headline_zh, headline_en) = if any_real_verified && pending_platforms.is_empty()
        {
            (
                ImportReadinessState::AllSyntheticTested,
                EXPERIMENTAL_MIXED_NOTICE_ZH,
                EXPERIMENTAL_MIXED_NOTICE_EN,
            )
        } else if !tested_platforms.is_empty() && pending_platforms.is_empty() {
            (
                ImportReadinessState::AllSyntheticTested,
                EXPERIMENTAL_NOTICE_ZH,
                EXPERIMENTAL_NOTICE_EN,
            )
        } else if !tested_platforms.is_empty() {
            (
                ImportReadinessState::PartialSyntheticTested,
                EXPERIMENTAL_PARTIAL_NOTICE_ZH,
                EXPERIMENTAL_PARTIAL_NOTICE_EN,
            )
        } else {
            (
                ImportReadinessState::Pending,
                EXPERIMENTAL_PENDING_NOTICE_ZH,
                EXPERIMENTAL_PENDING_NOTICE_EN,
            )
        };

        Self {
            state,
            tested_platforms,
            pending_platforms,
            headline_zh: headline_zh.to_string(),
            headline_en: headline_en.to_string(),
            platforms,
        }
    }

    /// Batch 1 default: storage foundation only; no platform adapters or fixtures tested yet.
    pub fn batch1_default() -> Self {
        Self::from_platforms(vec![
            PlatformImportReadiness {
                platform: "chatgpt".to_string(),
                display_name: "ChatGPT".to_string(),
                disclosure: ExperimentalDisclosure::pending_synthetic(false),
            },
            PlatformImportReadiness {
                platform: "deepseek".to_string(),
                display_name: "DeepSeek".to_string(),
                disclosure: ExperimentalDisclosure::pending_synthetic(false),
            },
            PlatformImportReadiness {
                platform: "claude".to_string(),
                display_name: "Claude".to_string(),
                disclosure: ExperimentalDisclosure::pending_synthetic(false),
            },
        ])
    }

    /// Current readiness: ChatGPT verified against a real official export
    /// (2026-12-31); DeepSeek and Claude verified against synthetic fixtures only.
    pub fn batch2_synthetic_verified() -> Self {
        Self::from_platforms(vec![
            PlatformImportReadiness {
                platform: "chatgpt".to_string(),
                display_name: "ChatGPT".to_string(),
                disclosure: ExperimentalDisclosure::chatgpt_real_export_verified(false),
            },
            PlatformImportReadiness {
                platform: "deepseek".to_string(),
                display_name: "DeepSeek".to_string(),
                disclosure: ExperimentalDisclosure::synthetic_only(false),
            },
            PlatformImportReadiness {
                platform: "claude".to_string(),
                display_name: "Claude".to_string(),
                disclosure: ExperimentalDisclosure::synthetic_only(false),
            },
        ])
    }
}

/// Resource and security bounds for streaming ingestion (FRAMEWORK_V2 §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestLimits {
    pub max_zip_entries: usize,
    pub max_total_uncompressed_bytes: u64,
    pub max_compression_ratio: u64,
    pub max_json_depth: usize,
    pub max_block_bytes: usize,
    pub max_conversation_bytes: u64,
    pub max_batch_conversations: usize,
    pub max_batch_payload_bytes: usize,
    pub max_inline_base64_bytes: usize,
}

impl Default for IngestLimits {
    fn default() -> Self {
        Self {
            max_zip_entries: 50_000,
            max_total_uncompressed_bytes: 2 * 1024 * 1024 * 1024, // 2 GiB
            max_compression_ratio: 100,
            max_json_depth: 128,
            max_block_bytes: 8 * 1024 * 1024,         // 8 MiB
            max_conversation_bytes: 64 * 1024 * 1024, // 64 MiB
            max_batch_conversations: 100,
            max_batch_payload_bytes: 8 * 1024 * 1024, // 8 MiB
            max_inline_base64_bytes: 16 * 1024,       // 16 KiB
        }
    }
}

/// Three manual paste modes preserving structure honestly without guessing roles (V2 Appendix A).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualPasteMode {
    Fragment,
    Qa,
    Document,
}

/// Request for user-initiated manual paste archival.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualPasteRequest {
    pub scope_id: String,
    pub platform: String,
    pub mode: ManualPasteMode,
    pub title: Option<String>,
    /// Primary content for `Fragment` or `Document`, or user question for `Qa`.
    pub text: String,
    /// Assistant reply required when `mode == ManualPasteMode::Qa`.
    pub answer_text: Option<String>,
    pub source_url: Option<String>,
    pub is_demo: bool,
}

/// Source configuration for the per-vault secret key used to key strong account HMAC tags (B2-07).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityKeySource {
    /// Default: store per-vault secret key in a sibling private directory outside `vault_dir` and SQLite.
    DefaultSiblingDir,
    /// Store/load per-vault secret key in an explicit external private directory.
    PrivateKeyDir(PathBuf),
    /// Key store explicitly unavailable (e.g., locked OS keystore or restored plaintext backup without key).
    Unavailable,
}

/// Options controlling file import execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileImportOptions {
    pub scope_id: String,
    /// Optional user-specified platform label (required for TXT/MD; validated for ZIP/JSON).
    pub explicit_platform: Option<String>,
    /// Optional title override (used for TXT/MD single-document imports).
    pub title_override: Option<String>,
    /// Marks demo archive data separately from real user files (CONFIRM_V01 §3).
    pub is_demo: bool,
    /// Allows whole-package fast-skip on identical re-import when safe.
    pub allow_fast_skip: bool,
    /// Explicit user confirmation to upgrade a matched legacy unkeyed account tag to keyed HMAC (B2-07).
    pub confirm_legacy_tag_upgrade: bool,
    /// Optional cryptographic SHA-256 hex digest bound from `preview_file_import` (B3-02).
    /// When set, commit MUST reject with `SourceFileChanged` before any DB write if the file differs.
    pub expected_source_sha256: Option<String>,
    /// Security and memory budgets.
    pub limits: IngestLimits,
    /// Deterministic test hook: interrupts cleanly after committing `N` batches.
    pub interrupt_after_batches: Option<usize>,
}

impl FileImportOptions {
    pub fn for_scope(scope_id: impl Into<String>) -> Self {
        Self {
            scope_id: scope_id.into(),
            explicit_platform: None,
            title_override: None,
            is_demo: false,
            allow_fast_skip: true,
            confirm_legacy_tag_upgrade: false,
            expected_source_sha256: None,
            limits: IngestLimits::default(),
            interrupt_after_batches: None,
        }
    }
}

/// Non-mutating import preview shown to users before commit (FRAMEWORK_V2 §5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportPreview {
    pub detected_platform: String,
    pub adapter_id: String,
    pub adapter_version: String,
    pub source_kind: String,
    pub disclosure: Option<ExperimentalDisclosure>,
    pub is_demo: bool,
    pub conversation_count: usize,
    pub message_count: usize,
    pub has_strong_account_tag: bool,
    pub scope_conflict: bool,
    /// Lowercase hex SHA-256 of the exact validated source bytes bound to this preview (B3-02).
    pub source_sha256: String,
    pub warning_codes: Vec<String>,
}

/// Detailed auditable import report returned after commit or partial interruption.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub run_id: String,
    pub status: ImportRunStatus,
    pub platform: String,
    pub adapter_id: String,
    pub adapter_version: String,
    pub source_kind: String,
    pub disclosure: Option<ExperimentalDisclosure>,
    pub is_demo: bool,
    pub fast_skipped: bool,
    pub committed_conversations: usize,
    pub inserted_conversations: usize,
    pub updated_conversations: usize,
    pub skipped_conversations: usize,
    pub inserted_messages: usize,
    pub updated_messages: usize,
    pub conflict_revisions: usize,
    pub skipped_messages: usize,
    /// Maximum estimated conversation payload bytes held simultaneously in a commit batch (B2-06).
    pub peak_retained_batch_bytes: usize,
    pub warning_codes: Vec<String>,
}

/// Account isolation boundary within a vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountScope {
    pub id: String,
    pub platform: String,
    pub display_name: String,
    pub has_account_tag: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Verified FTS5 runtime and schema capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FtsCapabilities {
    pub fts5_enabled: bool,
    pub fts5_secure_delete: bool,
    pub index_version: u32,
    pub tokenizer_version: String,
    pub normalization_version: String,
    pub index_status: String,
}

/// Non-sensitive vault health snapshot returned to thin shells (no paths or PII).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultHealth {
    pub vault_id: String,
    pub schema_version: u32,
    pub sqlite_version: String,
    pub journal_mode: String,
    pub foreign_keys_enabled: bool,
    pub secure_delete_enabled: bool,
    pub single_writer_locked: bool,
    pub identity_key_available: bool,
    pub plaintext_storage_notice: bool,
    pub import_readiness: ImportReadinessSummary,
    pub fts: FtsCapabilities,
    pub scope_count: i64,
    pub conversation_count: i64,
    pub message_count: i64,
}

/// Sort mode for cross-platform search results (FRAMEWORK_V2 §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SearchSort {
    #[default]
    Relevance,
    Newest,
    Oldest,
}

/// Execution strategy used to produce a search response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchScanMode {
    FtsIndex,
    ControlledScan,
    EmptyQuery,
}

/// Typed search request with filters, sorting, and snapshot-bound cursor pagination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    pub query: String,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub scope_ids: Vec<String>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub favorites_only: bool,
    #[serde(default = "default_true")]
    pub include_archived: bool,
    #[serde(default)]
    pub time_from_ms: Option<i64>,
    #[serde(default)]
    pub time_to_ms: Option<i64>,
    #[serde(default)]
    pub unknown_time_only: bool,
    #[serde(default)]
    pub sort: SearchSort,
    #[serde(default = "default_search_limit")]
    pub limit: usize,
    #[serde(default)]
    pub cursor: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_search_limit() -> usize {
    20
}

impl SearchQuery {
    pub fn simple(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            platforms: Vec::new(),
            scope_ids: Vec::new(),
            roles: Vec::new(),
            favorites_only: false,
            include_archived: true,
            time_from_ms: None,
            time_to_ms: None,
            unknown_time_only: false,
            sort: SearchSort::Relevance,
            limit: 20,
            cursor: None,
        }
    }
}

/// UTF-16 half-open highlight interval anchored to a deterministic safe render text node ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightRange {
    pub node_id: String,
    pub start_utf16: usize,
    pub end_utf16: usize,
}

/// Conversation-aggregated search hit item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub conv_id: String,
    pub scope_id: String,
    pub platform: String,
    pub is_demo: bool,
    pub title: String,
    pub title_highlights: Vec<HighlightRange>,
    pub best_msg_id: Option<String>,
    pub best_role: Option<String>,
    pub best_branch_active: Option<bool>,
    pub snippet_text: String,
    pub snippet_highlights: Vec<HighlightRange>,
    pub hit_count: usize,
    pub rank_tier: u8,
    pub completeness: String,
    pub updated_at: Option<i64>,
    pub created_at: Option<i64>,
    pub time_precision: String,
    pub source_date: Option<String>,
    pub favorite: bool,
    pub archived: bool,
}

/// Paginated search response with scan telemetry and snapshot-bound cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResponse {
    pub hits: Vec<SearchHit>,
    pub total_conversations: usize,
    pub next_cursor: Option<String>,
    pub scan_mode: SearchScanMode,
    pub scan_truncated: bool,
    pub scanned_docs: usize,
    pub elapsed_ms: u64,
    pub index_generation: String,
}

/// Inline text styling for safe Markdown text nodes (zero raw HTML).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InlineStyle {
    Plain,
    Strong,
    Emphasis,
    Code,
}

/// Safe leaf text span rendered purely as a React text node (never `innerHTML`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderTextSpan {
    pub node_id: String,
    pub text: String,
    pub style: InlineStyle,
    pub href: Option<String>,
}

/// Safe block-level render element parsed strictly from whitelisted Markdown constructs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RenderElement {
    Paragraph {
        spans: Vec<RenderTextSpan>,
    },
    Heading {
        level: u8,
        spans: Vec<RenderTextSpan>,
    },
    CodeBlock {
        node_id: String,
        language: Option<String>,
        code: String,
    },
    List {
        ordered: bool,
        items: Vec<Vec<RenderTextSpan>>,
    },
    Blockquote {
        spans: Vec<RenderTextSpan>,
    },
    Table {
        headers: Vec<Vec<RenderTextSpan>>,
        rows: Vec<Vec<Vec<RenderTextSpan>>>,
    },
    RemoteImagePlaceholder {
        node_id: String,
        alt: String,
        host_hint: Option<String>,
    },
}

/// Safe rendered representation of one persisted `content_blocks` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedContentBlock {
    pub rev_id: String,
    pub ord: i64,
    pub kind: String,
    pub language: Option<String>,
    pub visibility: String,
    pub availability: String,
    pub searchable: bool,
    pub title: Option<String>,
    pub truncated: bool,
    pub total_chars: usize,
    pub preview_start_char: usize,
    pub preview_end_char: usize,
    pub has_prev_chunk: bool,
    pub has_next_chunk: bool,
    pub elements: Vec<RenderElement>,
    pub highlights: Vec<HighlightRange>,
}

/// Single message inside an anchored context window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowMessage {
    pub id: String,
    pub parent_id: Option<String>,
    pub path_index: usize,
    pub role: String,
    pub structural: bool,
    pub active: Option<bool>,
    pub model: Option<String>,
    pub created_at: Option<i64>,
    pub time_precision: String,
    pub source_date: Option<String>,
    pub revision_id: Option<String>,
    pub revision_count: usize,
    pub sibling_count: usize,
    pub missing_attachment_count: usize,
    pub has_unknown_blocks: bool,
    pub total_blocks: usize,
    pub block_start_index: usize,
    pub block_end_index: usize,
    pub prev_block_cursor: Option<usize>,
    pub next_block_cursor: Option<usize>,
    pub omitted_block_count: usize,
    pub blocks: Vec<RenderedContentBlock>,
    pub is_anchor: bool,
    pub match_count: usize,
}

/// Direction for resuming paginated `content_blocks` of a single message (B3-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BlockPageDirection {
    #[default]
    Forward,
    Backward,
}

/// Request to fetch a budget-bounded page of blocks for a message with >1 MiB rendered blocks (B3-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageBlocksPageRequest {
    pub conv_id: String,
    pub msg_id: String,
    /// 0-based index cursor: inclusive start for `Forward`, exclusive end for `Backward`.
    pub cursor: usize,
    #[serde(default)]
    pub direction: BlockPageDirection,
    #[serde(default)]
    pub highlight_query: Option<String>,
}

/// Budget-bounded page of rendered blocks for a single message (`<= 1 MiB` full JSON) (B3-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageBlocksPageResponse {
    pub conv_id: String,
    pub msg_id: String,
    pub revision_id: Option<String>,
    pub total_blocks: usize,
    pub block_start_index: usize,
    pub block_end_index: usize,
    pub prev_block_cursor: Option<usize>,
    pub next_block_cursor: Option<usize>,
    pub omitted_block_count: usize,
    pub budget_truncated: bool,
    pub match_count: usize,
    pub blocks: Vec<RenderedContentBlock>,
}

/// Request for anchored conversation message window loading (FRAMEWORK_V2 §6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageWindowRequest {
    pub conv_id: String,
    #[serde(default)]
    pub anchor_msg_id: Option<String>,
    #[serde(default = "default_window_side")]
    pub before: usize,
    #[serde(default = "default_window_side")]
    pub after: usize,
    #[serde(default)]
    pub highlight_query: Option<String>,
}

fn default_window_side() -> usize {
    20
}

/// Response for anchored conversation reading, supporting inactive branches & >128 KiB chunk previews.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageWindowResponse {
    pub conv_id: String,
    pub scope_id: String,
    pub platform: String,
    pub is_demo: bool,
    pub title: String,
    pub source_url: Option<String>,
    pub completeness: String,
    pub favorite: bool,
    pub archived: bool,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
    pub time_precision: String,
    pub source_date: Option<String>,
    pub last_seen_at: i64,
    pub total_visible_messages: usize,
    pub total_path_messages: usize,
    pub missing_attachment_count: usize,
    pub has_unknown_blocks: bool,
    pub has_other_branches: bool,
    pub active_path_unknown: bool,
    pub viewing_inactive_branch: bool,
    pub window_start_index: usize,
    pub window_end_index: usize,
    pub prev_anchor_msg_id: Option<String>,
    pub next_anchor_msg_id: Option<String>,
    pub budget_truncated: bool,
    pub in_conv_matched_msg_ids: Vec<String>,
    pub messages: Vec<WindowMessage>,
}

/// Chunked expansion response for >128 KiB content blocks along character boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockChunkResponse {
    pub rev_id: String,
    pub ord: i64,
    pub start_char: usize,
    pub end_char: usize,
    pub total_chars: usize,
    pub has_prev: bool,
    pub has_more: bool,
    pub text: String,
}

/// Copy format for complete message copying (never truncated preview).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyFormat {
    Plain,
    Markdown,
}

/// Summary row for browsing archived conversations when search query is empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationSummary {
    pub conv_id: String,
    pub scope_id: String,
    pub platform: String,
    pub is_demo: bool,
    pub title: String,
    pub completeness: String,
    pub message_count: usize,
    pub updated_at: Option<i64>,
    pub created_at: Option<i64>,
    pub time_precision: String,
    pub source_date: Option<String>,
    pub favorite: bool,
    pub archived: bool,
}

/// Request to list conversations with filters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ConversationListRequest {
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub scope_ids: Vec<String>,
    #[serde(default)]
    pub favorites_only: bool,
    #[serde(default = "default_true")]
    pub include_archived: bool,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
}

/// Paginated conversation list response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationListResponse {
    pub conversations: Vec<ConversationSummary>,
    pub total_count: usize,
}

/// Account scope view enriched with demo isolation marker and conversation count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountScopeView {
    pub id: String,
    pub platform: String,
    pub display_name: String,
    pub has_account_tag: bool,
    pub is_demo: bool,
    pub conversation_count: usize,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Result of loading the isolated 3-platform synthetic demo archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DemoLoadResult {
    pub already_loaded: bool,
    pub disclosure: ExperimentalDisclosure,
    pub demo_scope_ids: Vec<String>,
    pub reports: Vec<ImportReport>,
}

/// Result of clearing the isolated demo archive without touching personal data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DemoClearResult {
    pub removed_scopes: usize,
    pub removed_conversations: usize,
    pub removed_messages: usize,
}

// ============================================================================
// Batch 4: Export, Deletion with Re-import Protection, Backup & Restore DTOs
// ============================================================================

/// Supported single-conversation Markdown export flavors (FRAMEWORK_V2 §9, CONFIRM_V01 §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Markdown,
    ObsidianMarkdown,
}

/// Request to export a single conversation to a sanitized Markdown file inside `output_dir`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportMarkdownRequest {
    pub conv_id: String,
    pub output_dir: String,
    pub format: ExportFormat,
    #[serde(default)]
    pub include_reasoning: bool,
    /// Optional explicit branch leaf message ID (required when `active_node` is unknown and
    /// multiple mutually exclusive candidate branches exist, B4-04).
    #[serde(default)]
    pub branch_leaf_msg_id: Option<String>,
}

/// Candidate branch leaf surfaced when selecting a specific conversation path to export (B4-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportBranchCandidate {
    pub leaf_msg_id: String,
    pub is_active: bool,
    pub message_count: usize,
    pub leaf_role: String,
    pub leaf_model: Option<String>,
    pub leaf_created_at: Option<i64>,
    pub leaf_time_precision: String,
    pub leaf_source_date: Option<String>,
    pub preview_text: String,
}

/// Branch selection metadata for a conversation prior to Markdown export (B4-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportBranchOptions {
    pub conv_id: String,
    pub active_node: Option<String>,
    pub requires_branch_selection: bool,
    pub candidates: Vec<ExportBranchCandidate>,
}

/// Detailed export receipt returned after atomic non-overwriting file write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportReport {
    pub conv_id: String,
    pub format: ExportFormat,
    pub file_name: String,
    pub output_path: String,
    pub bytes_written: usize,
    pub message_count: usize,
    pub block_count: usize,
    pub omissions: Vec<String>,
    pub sanitization_notes: Vec<String>,
    pub plaintext_export_notice: bool,
}

/// Non-mutating impact preview shown before permanently deleting a conversation (FRAMEWORK_V2 §8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteConversationPreview {
    pub conv_id: String,
    pub scope_id: String,
    pub platform: String,
    pub title: String,
    pub is_demo: bool,
    pub message_count: usize,
    pub revision_count: usize,
    pub block_count: usize,
    pub missing_attachment_count: usize,
    pub has_reliable_source_id: bool,
    pub identity_key_available: bool,
    pub can_block_reimport: bool,
    pub reliable_id_count: usize,
}

/// Request to permanently delete a conversation with optional keyed re-import blocking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteConversationRequest {
    pub conv_id: String,
    /// When true, records keyed HMAC-SHA256 deletion markers for all reliable native IDs/aliases.
    #[serde(default)]
    pub block_reimport: bool,
}

/// Result of permanent single-conversation deletion including FTS5 secure-delete & WAL status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteConversationReport {
    pub conv_id: String,
    pub scope_id: String,
    pub deleted_messages: usize,
    pub deleted_revisions: usize,
    pub markers_written: usize,
    pub reimport_blocked: bool,
    pub wal_truncated: bool,
    pub wal_cleanup_pending: bool,
    pub warning_codes: Vec<String>,
}

/// Per-scope summary of active keyed re-import deletion markers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeDeletionMarkerSummary {
    pub scope_id: String,
    pub platform: String,
    pub display_name: String,
    pub marker_count: usize,
}

/// Auditable record counts stored in backup manifests and verified during restore (FRAMEWORK_V2 §8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultRecordCounts {
    pub scopes: usize,
    pub conversations: usize,
    pub messages: usize,
    pub revisions: usize,
    pub branches: usize,
    pub favorites: usize,
    pub deletion_markers: usize,
}

/// Self-describing manifest embedded inside every manual plaintext backup ZIP (`manifest.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
    pub format: String,
    pub created_at_ms: i64,
    pub app_version: String,
    pub schema_version: u32,
    pub min_compatible_schema: u32,
    pub vault_id: String,
    pub plaintext_backup: bool,
    pub includes_identity_key: bool,
    pub plaintext_warning_zh: String,
    pub plaintext_warning_en: String,
    pub counts: VaultRecordCounts,
    pub db_file: String,
    pub db_size_bytes: u64,
    pub db_sha256: String,
}

/// Receipt returned after creating a verified, consistent manual backup package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupReport {
    pub backup_path: String,
    pub file_name: String,
    pub package_size_bytes: u64,
    pub package_sha256: String,
    pub manifest: BackupManifest,
}

/// Non-mutating verification preview of a backup package prior to restore (FRAMEWORK_V2 §8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestorePreview {
    pub backup_sha256: String,
    pub manifest: BackupManifest,
    pub current_counts: VaultRecordCounts,
    pub same_vault_id: bool,
    pub current_deletion_markers_count: usize,
    /// Count of post-backup account scopes that will be carried over cleanly to preserve markers (B4-03).
    pub preserved_scopes_to_carry_over: usize,
    /// Count of active markers that cannot be safely preserved due to scope identity conflict (B4-03).
    pub unpreservable_deletion_markers_count: usize,
    pub identity_key_warning: bool,
    pub may_resurrect_deleted_conversations: bool,
    pub fts_rebuild_will_run: bool,
    pub plaintext_backup_warning_zh: String,
    pub plaintext_backup_warning_en: String,
}

/// Options governing verified restore execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOptions {
    /// Default `true` (FRAMEWORK_V2 §8): keep active deletion markers from the current same-vault DB.
    pub preserve_current_deletion_markers: bool,
    /// Optional cryptographic SHA-256 hex digest bound from `preview_restore_backup`.
    pub expected_backup_sha256: Option<String>,
    /// Optional directory where the mandatory automatic pre-restore backup ZIP is written.
    pub pre_restore_backup_dir: Option<PathBuf>,
    /// Deterministic test hook simulating an atomic-swap verification error to assert rollback.
    pub fail_swap_for_test: bool,
    /// Deterministic test hook simulating a WAL checkpoint failure before swap (B4-01).
    #[doc(hidden)]
    pub fail_checkpoint_for_test: bool,
    /// Deterministic test hook simulating an abrupt crash between the two DB renames (B4-01).
    #[doc(hidden)]
    pub crash_between_renames_for_test: bool,
}

impl Default for RestoreOptions {
    fn default() -> Self {
        Self {
            preserve_current_deletion_markers: true,
            expected_backup_sha256: None,
            pre_restore_backup_dir: None,
            fail_swap_for_test: false,
            fail_checkpoint_for_test: false,
            crash_between_renames_for_test: false,
        }
    }
}

/// Receipt returned after verified atomic restore succeeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReport {
    pub restored_vault_id: String,
    pub pre_restore_backup_path: String,
    pub counts: VaultRecordCounts,
    pub preserved_deletion_markers: usize,
    pub fts_rebuilt: bool,
    pub identity_key_available: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_readiness_handles_pending_partial_and_all_tested_states() {
        // 1. All pending (Batch 1 state).
        let pending = ImportReadinessSummary::batch1_default();
        assert_eq!(pending.state, ImportReadinessState::Pending);
        assert!(pending.tested_platforms.is_empty());
        assert_eq!(
            pending.pending_platforms,
            vec!["chatgpt", "deepseek", "claude"]
        );
        assert_eq!(pending.headline_zh, EXPERIMENTAL_PENDING_NOTICE_ZH);
        assert_eq!(pending.headline_en, EXPERIMENTAL_PENDING_NOTICE_EN);
        assert!(pending
            .platforms
            .iter()
            .all(|p| !p.disclosure.real_export_verified && !p.disclosure.synthetic_tested));

        // 2. Partial synthetic tested.
        let partial = ImportReadinessSummary::from_platforms(vec![
            PlatformImportReadiness {
                platform: "chatgpt".to_string(),
                display_name: "ChatGPT".to_string(),
                disclosure: ExperimentalDisclosure::synthetic_only(false),
            },
            PlatformImportReadiness {
                platform: "deepseek".to_string(),
                display_name: "DeepSeek".to_string(),
                disclosure: ExperimentalDisclosure::pending_synthetic(false),
            },
            PlatformImportReadiness {
                platform: "claude".to_string(),
                display_name: "Claude".to_string(),
                disclosure: ExperimentalDisclosure::pending_synthetic(false),
            },
        ]);
        assert_eq!(partial.state, ImportReadinessState::PartialSyntheticTested);
        assert_eq!(partial.tested_platforms, vec!["chatgpt"]);
        assert_eq!(partial.pending_platforms, vec!["deepseek", "claude"]);
        assert_eq!(partial.headline_zh, EXPERIMENTAL_PARTIAL_NOTICE_ZH);

        // 3. All synthetic tested.
        let all_tested = ImportReadinessSummary::from_platforms(vec![
            PlatformImportReadiness {
                platform: "chatgpt".to_string(),
                display_name: "ChatGPT".to_string(),
                disclosure: ExperimentalDisclosure::synthetic_only(false),
            },
            PlatformImportReadiness {
                platform: "deepseek".to_string(),
                display_name: "DeepSeek".to_string(),
                disclosure: ExperimentalDisclosure::synthetic_only(false),
            },
            PlatformImportReadiness {
                platform: "claude".to_string(),
                display_name: "Claude".to_string(),
                disclosure: ExperimentalDisclosure::synthetic_only(false),
            },
        ]);
        assert_eq!(all_tested.state, ImportReadinessState::AllSyntheticTested);
        assert_eq!(
            all_tested.tested_platforms,
            vec!["chatgpt", "deepseek", "claude"]
        );
        assert!(all_tested.pending_platforms.is_empty());
        assert_eq!(all_tested.headline_zh, EXPERIMENTAL_NOTICE_ZH);
        assert_eq!(all_tested.headline_en, EXPERIMENTAL_NOTICE_EN);
        assert!(all_tested
            .platforms
            .iter()
            .all(|p| p.disclosure.status == "experimental"
                && p.disclosure.evidence == "synthetic_only"
                && !p.disclosure.real_export_verified));
    }
}
