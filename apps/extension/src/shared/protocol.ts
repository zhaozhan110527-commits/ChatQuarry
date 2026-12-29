/**
 * Shared protocol types, chunking, SHA-256 helpers, and bilingual disclosure copy
 * for the ChatQuarry Manifest V3 browser extension (`chatquarry-web-capture-v1`).
 */

export const WEB_CAPTURE_SCHEMA_V1 = "chatquarry-web-capture-v1" as const;
export const NATIVE_HOST_NAME = "app.chatquarry.native_host" as const;
export const IPC_PROTOCOL_VERSION = 1 as const;
export const MAX_EVENT_BYTES = 8 * 1024 * 1024;
export const MAX_RAW_CHUNK_BYTES = 180 * 1024;
export const MAX_CHUNK_COUNT = 64;

export const EXT_EXPERIMENTAL_NOTICE_ZH =
  "实验性扩展保存 · 仅经合成 DOM 夹具测试，尚未验证真实网页结构。";
export const EXT_EXPERIMENTAL_NOTICE_EN =
  "Experimental extension capture · Tested with synthetic DOM fixtures only. Real live site DOM has not been verified.";

export type SupportedPlatform = "chatgpt";

export interface CapturedBlock {
  kind: "markdown" | "text" | "code" | "thinking" | "artifact" | "attachment_ref";
  body: string | null;
  language?: string | null;
  visibility?: "normal" | "collapsed" | "restricted";
  availability?: "full" | "partial" | "missing" | "reference";
  mime_type?: string | null;
}

export interface CapturedMessage {
  native_id: string | null;
  position: number;
  role: "user" | "assistant";
  model: string | null;
  created_at_ms: number | null;
  blocks: CapturedBlock[];
}

export interface WebCapturePayloadV1 {
  schema_version: typeof WEB_CAPTURE_SCHEMA_V1;
  event_id: string;
  platform: SupportedPlatform;
  adapter_id: string;
  adapter_version: string;
  evidence: "synthetic_only";
  captured_at_ms: number;
  page_url: string;
  conversation: {
    native_id: string;
    title: string;
    completeness: "partial";
    dom_signature_version: string;
    messages: CapturedMessage[];
  };
  diagnostics: {
    warning_codes: string[];
    skipped_attachment_count: number;
  };
}

export interface IpcScopeSummary {
  id: string;
  platform: string;
  display_name: string;
}

export interface WebCaptureReport {
  status:
    | "committed"
    | "duplicate_event"
    | "duplicate_event_deleted"
    | "blocked_by_deletion_marker";
  event_id: string;
  platform: string;
  scope_id: string;
  conv_id?: string | null;
  inserted_conversations: number;
  updated_conversations: number;
  skipped_conversations: number;
  inserted_messages: number;
  updated_messages: number;
  skipped_messages: number;
  conflict_revisions: number;
  warning_codes: string[];
}

export interface SaveChunkFrame {
  op: "save_web_capture_chunk";
  event_id: string;
  scope_id: string;
  chunk_index: number;
  chunk_total: number;
  payload_sha256: string;
  chunk_base64: string;
}

export type ExtensionBgRequest =
  | { type: "ping"; active_tab_id?: number | null }
  | {
      type: "create_default_scope";
      platform: SupportedPlatform;
      display_name: string;
      user_confirmed: boolean;
      active_tab_id?: number | null;
    }
  | {
      type: "resolve_target_scope";
      platform: SupportedPlatform;
      preferred_scope_id?: string;
      preferred_selection_version?: number;
    }
  | {
      type: "save_capture";
      payload: WebCapturePayloadV1;
      scope_id: string;
      selection_version: number;
    }
  | {
      type: "set_selected_scope";
      platform: SupportedPlatform;
      scope_id: string;
      active_tab_id?: number | null;
    }
  | {
      type: "get_selected_scope";
      platform: SupportedPlatform;
      active_tab_id?: number | null;
    };

