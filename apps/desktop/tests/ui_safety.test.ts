import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  EXPERIMENTAL_NOTICE_EN,
  EXPERIMENTAL_NOTICE_ZH,
  MESSAGES,
  PLAINTEXT_BACKUP_WARNING_EN,
  PLAINTEXT_BACKUP_WARNING_ZH,
} from "../src/i18n/index.ts";
import {
  formatArchiveTime,
  isSafeExternalHttpUrl,
  parseCommandError,
  sliceHighlightedSegments,
} from "../src/utils/highlights.ts";
import {
  MAX_TEXT_FILE_BYTES,
  findMatchingScope,
  resolveScopePlatformForAutoCreate,
  stagePickedTextFile,
  validatePickedTextFile,
} from "../src/utils/importFlow.ts";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const SRC_DIR = path.resolve(__dirname, "../src");

function collectSourceFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...collectSourceFiles(full));
    } else if (entry.name.endsWith(".ts") || entry.name.endsWith(".tsx")) {
      out.push(full);
    }
  }
  return out;
}

test("UTF-16 highlight slicing preserves surrogate-pair Emoji, NFD combining marks, CRLF, and node boundaries", () => {
  // 1. Surrogate-pair Emoji before Chinese 2-char hit
  const emojiText = "😀🚀中文测试";
  // 😀 = 2 UTF-16 code units, 🚀 = 2 UTF-16 code units => "中文" is [4, 6)
  const emojiSegs = sliceHighlightedSegments(
    emojiText,
    [{ node_id: "b0:t0", start_utf16: 4, end_utf16: 6 }],
    "b0:t0"
  );
  assert.deepEqual(emojiSegs, [
    { text: "😀🚀", highlighted: false },
    { text: "中文", highlighted: true },
    { text: "测试", highlighted: false },
  ]);

  // 2. NFD combining mark (Cafe\u0301 -> 5 UTF-16 code units)
  const combining = "Cafe\u0301 检索测试";
  const combSegs = sliceHighlightedSegments(
    combining,
    [
      { node_id: "b0:t0", start_utf16: 0, end_utf16: 5 },
      { node_id: "b0:t0", start_utf16: 6, end_utf16: 8 },
    ],
    "b0:t0"
  );
  assert.deepEqual(combSegs, [
    { text: "Cafe\u0301", highlighted: true },
    { text: " ", highlighted: false },
    { text: "检索", highlighted: true },
    { text: "测试", highlighted: false },
  ]);

  // 3. CRLF offset accuracy
  const crlf = "第一行\r\n第二行测试";
  // "第一行" = 3, "\r\n" = 2 => "第二行" starts at 5
  const crlfSegs = sliceHighlightedSegments(
    crlf,
    [{ node_id: "b0:t0", start_utf16: 5, end_utf16: 8 }],
    "b0:t0"
  );
  assert.deepEqual(crlfSegs, [
    { text: "第一行\r\n", highlighted: false },
    { text: "第二行", highlighted: true },
    { text: "测试", highlighted: false },
  ]);

  // 4. Node isolation (bold-split inline spans) + overlapping/out-of-bounds clamping
  const crossNode = sliceHighlightedSegments(
    "SQLite FTS5",
    [
      { node_id: "b0:t1", start_utf16: 0, end_utf16: 6 },
      { node_id: "b0:t0", start_utf16: -4, end_utf16: 4 },
      { node_id: "b0:t0", start_utf16: 2, end_utf16: 6 },
      { node_id: "b0:t0", start_utf16: 99, end_utf16: 120 },
    ],
    "b0:t0"
  );
  assert.deepEqual(crossNode, [
    { text: "SQLite", highlighted: true },
    { text: " FTS5", highlighted: false },
  ]);
});

test("parseCommandError preserves PartialImportFailure committed range and legacy tag reconfirmation code", () => {
  const partial = parseCommandError({
    code: "partial_import_failure",
    message: "Import stopped cleanly after partial commit",
    run_id: "run-abc-123",
    run_status: "partial",
    committed_conversations: 4,
    failed_at_conversation: 4,
    reason_code: "io_error",
  });
  assert.equal(partial.code, "partial_import_failure");
  assert.equal(partial.run_id, "run-abc-123");
  assert.equal(partial.run_status, "partial");
  assert.equal(partial.committed_conversations, 4);
  assert.equal(partial.failed_at_conversation, 4);
  assert.equal(partial.reason_code, "io_error");

  const legacy = parseCommandError(
    JSON.stringify({
      code: "legacy_account_tag_reconfirmation_required",
      message: "Legacy unkeyed tag match requires explicit user confirmation.",
    })
  );
  assert.equal(legacy.code, "legacy_account_tag_reconfirmation_required");

  const plain = parseCommandError("unexpected local error");
  assert.equal(plain.code, "unknown_error");
  assert.equal(plain.message, "unexpected local error");
});

