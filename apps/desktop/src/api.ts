import { invoke } from "@tauri-apps/api/core";
import type { HighlightRange } from "./utils/highlights";
import { parseCommandError } from "./utils/highlights";

export type { CommandError, HighlightRange } from "./utils/highlights";

export interface FtsCapabilities {
  fts5_enabled: boolean;
  fts5_secure_delete: boolean;
  index_version: number;
  tokenizer_version: string;
  normalization_version: string;
  index_status: string;
}

export interface ExperimentalDisclosure {
  status: string;
  evidence: string;
  real_export_verified: boolean;
  synthetic_tested: boolean;
  is_demo: boolean;
  notice_zh: string;
  notice_en: string;
}

export interface PlatformImportReadiness {
  platform: string;
  display_name: string;
  disclosure: ExperimentalDisclosure;
}

export interface ImportReadinessSummary {
  state: "pending" | "partial_synthetic_tested" | "all_synthetic_tested";
  tested_platforms: string[];
  pending_platforms: string[];
  headline_zh: string;
  headline_en: string;
  platforms: PlatformImportReadiness[];
}

export interface VaultHealth {
  vault_id: string;
  schema_version: number;
  sqlite_version: string;
  journal_mode: string;
  foreign_keys_enabled: boolean;
  secure_delete_enabled: boolean;
  single_writer_locked: boolean;
  identity_key_available: boolean;
  plaintext_storage_notice: boolean;
  import_readiness: ImportReadinessSummary;
  fts: FtsCapabilities;
  scope_count: number;
  conversation_count: number;
  message_count: number;
}

export interface AccountScope {
  id: string;
  platform: string;
  display_name: string;
  has_account_tag: boolean;
  created_at: number;
  updated_at: number;
}

export interface AccountScopeView extends AccountScope {
  is_demo: boolean;
  conversation_count: number;
}

export interface ImportPreview {
  detected_platform: string;
  adapter_id: string;
  adapter_version: string;
  source_kind: string;
  disclosure: ExperimentalDisclosure | null;
  is_demo: boolean;
  conversation_count: number;
  message_count: number;
  has_strong_account_tag: boolean;
  scope_conflict: boolean;
  source_sha256: string;
  warning_codes: string[];
}

export interface StagedImportPreview {
  handle_id: string;
  file_name: string;
  size_bytes: number;
  preview: ImportPreview;
}

export interface ImportReport {
  run_id: string;
  status: string;
  platform: string;
  adapter_id: string;
  adapter_version: string;
  source_kind: string;
  disclosure: ExperimentalDisclosure | null;
  is_demo: boolean;
  fast_skipped: boolean;
  committed_conversations: number;
  inserted_conversations: number;
  updated_conversations: number;
  skipped_conversations: number;
  inserted_messages: number;
  updated_messages: number;
  conflict_revisions: number;
  skipped_messages: number;
  peak_retained_batch_bytes: number;
  warning_codes: string[];
}

export type ManualPasteMode = "fragment" | "qa" | "document";

export interface ManualPasteRequest {
  scope_id: string;
  platform: string;
  mode: ManualPasteMode;
  title: string | null;
  text: string;
  answer_text: string | null;
  source_url: string | null;
  is_demo: boolean;
}

export type SearchSort = "relevance" | "newest" | "oldest";

export interface SearchQuery {
  query: string;
  platforms: string[];
  scope_ids: string[];
  roles: string[];
  favorites_only: boolean;
  include_archived: boolean;
  time_from_ms: number | null;
  time_to_ms: number | null;
  unknown_time_only: boolean;
  sort: SearchSort;
  limit: number;
  cursor: string | null;
}

export interface SearchHit {
  conv_id: string;
  scope_id: string;
  platform: string;
  is_demo: boolean;
  title: string;
  title_highlights: HighlightRange[];
  best_msg_id: string | null;
  best_role: string | null;
  best_branch_active: boolean | null;
  snippet_text: string;
  snippet_highlights: HighlightRange[];
  hit_count: number;
  rank_tier: number;
  completeness: string;
  updated_at: number | null;
  created_at: number | null;
  time_precision: string;
  source_date: string | null;
  favorite: boolean;
  archived: boolean;
}

