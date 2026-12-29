/**
 * ChatGPT conversation DOM extractor (ChatGPT MVP — synthetic DOM fixtures tested only).
 *
 * Hard boundaries:
 * - Pure read-only DOM inspection invoked ONLY on explicit user click (`event.isTrusted`).
 * - NEVER reads browser cookies, auth tokens, web storage, or network traffic.
 * - Strictly single-domain `https://chatgpt.com` for ChatGPT MVP.
 * - Enforces full ancestor-chain exclusion of forms, editable/composer regions, chrome,
 *   and hidden DOM subtrees (including inside `<pre>` / `<code>` and title elements).
 * - Rejects nested role containers, untrusted DOM `system` roles, partial/unrecognized
 *   turn structures, active streaming, missing titles, and empty content fail-closed.
 * - Collects ALL non-overlapping `.markdown` / `[data-testid="message-content"]` blocks
 *   in document order so multi-part assistant responses are never silently truncated.
 */

import {
  WEB_CAPTURE_SCHEMA_V1,
  generateUuidV4,
  type CapturedBlock,
  type CapturedMessage,
  type WebCapturePayloadV1,
} from "../shared/protocol.ts";
import type { DomDocumentLike, DomElementLike, DomNodeLike } from "./dom_adapter.ts";

export const CHATGPT_DOM_SIGNATURE_V1 = "chatgpt-dom-v1" as const;
export const CHATGPT_ADAPTER_ID = "browser_ext_chatgpt" as const;
export const CHATGPT_ADAPTER_VERSION = "0.1.0-synthetic" as const;

export type ExtractionFailureCode =
  | "invalid_conversation_url"
  | "share_or_auth_page_blocked"
  | "dom_streaming_in_progress"
  | "dom_title_missing"
  | "dom_no_messages_found"
  | "dom_nested_role_detected"
  | "dom_partial_turn_structure"
  | "dom_role_unknown"
  | "dom_empty_content";

export type ExtractionResult =
  | { ok: true; payload: WebCapturePayloadV1 }
  | { ok: false; code: ExtractionFailureCode; message: string };

const ALLOWED_CHATGPT_HOSTS = new Set(["chatgpt.com"]);
const VALID_ID_RE = /^[A-Za-z0-9_-]{1,128}$/;
const MAX_ANCESTOR_HOPS = 128;

const HIDDEN_TAGS = new Set(["SCRIPT", "STYLE", "TEMPLATE", "NOSCRIPT"]);
const FORBIDDEN_CONTAINER_TAGS = new Set([
  "FORM",
  "TEXTAREA",
  "INPUT",
  "SELECT",
  "OPTION",
  "BUTTON",
  "DIALOG",
  "NAV",
  "HEADER",
  "FOOTER",
  "ASIDE",
  "SVG",
]);
const FORBIDDEN_ROLES = new Set([
  "textbox",
  "combobox",
  "searchbox",
  "toolbar",
  "navigation",
  "dialog",
  "alertdialog",
  "menu",
  "menubar",
]);
const FORBIDDEN_TESTID_SUBSTRINGS = [
  "composer",
  "prompt",
  "copy-turn",
  "copy-code",
  "action-bar",
  "toolbar",
  "feedback",
  "sidebar",
  "model-label",
  "turn-header",
  "avatar",
];