test("isSafeExternalHttpUrl enforces strict http/https allowlist without credentials or control chars", () => {
  assert.equal(isSafeExternalHttpUrl("https://example.org/docs?q=1#top"), true);
  assert.equal(isSafeExternalHttpUrl("http://example.com/archive"), true);

  // Blocked schemes & injection payloads
  assert.equal(isSafeExternalHttpUrl("javascript:alert(1)"), false);
  assert.equal(isSafeExternalHttpUrl("JAVASCRIPT:void(0)"), false);
  assert.equal(isSafeExternalHttpUrl("data:text/html,<script>alert(1)</script>"), false);
  assert.equal(isSafeExternalHttpUrl("file:///etc/passwd"), false);
  assert.equal(isSafeExternalHttpUrl("vbscript:msgbox(1)"), false);
  assert.equal(isSafeExternalHttpUrl("https://user:secret@example.org/"), false);
  assert.equal(isSafeExternalHttpUrl("https://example.org/\r\nX-Injected: 1"), false);
  assert.equal(isSafeExternalHttpUrl(""), false);
  assert.equal(isSafeExternalHttpUrl(null), false);
});

test("formatArchiveTime respects unknown and day precision without fabricating timestamps", () => {
  assert.equal(
    formatArchiveTime(1730000000000, "unknown", null, "zh-CN", "时间未知"),
    "时间未知"
  );
  assert.equal(
    formatArchiveTime(null, "ms", null, "en", "Time unknown"),
    "Time unknown"
  );
  assert.equal(
    formatArchiveTime(1730000000000, "day", "2026-03-14", "zh-CN", "时间未知"),
    "2026-03-14"
  );
  const formatted = formatArchiveTime(1730000000000, "ms", null, "en", "Time unknown");
  assert.notEqual(formatted, "Time unknown");
  assert.match(formatted, /\d{4}/);
});

test("i18n bundles match verbatim CONFIRM_V01 experimental notices and have complete keys", () => {
  assert.equal(
    EXPERIMENTAL_NOTICE_ZH,
    "实验性导入 · 仅经合成样本测试，尚未验证真实平台导出文件。"
  );
  assert.equal(
    EXPERIMENTAL_NOTICE_EN,
    "Experimental import · Tested with synthetic fixtures only. Real platform exports have not been verified."
  );
  assert.equal(MESSAGES["zh-CN"].experimentalNotice, EXPERIMENTAL_NOTICE_ZH);
  assert.equal(MESSAGES.en.experimentalNotice, EXPERIMENTAL_NOTICE_EN);

  const zhKeys = Object.keys(MESSAGES["zh-CN"]).sort();
  const enKeys = Object.keys(MESSAGES.en).sort();
  assert.deepEqual(enKeys, zhKeys);

  // Verify English bundle has no leftover Chinese strings (except langToggle = "中文")
  for (const key of enKeys) {
    if (key === "langToggle") continue;
    const val = MESSAGES.en[key as keyof typeof MESSAGES.en];
    if (typeof val === "string") {
      assert.equal(
        /[\u4E00-\u9FFF]/.test(val),
        false,
        `Unexpected CJK character in en.${key}: ${val}`
      );
    }
  }
});