export interface SearchResponse {
  hits: SearchHit[];
  total_conversations: number;
  next_cursor: string | null;
  scan_mode: "fts_index" | "controlled_scan" | "empty_query";
  scan_truncated: boolean;
  scanned_docs: number;
  elapsed_ms: number;
  index_generation: string;
}

export interface ConversationSummary {
  conv_id: string;
  scope_id: string;
  platform: string;
  is_demo: boolean;
  title: string;
  completeness: string;
  message_count: number;
  updated_at: number | null;
  created_at: number | null;
  time_precision: string;
  source_date: string | null;
  favorite: boolean;
  archived: boolean;
}

export interface ConversationListRequest {
  platforms: string[];
  scope_ids: string[];
  favorites_only: boolean;
  include_archived: boolean;
  limit?: number;
  offset?: number;
}

export interface ConversationListResponse {
  conversations: ConversationSummary[];
  total_count: number;
}

export type InlineStyle = "plain" | "strong" | "emphasis" | "code";

export interface RenderTextSpan {
  node_id: string;
  text: string;
  style: InlineStyle;
  href: string | null;
}

export type RenderElement =
  | { type: "paragraph"; spans: RenderTextSpan[] }
  | { type: "heading"; level: number; spans: RenderTextSpan[] }
  | { type: "code_block"; node_id: string; language: string | null; code: string }
  | { type: "list"; ordered: boolean; items: RenderTextSpan[][] }
  | { type: "blockquote"; spans: RenderTextSpan[] }
  | { type: "table"; headers: RenderTextSpan[][]; rows: RenderTextSpan[][][] }
  | { type: "remote_image_placeholder"; node_id: string; alt: string; host_hint: string | null };

export interface RenderedContentBlock {
  rev_id: string;
  ord: number;
  kind: string;
  language: string | null;
  visibility: string;
  availability: string;
  searchable: boolean;
  title: string | null;
  truncated: boolean;
  total_chars: number;
  preview_start_char: number;
  preview_end_char: number;
  has_prev_chunk: boolean;
  has_next_chunk: boolean;
  elements: RenderElement[];
  highlights: HighlightRange[];
}

export interface WindowMessage {
  id: string;
  parent_id: string | null;
  path_index: number;
  role: string;
  structural: boolean;
  active: boolean | null;
  model: string | null;
  created_at: number | null;
  time_precision: string;
  source_date: string | null;
  revision_id: string | null;
  revision_count: number;
  sibling_count: number;
  missing_attachment_count: number;
  has_unknown_blocks: boolean;
  total_blocks: number;
  block_start_index: number;
  block_end_index: number;
  prev_block_cursor: number | null;
  next_block_cursor: number | null;
  omitted_block_count: number;
  blocks: RenderedContentBlock[];
  is_anchor: boolean;
  match_count: number;
}

export type BlockPageDirection = "forward" | "backward";

export interface MessageBlocksPageRequest {
  conv_id: string;
  msg_id: string;
  cursor: number;
  direction: BlockPageDirection;
  highlight_query: string | null;
}

export interface MessageBlocksPageResponse {
  conv_id: string;
  msg_id: string;
  revision_id: string | null;
  total_blocks: number;
  block_start_index: number;
  block_end_index: number;
  prev_block_cursor: number | null;
  next_block_cursor: number | null;
  omitted_block_count: number;
  budget_truncated: boolean;
  match_count: number;
  blocks: RenderedContentBlock[];
}

export interface MessageWindowRequest {
  conv_id: string;
  anchor_msg_id: string | null;
  before: number;
  after: number;
  highlight_query: string | null;
}

export interface MessageWindowResponse {
  conv_id: string;
  scope_id: string;
  platform: string;
  is_demo: boolean;
  title: string;
  source_url: string | null;
  completeness: string;
  favorite: boolean;
  archived: boolean;
  created_at: number | null;
  updated_at: number | null;
  time_precision: string;
  source_date: string | null;
  last_seen_at: number;
  total_visible_messages: number;
  total_path_messages: number;
  missing_attachment_count: number;
  has_unknown_blocks: boolean;
  has_other_branches: boolean;
  active_path_unknown: boolean;
  viewing_inactive_branch: boolean;
  window_start_index: number;
  window_end_index: number;
  prev_anchor_msg_id: string | null;
  next_anchor_msg_id: string | null;
  budget_truncated: boolean;
  in_conv_matched_msg_ids: string[];
  messages: WindowMessage[];
}