export function parseChatGptConversationUrl(
  rawUrl: string,
): { ok: true; cleanUrl: string; nativeId: string } | { ok: false; code: ExtractionFailureCode; message: string } {
  const trimmed = rawUrl.trim();
  if (!trimmed || /[\u0000-\u0020\u007f]/.test(trimmed)) {
    return { ok: false, code: "invalid_conversation_url", message: "当前页面地址无效，无法保存。" };
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { ok: false, code: "invalid_conversation_url", message: "无法解析当前页面地址。" };
  }

  if (parsed.protocol !== "https:" || parsed.username || parsed.password || parsed.port) {
    return {
      ok: false,
      code: "invalid_conversation_url",
      message: "仅支持标准 HTTPS ChatGPT 对话页面。",
    };
  }

  const host = parsed.hostname.toLowerCase();
  if (!ALLOWED_CHATGPT_HOSTS.has(host)) {
    return {
      ok: false,
      code: "invalid_conversation_url",
      message: "当前站点不在允许域名清单内（MVP 仅支持 https://chatgpt.com）。",
    };
  }

  const segments = parsed.pathname.split("/").filter(Boolean);
  if (
    segments.length > 0 &&
    ["share", "auth", "login", "settings", "gpts"].includes(segments[0].toLowerCase())
  ) {
    return {
      ok: false,
      code: "share_or_auth_page_blocked",
      message: "分享页、登录页或设置页不支持保存，请打开您自己的对话页。",
    };
  }

  let nativeId: string | null = null;
  if (segments.length === 2 && segments[0] === "c" && VALID_ID_RE.test(segments[1])) {
    nativeId = segments[1];
  } else if (
    segments.length === 4 &&
    segments[0] === "g" &&
    VALID_ID_RE.test(segments[1]) &&
    segments[2] === "c" &&
    VALID_ID_RE.test(segments[3])
  ) {
    nativeId = segments[3];
  }

  if (!nativeId) {
    return {
      ok: false,
      code: "invalid_conversation_url",
      message: "当前页面尚未生成稳定对话链接（/c/<id>），请发送消息后再保存。",
    };
  }

  const cleanUrl = `https://${host}${parsed.pathname}`;
  return { ok: true, cleanUrl, nativeId };
}

export function isChatGptConversationUrl(rawUrl: string): boolean {
  return parseChatGptConversationUrl(rawUrl).ok;
}

function isHiddenElement(el: DomElementLike): boolean {
  const tag = el.tagName.toUpperCase();
  if (HIDDEN_TAGS.has(tag)) {
    return true;
  }
  if (el.getAttribute("hidden") !== null) {
    return true;
  }
  const ariaHidden = (el.getAttribute("aria-hidden") || "").trim().toLowerCase();
  if (ariaHidden === "true") {
    return true;
  }
  const style = (el.getAttribute("style") || "").toLowerCase();
  if (
    /(?:^|;)\s*display\s*:\s*none\b/.test(style) ||
    /(?:^|;)\s*visibility\s*:\s*(?:hidden|collapse)\b/.test(style) ||
    /(?:^|;)\s*opacity\s*:\s*0(?:\.0+)?\s*(?:!important\s*)?(?:;|$)/.test(style)
  ) {
    return true;
  }
  const clsTokens = (el.getAttribute("class") || "").toLowerCase().split(/\s+/);
  if (clsTokens.includes("sr-only") || clsTokens.includes("visually-hidden") || clsTokens.includes("hidden")) {
    return true;
  }
  // In real browser DOM, also respect computed stylesheet visibility (R2-N04).
  if (
    typeof globalThis.getComputedStyle === "function" &&
    typeof Element !== "undefined" &&
    el instanceof Element
  ) {
    try {
      const cs = globalThis.getComputedStyle(el);
      if (cs.display === "none" || cs.visibility === "hidden" || parseFloat(cs.opacity) === 0) {
        return true;
      }
    } catch {
      // Fall back to attribute/inline-style checks if computed style is unavailable.
    }
  }
  return false;
}

