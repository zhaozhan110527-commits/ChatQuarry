import type {
  AccountScopeView,
  CommandError,
  StagedImportPreview,
} from "../api.ts";

/** Matches Rust `IngestLimits::default().max_block_bytes` (8 MiB). */
export const MAX_TEXT_FILE_BYTES = 8 * 1024 * 1024;
export const MAX_TEXT_FILE_MIB = 8;

export interface PickedTextFileLike {
  name: string;
  size: number;
  arrayBuffer(): Promise<ArrayBuffer>;
}

export interface PreviewTextBytesPayload {
  file_name: string;
  bytes: number[];
  scope_id: string;
  explicit_platform: string | null;
  title_override: string | null;
  confirm_legacy_tag_upgrade: boolean;
}

/**
 * Checks extension and byte-size limit BEFORE reading any bytes from a picked `.txt`/`.md` file (B3-05).
 */
export function validatePickedTextFile(
  file: Pick<PickedTextFileLike, "name" | "size">
): CommandError | null {
  const lower = file.name.trim().toLowerCase();
  if (
    !lower.endsWith(".txt") &&
    !lower.endsWith(".md") &&
    !lower.endsWith(".markdown")
  ) {
    return {
      code: "unsupported_format",
      message: "only .txt, .md, and .markdown files are supported",
    };
  }
  if (file.size === 0) {
    return {
      code: "malformed_input",
      message: "empty text document",
    };
  }
  if (file.size > MAX_TEXT_FILE_BYTES) {
    return {
      code: "security_limit_exceeded",
      message: "text file exceeds single block byte limit",
    };
  }
  return null;
}

/**
 * Resolves the target scope for a file import without silently forcing `"manual"` onto a non-manual scope (B3-05).
 */
export function resolveScopePlatformForAutoCreate(
  explicitPlatform: string,
  defaultPlatform: string
): string {
  const clean = explicitPlatform.trim();
  return clean.length > 0 ? clean : defaultPlatform;
}

/**
 * Picks an existing scope matching the requested platform when no scope is explicitly selected yet.
 */
export function findMatchingScope(
  personalScopes: readonly AccountScopeView[],
  selectedScopeId: string,
  preferredPlatform: string
): AccountScopeView | undefined {
  if (selectedScopeId) {
    return personalScopes.find((s) => s.id === selectedScopeId);
  }
  return personalScopes.find(
    (s) => s.platform.toLowerCase() === preferredPlatform.toLowerCase()
  );
}

/**
 * Stages a user-selected `.txt`/`.md` file via raw bytes (`ArrayBuffer`, never lossy `file.text()`)
 * through the exact same backend preview/fingerprint/scope validation flow as local path import (B3-05).
 */
export async function stagePickedTextFile(
  file: PickedTextFileLike,
  scopeId: string,
  explicitPlatform: string | null,
  previewTextBytes: (req: PreviewTextBytesPayload) => Promise<StagedImportPreview>
): Promise<StagedImportPreview> {
  const validationErr = validatePickedTextFile(file);
  if (validationErr) {
    throw validationErr;
  }
  const buf = await file.arrayBuffer();
  const bytes = Array.from(new Uint8Array(buf));
  if (bytes.length > MAX_TEXT_FILE_BYTES) {
    throw {
      code: "security_limit_exceeded",
      message: "text file exceeds single block byte limit",
    } as CommandError;
  }
  return previewTextBytes({
    file_name: file.name,
    bytes,
    scope_id: scopeId,
    explicit_platform: explicitPlatform && explicitPlatform.trim() ? explicitPlatform.trim() : null,
    title_override: null,
    confirm_legacy_tag_upgrade: false,
  });
}