export type ExtensionBgResponse =
  | {
      ok: true;
      kind: "pong";
      app_version: string;
      vault_ready: boolean;
      scopes: IpcScopeSummary[];
      selected_scopes: Record<string, string>;
      stale_platforms: string[];
    }
  | {
      ok: true;
      kind: "scope_created";
      scope: IpcScopeSummary;
    }
  | {
      ok: true;
      kind: "scope_selected";
      platform: SupportedPlatform;
      scope_id: string | null;
      selection_version?: number;
    }
  | {
      ok: true;
      kind: "target_scope_resolved";
      scope: IpcScopeSummary;
      all_platform_scopes: IpcScopeSummary[];
      selection_version: number;
      require_reconfirm: boolean;
      clear_tab_confirmation: boolean;
    }
  | {
      ok: true;
      kind: "saved";
      report: WebCaptureReport;
    }
  | {
      ok: false;
      code: string;
      message: string;
      can_download_fallback?: boolean;
      outcome_uncertain?: boolean;
      clear_tab_confirmation?: boolean;
      scopes?: IpcScopeSummary[];
    };

export function encodeBase64Bytes(bytes: Uint8Array): string {
  const table = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  let out = "";
  for (let i = 0; i < bytes.length; i += 3) {
    const b0 = bytes[i];
    const has1 = i + 1 < bytes.length;
    const has2 = i + 2 < bytes.length;
    const b1 = has1 ? bytes[i + 1] : 0;
    const b2 = has2 ? bytes[i + 2] : 0;
    const n = (b0 << 16) | (b1 << 8) | b2;
    out += table[(n >> 18) & 0x3f];
    out += table[(n >> 12) & 0x3f];
    out += has1 ? table[(n >> 6) & 0x3f] : "=";
    out += has2 ? table[n & 0x3f] : "=";
  }
  return out;
}

export async function sha256HexBytes(bytes: Uint8Array): Promise<string> {
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  const digest = await globalThis.crypto.subtle.digest("SHA-256", copy);
  const view = new Uint8Array(digest);
  let hex = "";
  for (let i = 0; i < view.length; i++) {
    hex += view[i].toString(16).padStart(2, "0");
  }
  return hex;
}

export function generateUuidV4(): string {
  if (typeof globalThis.crypto?.randomUUID === "function") {
    return globalThis.crypto.randomUUID();
  }
  const bytes = new Uint8Array(16);
  globalThis.crypto.getRandomValues(bytes);
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const h = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}

/**
 * Serializes a validated capture payload and splits it into bounded <= 256 KiB Native Messaging
 * chunk frames with SHA-256 verification metadata.
 */
export async function buildCaptureChunkFrames(
  payload: WebCapturePayloadV1,
  scopeId: string,
): Promise<SaveChunkFrame[]> {
  const jsonText = JSON.stringify(payload);
  const rawBytes = new TextEncoder().encode(jsonText);
  if (rawBytes.byteLength === 0) {
    throw new Error("empty_capture_payload");
  }
  if (rawBytes.byteLength > MAX_EVENT_BYTES) {
    throw new Error("capture_exceeds_8mib_limit");
  }

  const chunkTotal = Math.ceil(rawBytes.byteLength / MAX_RAW_CHUNK_BYTES);
  if (chunkTotal > MAX_CHUNK_COUNT) {
    throw new Error("capture_exceeds_max_chunk_count");
  }

  const payloadSha256 = await sha256HexBytes(rawBytes);
  const frames: SaveChunkFrame[] = [];
  for (let idx = 0; idx < chunkTotal; idx++) {
    const start = idx * MAX_RAW_CHUNK_BYTES;
    const end = Math.min(start + MAX_RAW_CHUNK_BYTES, rawBytes.byteLength);
    const slice = rawBytes.subarray(start, end);
    frames.push({
      op: "save_web_capture_chunk",
      event_id: payload.event_id,
      scope_id: scopeId,
      chunk_index: idx,
      chunk_total: chunkTotal,
      payload_sha256: payloadSha256,
      chunk_base64: encodeBase64Bytes(slice),
    });
  }
  return frames;
}

/**
 * Builds a privacy-minimized local filename for explicit plaintext fallback JSON downloads
 * (omits full stable platform conversation ID to minimize filesystem metadata exposure).
 */
export function buildSafeFallbackFilename(platform: SupportedPlatform, timestampMs = Date.now()): string {
  const d = new Date(timestampMs);
  const pad = (n: number) => String(n).padStart(2, "0");
  const stamp = `${d.getUTCFullYear()}${pad(d.getUTCMonth() + 1)}${pad(d.getUTCDate())}-${pad(d.getUTCHours())}${pad(d.getUTCMinutes())}${pad(d.getUTCSeconds())}`;
  return `chatquarry-capture-${platform}-${stamp}.json`;
}