function isEditableOrComposerElement(el: DomElementLike): boolean {
  const tag = el.tagName.toUpperCase();
  if (FORBIDDEN_CONTAINER_TAGS.has(tag) || HIDDEN_TAGS.has(tag)) {
    return true;
  }
  const id = (el.getAttribute("id") || "").trim().toLowerCase();
  if (id === "prompt-textarea" || id === "chatquarry-local-saver-host") {
    return true;
  }
  const ce = el.getAttribute("contenteditable");
  if (ce !== null && ce.trim().toLowerCase() !== "false") {
    return true;
  }
  const role = (el.getAttribute("role") || "").trim().toLowerCase();
  if (FORBIDDEN_ROLES.has(role)) {
    return true;
  }
  const testId = (el.getAttribute("data-testid") || "").trim().toLowerCase();
  if (testId && FORBIDDEN_TESTID_SUBSTRINGS.some((sub) => testId.includes(sub))) {
    return true;
  }
  return false;
}

function hasForbiddenOrHiddenAncestor(el: DomElementLike): boolean {
  let cur: DomElementLike | null = el;
  let hops = 0;
  while (cur && hops < MAX_ANCESTOR_HOPS) {
    if (isHiddenElement(cur) || isEditableOrComposerElement(cur)) {
      return true;
    }
    cur = cur.parentElement;
    hops += 1;
  }
  return false;
}

function isInsideTag(el: DomElementLike, targetTagUpper: string): boolean {
  let cur: DomElementLike | null = el;
  let hops = 0;
  while (cur && hops < MAX_ANCESTOR_HOPS) {
    if (cur.tagName.toUpperCase() === targetTagUpper) {
      return true;
    }
    cur = cur.parentElement;
    hops += 1;
  }
  return false;
}

function hasHiddenAncestor(el: DomElementLike): boolean {
  let cur: DomElementLike | null = el;
  let hops = 0;
  while (cur && hops < MAX_ANCESTOR_HOPS) {
    if (isHiddenElement(cur)) {
      return true;
    }
    cur = cur.parentElement;
    hops += 1;
  }
  return false;
}

/**
 * Extracts strictly visible text from a subtree, excluding hidden elements,
 * script/style tags, and editable/composer controls (even inside `<pre>` / `<code>`).
 */
function extractVisibleText(node: DomNodeLike): string {
  if (node.nodeType === 3) {
    return node.textContent || "";
  }
  if (node.nodeType !== 1) {
    return "";
  }
  const el = node as DomElementLike;
  if (isHiddenElement(el) || isEditableOrComposerElement(el)) {
    return "";
  }
  const tag = el.tagName.toUpperCase();
  if (tag === "BR") {
    return "\n";
  }
  let out = "";
  const children = el.childNodes;
  for (let i = 0; i < children.length; i++) {
    out += extractVisibleText(children[i]);
  }
  return out;
}

function extractTitleVisibleText(node: DomNodeLike): string {
  if (node.nodeType === 3) {
    return node.textContent || "";
  }
  if (node.nodeType !== 1) {
    return "";
  }
  const el = node as DomElementLike;
  if (isHiddenElement(el)) {
    return "";
  }
  let out = "";
  for (let i = 0; i < el.childNodes.length; i++) {
    out += extractTitleVisibleText(el.childNodes[i]);
  }
  return out;
}

function detectStreaming(doc: DomDocumentLike): boolean {
  const stopBtn = doc.querySelector('[data-testid="stop-button"]');
  if (stopBtn && !hasHiddenAncestor(stopBtn)) {
    return true;
  }
  const streamingEl = doc.querySelector('[data-is-streaming="true"]');
  if (streamingEl && !hasHiddenAncestor(streamingEl)) {
    return true;
  }
  const buttons = doc.querySelectorAll("button");
  for (let i = 0; i < buttons.length; i++) {
    if (hasHiddenAncestor(buttons[i])) continue;
    const aria = (buttons[i].getAttribute("aria-label") || "").toLowerCase();
    if (aria.includes("stop generating") || aria.includes("stop streaming") || aria.includes("停止生成")) {
      return true;
    }
  }
  return false;
}

function stripChatGptTitleSuffix(raw: string): string {
  return raw
    .replace(/\s*[-|·—]\s*ChatGPT\s*$/i, "")
    .replace(/^ChatGPT\s*[-|·—]\s*/i, "")
    .trim();
}