export interface BlockChunkResponse {
  rev_id: string;
  ord: number;
  start_char: number;
  end_char: number;
  total_chars: number;
  has_prev: boolean;
  has_more: boolean;
  text: string;
}

export interface DemoLoadResult {
  already_loaded: boolean;
  disclosure: ExperimentalDisclosure;
  demo_scope_ids: string[];
  reports: ImportReport[];
}

export interface DemoClearResult {
  removed_scopes: number;
  removed_conversations: number;
  removed_messages: number;
}

export type ExportFormat = "markdown" | "obsidian_markdown";

export interface ExportMarkdownRequest {
  conv_id: string;
  format: ExportFormat;
  output_dir: string;
  include_reasoning: boolean;
  branch_leaf_msg_id?: string | null;
}

export interface ExportBranchCandidate {
  leaf_msg_id: string;
  is_active: boolean;
  message_count: number;
  leaf_role: string;
  leaf_model: string | null;
  leaf_created_at: number | null;
  leaf_time_precision: string;
  leaf_source_date: string | null;
  preview_text: string;
}

export interface ExportBranchOptions {
  conv_id: string;
  active_node: string | null;
  requires_branch_selection: boolean;
  candidates: ExportBranchCandidate[];
}

export interface ExportReport {
  conv_id: string;
  format: ExportFormat;
  file_name: string;
  output_path: string;
  bytes_written: number;
  message_count: number;
  block_count: number;
  omissions: string[];
  sanitization_notes: string[];
  plaintext_export_notice: boolean;
}

export interface DeleteConversationPreview {
  conv_id: string;
  scope_id: string;
  platform: string;
  title: string;
  is_demo: boolean;
  message_count: number;
  revision_count: number;
  block_count: number;
  missing_attachment_count: number;
  has_reliable_source_id: boolean;
  identity_key_available: boolean;
  can_block_reimport: boolean;
  reliable_id_count: number;
}

export interface DeleteConversationReport {
  conv_id: string;
  scope_id: string;
  deleted_messages: number;
  deleted_revisions: number;
  markers_written: number;
  reimport_blocked: boolean;
  wal_truncated: boolean;
  wal_cleanup_pending: boolean;
  warning_codes: string[];
}

export interface ScopeDeletionMarkerSummary {
  scope_id: string;
  platform: string;
  display_name: string;
  marker_count: number;
}

export interface VaultRecordCounts {
  scopes: number;
  conversations: number;
  messages: number;
  revisions: number;
  branches: number;
  favorites: number;
  deletion_markers: number;
}

export interface BackupManifest {
  format: string;
  created_at_ms: number;
  app_version: string;
  schema_version: number;
  min_compatible_schema: number;
  vault_id: string;
  plaintext_backup: boolean;
  includes_identity_key: boolean;
  plaintext_warning_zh: string;
  plaintext_warning_en: string;
  counts: VaultRecordCounts;
  db_file: string;
  db_size_bytes: number;
  db_sha256: string;
}

export interface BackupReport {
  backup_path: string;
  file_name: string;
  package_size_bytes: number;
  package_sha256: string;
  manifest: BackupManifest;
}

export interface RestorePreview {
  backup_sha256: string;
  manifest: BackupManifest;
  current_counts: VaultRecordCounts;
  same_vault_id: boolean;
  current_deletion_markers_count: number;
  preserved_scopes_to_carry_over: number;
  unpreservable_deletion_markers_count: number;
  identity_key_warning: boolean;
  may_resurrect_deleted_conversations: boolean;
  fts_rebuild_will_run: boolean;
  plaintext_backup_warning_zh: string;
  plaintext_backup_warning_en: string;
}

export interface StagedRestorePreview {
  handle_id: string;
  file_name: string;
  preview: RestorePreview;
}

export interface RestoreReport {
  restored_vault_id: string;
  pre_restore_backup_path: string;
  counts: VaultRecordCounts;
  preserved_deletion_markers: number;
  fts_rebuilt: boolean;
  identity_key_available: boolean;
}

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(cmd, args);
  } catch (err: unknown) {
    throw parseCommandError(err);
  }
}