test("static security and CSP hygiene scan on apps/desktop/src", () => {
  const files = collectSourceFiles(SRC_DIR);
  assert.ok(files.length >= 7, "Expected desktop UI source modules to be present");

  const forbiddenPatterns: Array<{ name: string; regex: RegExp }> = [
    { name: "dangerouslySetInnerHTML", regex: /dangerouslySetInnerHTML/ },
    { name: "innerHTML assignment", regex: /\.innerHTML\s*=/ },
    { name: "raw <img> tag (remote image loading)", regex: /<img[\s>]/i },
    { name: "inline React style={{...}} (violates style-src 'self' CSP)", regex: /style=\{\{/ },
    { name: "network fetch()", regex: /\bfetch\s*\(/ },
    { name: "XMLHttpRequest", regex: /\bXMLHttpRequest\b/ },
    { name: "WebSocket", regex: /\bWebSocket\b/ },
    { name: "direct window.open()", regex: /\bwindow\.open\s*\(/ },
  ];

  for (const file of files) {
    const content = fs.readFileSync(file, "utf8");
    const rel = path.relative(SRC_DIR, file);
    for (const check of forbiddenPatterns) {
      assert.equal(
        check.regex.test(content),
        false,
        `Forbidden pattern [${check.name}] found in ${rel}`
      );
    }
  }
});

test("B3-05 picked TXT/MD file staging enforces pre-read size/ext limits, preserves raw bytes, respects scope/platform, and supports retry dedupe", async () => {
  // 1. Oversized file (> 8 MiB) rejected BEFORE calling arrayBuffer()!
  let readInvoked = false;
  await assert.rejects(
    () =>
      stagePickedTextFile(
        {
          name: "oversized.txt",
          size: MAX_TEXT_FILE_BYTES + 1,
          async arrayBuffer() {
            readInvoked = true;
            return new ArrayBuffer(0);
          },
        },
        "scope-manual",
        null,
        async () => {
          throw new Error("should not call backend for oversized file");
        }
      ),
    (err: unknown) =>
      typeof err === "object" &&
      err !== null &&
      (err as { code?: string }).code === "security_limit_exceeded"
  );
  assert.equal(readInvoked, false, "must reject oversized files before reading bytes");

  // 2. Unsupported extension rejected before reading
  assert.equal(
    validatePickedTextFile({ name: "archive.bin", size: 128 })?.code,
    "unsupported_format"
  );

  // 3. Raw invalid UTF-8 bytes are forwarded verbatim (not corrupted by lossy file.text()) so backend rejects
  const invalidUtf8 = new Uint8Array([0xff, 0xfe, 0x80]);
  let forwardedBytes: number[] = [];
  await assert.rejects(
    () =>
      stagePickedTextFile(
        {
          name: "corrupt.txt",
          size: invalidUtf8.length,
          async arrayBuffer() {
            return invalidUtf8.buffer.slice(0);
          },
        },
        "scope-manual",
        null,
        async (req) => {
          forwardedBytes = req.bytes;
          throw { code: "malformed_input", message: "invalid utf-8 file" };
        }
      ),
    (err: unknown) =>
      typeof err === "object" &&
      err !== null &&
      (err as { code?: string }).code === "malformed_input"
  );
  assert.deepEqual(forwardedBytes, [0xff, 0xfe, 0x80]);

  // 4. Scope/platform alignment: explicit platform matches chosen scope; never forces manual onto ChatGPT scope
  const scopes = [
    {
      id: "sc-cgpt",
      platform: "chatgpt",
      display_name: "ChatGPT",
      has_account_tag: false,
      is_demo: false,
      conversation_count: 0,
      created_at: 1,
      updated_at: 1,
    },
    {
      id: "sc-man",
      platform: "manual",
      display_name: "Manual",
      has_account_tag: false,
      is_demo: false,
      conversation_count: 0,
      created_at: 2,
      updated_at: 2,
    },
  ];
  assert.equal(findMatchingScope(scopes, "sc-cgpt", "manual")?.id, "sc-cgpt");
  assert.equal(findMatchingScope(scopes, "", "manual")?.id, "sc-man");
  assert.equal(resolveScopePlatformForAutoCreate("chatgpt", "manual"), "chatgpt");
  assert.equal(resolveScopePlatformForAutoCreate("", "manual"), "manual");

  // 5. Same file staged twice forwards identical bytes & scope/platform to backend preview (zero manual-paste bypass!)
  const mdPayload = new TextEncoder().encode("# 标题\n\n同一份文件正文");
  const seenRequests: Array<{ scope_id: string; explicit_platform: string | null; len: number }> = [];
  for (let i = 0; i < 2; i++) {
    const res = await stagePickedTextFile(
      {
        name: "notes.md",
        size: mdPayload.length,
        async arrayBuffer() {
          return mdPayload.buffer.slice(0);
        },
      },
      "sc-cgpt",
      "chatgpt",
      async (req) => {
        seenRequests.push({
          scope_id: req.scope_id,
          explicit_platform: req.explicit_platform,
          len: req.bytes.length,
        });
        return {
          handle_id: `h-${i}`,
          file_name: req.file_name,
          size_bytes: req.bytes.length,
          preview: {
            detected_platform: "chatgpt",
            adapter_id: "manual",
            adapter_version: "1.0.0",
            source_kind: "markdown_file",
            disclosure: null,
            is_demo: false,
            conversation_count: 1,
            message_count: 1,
            has_strong_account_tag: false,
            scope_conflict: false,
            source_sha256: "a".repeat(64),
            warning_codes: [],
          },
        };
      }
    );
    assert.equal(res.preview.source_kind, "markdown_file");
    assert.equal(res.preview.detected_platform, "chatgpt");
  }
  assert.deepEqual(seenRequests, [
    { scope_id: "sc-cgpt", explicit_platform: "chatgpt", len: mdPayload.length },
    { scope_id: "sc-cgpt", explicit_platform: "chatgpt", len: mdPayload.length },
  ]);

  // Verify ImportModal.tsx no longer uses file.text() bypass!
  const modalSrc = fs.readFileSync(path.join(SRC_DIR, "components/ImportModal.tsx"), "utf8");
  assert.equal(modalSrc.includes("file.text()"), false);
  assert.equal(modalSrc.includes("previewImportTextBytes"), true);
});

test("B3-04 ReaderPane provides bidirectional block pagination controls and honest block-page status copy", () => {
  const readerSrc = fs.readFileSync(path.join(SRC_DIR, "components/ReaderPane.tsx"), "utf8");
  assert.equal(readerSrc.includes("onPageMessageBlocks"), true);
  assert.equal(readerSrc.includes("prev_block_cursor"), true);
  assert.equal(readerSrc.includes("next_block_cursor"), true);
  assert.equal(readerSrc.includes("blockPageStatus"), true);

  // Copy must never falsely claim omitted blocks are always non-hit blocks!
  const zhStatus = MESSAGES["zh-CN"].blockPageStatus(1, 100, 181);
  const enStatus = MESSAGES.en.blockPageStatus(1, 100, 181);
  assert.equal(zhStatus.includes("非命中块"), false);
  assert.equal(enStatus.toLowerCase().includes("non-hit"), false);
  assert.match(zhStatus, /1–100 \/ 181/);
  assert.match(enStatus, /1–100 of 181/);
});

test("Batch 4 UI surfaces prominent plaintext backup warnings, honest deletion limits, and explicit confirmation gates", () => {
  // 1. Plaintext backup warnings match core manifest warnings verbatim and warn about missing external key
  assert.equal(MESSAGES["zh-CN"].plaintextBackupWarning, PLAINTEXT_BACKUP_WARNING_ZH);
  assert.equal(MESSAGES.en.plaintextBackupWarning, PLAINTEXT_BACKUP_WARNING_EN);
  assert.match(PLAINTEXT_BACKUP_WARNING_ZH, /明文 SQLite/);
  assert.match(PLAINTEXT_BACKUP_WARNING_ZH, /不含外置身份密钥/);
  assert.match(PLAINTEXT_BACKUP_WARNING_EN, /plaintext SQLite/i);
  assert.match(PLAINTEXT_BACKUP_WARNING_EN, /without the external identity key/i);

  // 2. Deletion scope note honestly discloses non-physical-erasure limits (SSD / OS snapshots / external backups)
  assert.match(MESSAGES["zh-CN"].deleteScopeLimitNote, /SSD/);
  assert.match(MESSAGES["zh-CN"].deleteScopeLimitNote, /快照/);
  assert.match(MESSAGES.en.deleteScopeLimitNote, /SSD/);
  assert.match(MESSAGES.en.deleteScopeLimitNote, /snapshots/i);

  // 3. Batch 4 modals require explicit confirmation checkboxes and route through typed IPC
  const exportSrc = fs.readFileSync(path.join(SRC_DIR, "components/ExportModal.tsx"), "utf8");
  const deleteSrc = fs.readFileSync(path.join(SRC_DIR, "components/DeleteModal.tsx"), "utf8");
  const backupSrc = fs.readFileSync(
    path.join(SRC_DIR, "components/BackupRestoreModal.tsx"),
    "utf8"
  );
  assert.equal(exportSrc.includes("exportConversationMarkdown"), true);
  assert.equal(exportSrc.includes("listExportBranchOptions"), true);
  assert.equal(exportSrc.includes("requires_branch_selection"), true);
  assert.equal(exportSrc.includes("exportPlaintextNotice"), true);
  assert.equal(deleteSrc.includes("previewDeleteConversation"), true);
  assert.equal(deleteSrc.includes("user_confirmed: true"), true);
  assert.equal(deleteSrc.includes("deleteScopeLimitNote"), true);
  assert.equal(backupSrc.includes("previewRestoreBackup"), true);
  assert.equal(backupSrc.includes("commitRestoreBackup"), true);
  assert.equal(backupSrc.includes("plaintextBackupWarning"), true);
  assert.equal(backupSrc.includes("may_resurrect_deleted_conversations"), true);
  assert.equal(backupSrc.includes("unpreservable_deletion_markers_count"), true);
  assert.equal(backupSrc.includes("preserved_scopes_to_carry_over"), true);
});


