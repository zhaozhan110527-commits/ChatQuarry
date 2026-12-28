import type { Locale } from "../i18n/index.ts";

export interface HighlightRange {
  node_id: string;
  start_utf16: number;
  end_utf16: number;
}

export interface TextSegment {
  text: string;
  highlighted: boolean;
}

export interface CommandError {
  code: string;
  message: string;
  run_id?: string;
  run_status?: string;
  committed_conversations?: number;
  failed_at_conversation?: number;
  reason_code?: string;
}

/**
 * Slices a raw string into plain/highlighted text runs using Rust-computed UTF-16 half-open ranges.
 * Never touches HTML; safe for Emoji surrogate pairs, combining marks, and CRLF.
 */
export function sliceHighlightedSegments(
  rawText: string,
  ranges: readonly HighlightRange[],
  nodeId?: string
): TextSegment[] {
  const relevant = (nodeId ? ranges.filter((r) => r.node_id === nodeId) : [...ranges])
    .map((r) => ({
      start: Math.max(0, Math.min(rawText.length, r.start_utf16)),
      end: Math.max(0, Math.min(rawText.length, r.end_utf16)),
    }))
    .filter((r) => r.end > r.start)
    .sort((a, b) => a.start - b.start || a.end - b.end);

  if (relevant.length === 0) {
    return [{ text: rawText, highlighted: false }];
  }

  // Coalesce overlapping/adjacent intervals
  const merged: Array<{ start: number; end: number }> = [];
  for (const r of relevant) {
    const last = merged[merged.length - 1];
    if (last && r.start <= last.end) {
      last.end = Math.max(last.end, r.end);
    } else {
      merged.push({ ...r });
    }
  }

  const out: TextSegment[] = [];
  let cursor = 0;
  for (const r of merged) {
    if (r.start > cursor) {
      out.push({ text: rawText.slice(cursor, r.start), highlighted: false });
    }
    out.push({ text: rawText.slice(r.start, r.end), highlighted: true });
    cursor = r.end;
  }
  if (cursor < rawText.length) {
    out.push({ text: rawText.slice(cursor), highlighted: false });
  }
  return out;
}

/**
 * Normalizes any Tauri IPC rejection into a structured `CommandError` preserving
 * `PartialImportFailure` and `LegacyAccountTagReconfirmationRequired` metadata.
 */
export function parseCommandError(err: unknown): CommandError {
  if (err && typeof err === "object") {
    const obj = err as Record<string, unknown>;
    if (typeof obj.code === "string" && typeof obj.message === "string") {
      return {
        code: obj.code,
        message: obj.message,
        run_id: typeof obj.run_id === "string" ? obj.run_id : undefined,
        run_status: typeof obj.run_status === "string" ? obj.run_status : undefined,
        committed_conversations:
          typeof obj.committed_conversations === "number" ? obj.committed_conversations : undefined,
        failed_at_conversation:
          typeof obj.failed_at_conversation === "number" ? obj.failed_at_conversation : undefined,
        reason_code: typeof obj.reason_code === "string" ? obj.reason_code : undefined,
      };
    }
  }
  if (typeof err === "string") {
    try {
      const parsed = JSON.parse(err) as unknown;
      if (parsed && typeof parsed === "object" && "code" in parsed) {
        return parseCommandError(parsed);
      }
    } catch {
      // Fall through to plain message
    }
    return { code: "unknown_error", message: err };
  }
  return { code: "unknown_error", message: "Unexpected local backend error" };
}

/**
 * Formats stored UTC timestamps honestly according to recorded precision without fabricating times.
 */
export function formatArchiveTime(
  utcMs: number | null,
  precision: string,
  sourceDate: string | null,
  locale: Locale,
  unknownLabel: string
): string {
  if (precision === "day" && sourceDate) {
    return sourceDate;
  }
  if (utcMs === null || precision === "unknown") {
    return unknownLabel;
  }
  try {
    const d = new Date(utcMs);
    if (Number.isNaN(d.getTime())) {
      return unknownLabel;
    }
    return new Intl.DateTimeFormat(locale, {
      year: "numeric",
      month: "2-digit",
      day: "2-digit",
      hour: "2-digit",
      minute: "2-digit",
    }).format(d);
  } catch {
    return unknownLabel;
  }
}

/**
 * Client-side guard matching Rust `sanitize_source_url`: allows ONLY normalized http/https without credentials.
 */
export function isSafeExternalHttpUrl(raw: string | null | undefined): boolean {
  if (!raw) return false;
  const s = raw.trim();
  if (s.length === 0 || s.length > 2048) return false;
  for (let i = 0; i < s.length; i++) {
    const code = s.charCodeAt(i);
    if (code < 0x20 || code === 0x7f) return false;
  }
  const lower = s.toLowerCase();
  if (!lower.startsWith("https://") && !lower.startsWith("http://")) {
    return false;
  }
  const afterScheme = lower.startsWith("https://") ? s.slice(8) : s.slice(7);
  const authority = afterScheme.split(/[/?#]/)[0] ?? "";
  return authority.length > 0 && !authority.includes("@");
}