export const desktopApi = {
  getVaultHealth: () => call<VaultHealth>("get_vault_health"),
  listAccountScopes: () => call<AccountScopeView[]>("list_account_scopes"),
  createAccountScope: (platform: string, displayName: string) =>
    call<AccountScope>("create_account_scope", {
      platform,
      displayName,
    }),
  previewImportFile: (req: {
    path: string;
    scope_id: string;
    explicit_platform?: string | null;
    title_override?: string | null;
    confirm_legacy_tag_upgrade?: boolean;
  }) => call<StagedImportPreview>("preview_import_file", { req }),
  previewImportTextBytes: (req: {
    file_name: string;
    bytes: number[];
    scope_id: string;
    explicit_platform?: string | null;
    title_override?: string | null;
    confirm_legacy_tag_upgrade?: boolean;
  }) => call<StagedImportPreview>("preview_import_text_bytes", { req }),
  commitImportFile: (req: { handle_id: string; confirm_legacy_tag_upgrade?: boolean }) =>
    call<ImportReport>("commit_import_file", { req }),
  discardStagedHandle: (handleId: string) =>
    call<void>("discard_staged_handle", { handleId }),
  rebuildSearchIndex: () => call<number>("rebuild_search_index"),
  ingestManualPaste: (req: ManualPasteRequest) =>
    call<ImportReport>("ingest_manual_paste", { req }),
  loadDemoArchive: () => call<DemoLoadResult>("load_demo_archive"),
  clearDemoArchive: () => call<DemoClearResult>("clear_demo_archive"),
  searchArchive: (query: SearchQuery) => call<SearchResponse>("search_archive", { query }),
  listConversations: (req: ConversationListRequest) =>
    call<ConversationListResponse>("list_conversations", { req }),
  getMessagesWindow: (req: MessageWindowRequest) =>
    call<MessageWindowResponse>("get_messages_window", { req }),
  getMessageBlocksPage: (req: MessageBlocksPageRequest) =>
    call<MessageBlocksPageResponse>("get_message_blocks_page", { req }),
  getBlockChunk: (revId: string, ord: number, startChar: number, maxChars: number) =>
    call<BlockChunkResponse>("get_block_chunk", {
      revId,
      ord,
      startChar,
      maxChars,
    }),
  getMessageCopyText: (msgId: string, format: "plain" | "markdown") =>
    call<string>("get_message_copy_text", { msgId, format }),
  setConversationFavorite: (convId: string, favorite: boolean) =>
    call<boolean>("set_conversation_favorite", { convId, favorite }),
  listExportBranchOptions: (convId: string) =>
    call<ExportBranchOptions>("list_export_branch_options", { convId }),
  exportConversationMarkdown: (req: ExportMarkdownRequest) =>
    call<ExportReport>("export_conversation_markdown", { req }),
  previewDeleteConversation: (convId: string) =>
    call<DeleteConversationPreview>("preview_delete_conversation", { convId }),
  deleteConversation: (req: {
    conv_id: string;
    block_reimport: boolean;
    user_confirmed: boolean;
  }) => call<DeleteConversationReport>("delete_conversation", { req }),
  listDeletionMarkerSummary: () =>
    call<ScopeDeletionMarkerSummary[]>("list_deletion_marker_summary"),
  clearDeletionMarkers: (scopeId: string, userConfirmed: boolean) =>
    call<number>("clear_deletion_markers", { scopeId, userConfirmed }),
  createBackup: (destPath: string) => call<BackupReport>("create_backup", { destPath }),
  previewRestoreBackup: (path: string) =>
    call<StagedRestorePreview>("preview_restore_backup", { path }),
  commitRestoreBackup: (req: {
    handle_id: string;
    preserve_current_deletion_markers: boolean;
    user_confirmed: boolean;
  }) => call<RestoreReport>("commit_restore_backup", { req }),
  discardRestoreHandle: (handleId: string) =>
    call<void>("discard_restore_handle", { handleId }),
  openExternalUrl: (url: string, userConfirmed: boolean) =>
    call<void>("open_external_url", { url, userConfirmed }),
};