/**
 * Extracts conversation title ONLY from trusted page chrome outside `<main>` or `document.title`.
 * Deliberately refuses `main h1` so headings inside message bodies can never spoof the title.
 */
function extractTitle(doc: DomDocumentLike): string | null {
  const chromeSelectors = [
    '[data-testid="active-conversation-title"]',
    'nav a[aria-current="page"]',
    "header h1",
  ];
  for (const sel of chromeSelectors) {
    const candidates = doc.querySelectorAll(sel);
    for (let i = 0; i < candidates.length; i++) {
      const el = candidates[i];
      if (isInsideTag(el, "MAIN") || hasHiddenAncestor(el)) {
        continue;
      }
      const txt = stripChatGptTitleSuffix(extractTitleVisibleText(el));
      if (txt && !/^chatgpt$/i.test(txt) && !/^openai$/i.test(txt)) {
        return txt.slice(0, 512);
      }
    }
  }
  const docTitle = stripChatGptTitleSuffix(doc.title || "");
  if (docTitle && !/^chatgpt$/i.test(docTitle) && !/^openai$/i.test(docTitle)) {
    return docTitle.slice(0, 512);
  }
  return null;
}

function extractCodeLanguage(codeEl: DomElementLike): string | null {
  const cls = codeEl.getAttribute("class") || "";
  const match = cls.match(/(?:^|\s)(?:language|lang)-([A-Za-z0-9_+#.-]{1,40})(?:\s|$)/i);
  if (match) {
    return match[1].toLowerCase();
  }
  const dataLang = codeEl.getAttribute("data-language")?.trim();
  if (dataLang && dataLang.length <= 40) {
    return dataLang.toLowerCase();
  }
  return null;
}

interface BlockCollector {
  blocks: CapturedBlock[];
  textBuffer: string[];
  skippedAttachments: number;
}

function flushTextBuffer(col: BlockCollector): void {
  const joined = col.textBuffer
    .join("")
    .replace(/\r\n/g, "\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
  col.textBuffer = [];
  if (joined) {
    col.blocks.push({
      kind: "markdown",
      body: joined,
      visibility: "normal",
      availability: "full",
    });
  }
}

function isContentRootElement(el: DomElementLike): boolean {
  const clsTokens = (el.getAttribute("class") || "").split(/\s+/);
  if (clsTokens.includes("markdown")) {
    return true;
  }
  if ((el.getAttribute("data-testid") || "").trim() === "message-content") {
    return true;
  }
  return false;
}

/**
 * Collects all visible, non-forbidden top-level `<code>` elements inside a `<pre>` block in
 * document order, pruning any hidden or editable wrapper subtrees along the way (R2-01).
 */
function collectVisibleCodeNodesInPre(preEl: DomElementLike): DomElementLike[] {
  const out: DomElementLike[] = [];
  const walk = (node: DomNodeLike) => {
    for (let i = 0; i < node.childNodes.length; i++) {
      const ch = node.childNodes[i];
      if (ch.nodeType !== 1) continue;
      const el = ch as DomElementLike;
      if (isHiddenElement(el) || isEditableOrComposerElement(el)) {
        continue;
      }
      if (el.tagName.toUpperCase() === "CODE") {
        if (!hasForbiddenOrHiddenAncestor(el)) {
          out.push(el);
        }
        continue;
      }
      walk(el);
    }
  };
  walk(preEl);
  return out;
}

function collectBlocksFromNode(node: DomNodeLike, col: BlockCollector): void {
  if (node.nodeType === 3) {
    const txt = node.textContent || "";
    if (txt) {
      col.textBuffer.push(txt);
    }
    return;
  }
  if (node.nodeType !== 1) {
    return;
  }

  const el = node as DomElementLike;
  if (isHiddenElement(el) || isEditableOrComposerElement(el)) {
    return;
  }

  const tag = el.tagName.toUpperCase();
  const testId = (el.getAttribute("data-testid") || "").toLowerCase();

  // Record remote images or attachment chips as non-fetched missing references (without copying raw private paths).
  if (tag === "IMG" || testId === "attachment-chip" || el.getAttribute("data-attachment-name")) {
    flushTextBuffer(col);
    col.skippedAttachments += 1;
    const label = tag === "IMG" ? "image" : "attachment";
    col.blocks.push({
      kind: "attachment_ref",
      body: `[未归档附件引用: ${label}]`,
      visibility: "normal",
      availability: "missing",
    });
    return;
  }

  // Fenced code blocks (`<pre>...</pre>`): extract ALL visible text inside `<pre>` in exact
  // document order (preserving direct text before/between/after `<code>` nodes, legal wrappers,
  // indentation, and newlines) while pruning hidden/editable/chrome subtrees and avoiding
  // duplication (R2-01, R3-02).
  if (tag === "PRE") {
    flushTextBuffer(col);
    const visibleCodes = collectVisibleCodeNodesInPre(el);
    let lang = extractCodeLanguage(el);
    if (!lang && visibleCodes.length > 0) {
      const langs = new Set<string>();
      for (const codeEl of visibleCodes) {
        const l = extractCodeLanguage(codeEl);
        if (l) langs.add(l);
      }
      if (langs.size === 1) {
        lang = Array.from(langs)[0];
      }
    }
    const rawCode = extractVisibleText(el).replace(/\r\n/g, "\n").replace(/\r/g, "\n");
    const trimmedTrailing = rawCode.replace(/\n+$/, "");
    if (trimmedTrailing.trim().length > 0) {
      col.blocks.push({
        kind: "code",
        body: trimmedTrailing,
        language: lang,
        visibility: "normal",
        availability: "full",
      });
    }
    return;
  }

  // Inline code (`<code>` outside `<pre>`), excluding hidden descendants.
  if (tag === "CODE") {
    const inline = extractVisibleText(el).trim();
    if (inline) {
      col.textBuffer.push(`\`${inline}\``);
    }
    return;
  }

  if (tag === "BR") {
    col.textBuffer.push("\n");
    return;
  }

  const contentRoot = isContentRootElement(el);
  if (contentRoot) {
    flushTextBuffer(col);
  }

  const isBlockTag = [
    "P",
    "DIV",
    "LI",
    "H1",
    "H2",
    "H3",
    "H4",
    "H5",
    "H6",
    "BLOCKQUOTE",
    "TR",
    "SECTION",
    "ARTICLE",
  ].includes(tag);

  if (!contentRoot && isBlockTag && col.textBuffer.length > 0) {
    col.textBuffer.push("\n");
  }
  if (tag === "LI") {
    col.textBuffer.push("- ");
  }

  const children = el.childNodes;
  for (let i = 0; i < children.length; i++) {
    collectBlocksFromNode(children[i], col);
  }

  if (contentRoot) {
    flushTextBuffer(col);
  } else if (isBlockTag && col.textBuffer.length > 0) {
    col.textBuffer.push("\n");
  }
}

function hasRoleAncestorInside(el: DomElementLike, boundary: DomElementLike | null): boolean {
  let cur: DomElementLike | null = el.parentElement;
  let hops = 0;
  while (cur && cur !== boundary && hops < MAX_ANCESTOR_HOPS) {
    if (cur.getAttribute("data-message-author-role") !== null) {
      return true;
    }
    cur = cur.parentElement;
    hops += 1;
  }
  return false;
}

export interface ExtractOptions {
  capturedAtMs?: number;
  eventId?: string;
}

/**
 * Extracts the currently open ChatGPT conversation from `doc` into `chatquarry-web-capture-v1`.
 */
export function extractChatGptConversation(
  doc: DomDocumentLike,
  pageUrl: string,
  opts: ExtractOptions = {},
): ExtractionResult {
  const urlParsed = parseChatGptConversationUrl(pageUrl);
  if (!urlParsed.ok) {
    return urlParsed;
  }

  if (detectStreaming(doc)) {
    return {
      ok: false,
      code: "dom_streaming_in_progress",
      message: "回答仍在生成中，请等待生成完成后再点击保存。",
    };
  }

  const title = extractTitle(doc);
  if (!title) {
    return {
      ok: false,
      code: "dom_title_missing",
      message: "未提取到对话标题（页面结构可能已变化），本次未保存。",
    };
  }

  // Scope extraction strictly to `<main>` when present (excluding sidebars, headers, composers).
  const mainEl = doc.querySelector("main");
  const searchRoot: DomDocumentLike | DomElementLike =
    mainEl && !hasForbiddenOrHiddenAncestor(mainEl) ? mainEl : doc;
  const rootBoundary: DomElementLike | null =
    mainEl && !hasForbiddenOrHiddenAncestor(mainEl) ? mainEl : null;

  const rawRoleNodes = searchRoot.querySelectorAll("[data-message-author-role]");
  const validRoleNodes: DomElementLike[] = [];
  for (let i = 0; i < rawRoleNodes.length; i++) {
    const node = rawRoleNodes[i];
    if (hasForbiddenOrHiddenAncestor(node)) {
      continue;
    }
    if (hasRoleAncestorInside(node, rootBoundary)) {
      return {
        ok: false,
        code: "dom_nested_role_detected",
        message: "检测到嵌套的消息角色节点（可能存在异常结构或污染内容），为保证归档准确已中止保存。",
      };
    }
    validRoleNodes.push(node);
  }

  // Inspect explicit turn articles to catch mixed/partial turn DOM drift.
  const rawTurnArticles = searchRoot.querySelectorAll('[data-testid^="conversation-turn-"]');
  const validTurnArticles: DomElementLike[] = [];
  for (let i = 0; i < rawTurnArticles.length; i++) {
    const art = rawTurnArticles[i];
    if (!hasForbiddenOrHiddenAncestor(art)) {
      validTurnArticles.push(art);
    }
  }

  const turnElements: DomElementLike[] = [];
  if (validRoleNodes.length > 0) {
    // If turn articles exist alongside role nodes, ensure NO visible turn article silently lacks a role node!
    if (validTurnArticles.length > 0) {
      for (const art of validTurnArticles) {
        const ownRole = art.getAttribute("data-message-author-role");
        const ownTurn = art.getAttribute("data-turn");
        const nestedRoles = art.querySelectorAll("[data-message-author-role]");
        let hasValidNestedRole = false;
        for (let j = 0; j < nestedRoles.length; j++) {
          if (!hasForbiddenOrHiddenAncestor(nestedRoles[j])) {
            hasValidNestedRole = true;
            break;
          }
        }
        if (!ownRole && !ownTurn && !hasValidNestedRole) {
          return {
            ok: false,
            code: "dom_partial_turn_structure",
            message: "检测到部分对话轮次缺少角色标识（页面结构可能已变化或尚未加载完整），本次未保存。",
          };
        }
      }
      // Also fail closed if any turn article uses `data-turn` without `data-message-author-role` while siblings do.
      if (validTurnArticles.length > validRoleNodes.length) {
        return {
          ok: false,
          code: "dom_partial_turn_structure",
          message: "检测到的对话轮次数量与已识别消息数不一致，本次未保存。",
        };
      }
    }
    turnElements.push(...validRoleNodes);
  } else if (validTurnArticles.length > 0) {
    turnElements.push(...validTurnArticles);
  }

  if (turnElements.length === 0) {
    return {
      ok: false,
      code: "dom_no_messages_found",
      message: "未检测到对话消息节点（页面 DOM 结构可能已更新），本次未保存。",
    };
  }

  const messages: CapturedMessage[] = [];
  let totalSkippedAttachments = 0;
  let anyVisibleNonEmptyText = false;

  for (let idx = 0; idx < turnElements.length; idx++) {
    const turnEl = turnElements[idx];
    if (hasForbiddenOrHiddenAncestor(turnEl)) {
      continue;
    }

    const rawRole = (
      turnEl.getAttribute("data-message-author-role") ||
      turnEl.getAttribute("data-turn") ||
      ""
    )
      .trim()
      .toLowerCase();

    // Only accept verified conversation roles (`user` | `assistant`); refuse untrusted DOM `system` role.
    if (rawRole !== "user" && rawRole !== "assistant") {
      return {
        ok: false,
        code: "dom_role_unknown",
        message: `第 ${idx + 1} 条消息角色无法识别或不受信任（${rawRole || "empty"}），本次未保存。`,
      };
    }

    const nativeMsgId = turnEl.getAttribute("data-message-id")?.trim() || null;
    const model = turnEl.getAttribute("data-message-model-slug")?.trim() || null;

    // Unified document-order traversal preserving multiple `.markdown` blocks, sibling `<pre>`,
    // inline `<code>`, and attachment references without duplication or silent truncation (R2-02).
    const collector: BlockCollector = {
      blocks: [],
      textBuffer: [],
      skippedAttachments: 0,
    };
    collectBlocksFromNode(turnEl, collector);
    flushTextBuffer(collector);

    totalSkippedAttachments += collector.skippedAttachments;

    if (collector.blocks.length === 0) {
      return {
        ok: false,
        code: "dom_empty_content",
        message: `第 ${idx + 1} 条消息正文为空（页面结构可能已变化），本次未保存。`,
      };
    }

    let msgHasVisibleText = false;
    for (const blk of collector.blocks) {
      if (blk.kind !== "attachment_ref" && blk.body && blk.body.trim().length > 0) {
        msgHasVisibleText = true;
        anyVisibleNonEmptyText = true;
      }
    }
    if (!msgHasVisibleText && collector.skippedAttachments === 0) {
      return {
        ok: false,
        code: "dom_empty_content",
        message: `第 ${idx + 1} 条消息无可见正文，本次未保存。`,
      };
    }

    messages.push({
      native_id: nativeMsgId,
      position: messages.length,
      role: rawRole,
      model,
      created_at_ms: null,
      blocks: collector.blocks,
    });
  }

  if (messages.length === 0 || !anyVisibleNonEmptyText) {
    return {
      ok: false,
      code: "dom_empty_content",
      message: "提取到的对话正文为空，本次未保存任何内容。",
    };
  }

  const warningCodes: string[] = ["browser_dom_partial_snapshot"];
  if (totalSkippedAttachments > 0) {
    warningCodes.push("browser_capture_attachments_not_archived");
  }
  if (
    searchRoot.querySelector('[data-virtualized="true"]') ||
    searchRoot.querySelector('[data-testid="virtualized-list"]')
  ) {
    warningCodes.push("browser_dom_possibly_virtualized");
  }

  return {
    ok: true,
    payload: {
      schema_version: WEB_CAPTURE_SCHEMA_V1,
      event_id: opts.eventId || generateUuidV4(),
      platform: "chatgpt",
      adapter_id: CHATGPT_ADAPTER_ID,
      adapter_version: CHATGPT_ADAPTER_VERSION,
      evidence: "synthetic_only",
      captured_at_ms: opts.capturedAtMs ?? Date.now(),
      page_url: urlParsed.cleanUrl,
      conversation: {
        native_id: urlParsed.nativeId,
        title,
        completeness: "partial",
        dom_signature_version: CHATGPT_DOM_SIGNATURE_V1,
        messages,
      },
      diagnostics: {
        warning_codes: warningCodes,
        skipped_attachment_count: totalSkippedAttachments,
      },
    },
  };
}
