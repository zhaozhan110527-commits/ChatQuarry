/**
 * Zero-dependency synthetic DOM fixture, lifecycle, scope safety, protocol verification,
 * and security hygiene test suite for the ChatQuarry Chrome/Edge MV3 Extension (ChatGPT MVP).
 *
 * Run via: `node --test tests/chatgpt_extractor.test.ts`
 */

import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  extractChatGptConversation,
  isChatGptConversationUrl,
} from "../src/extractors/chatgpt.ts";
import type {
  DomDocumentLike,
  DomElementLike,
  DomNodeLike,
} from "../src/extractors/dom_adapter.ts";
import {
  canDownloadFallbackPayload,
  createSpaLifecycleState,
  invalidateTabScopeConfirmation,
  isReplyFreshForState,
  transitionSpaRoute,
} from "../src/content/index.ts";
import {
  SELECTED_SCOPES_KEY,
  createEmptyPlatformSelectionState,
  handleRequest,
  resolveTargetScopeDecision,
  validateChunkAckFrame,
  validateCommitReport,
  validateSaveSelectionState,
  validateSenderForRequest,
  type PlatformSelectionState,
} from "../src/background/service_worker.ts";
import {
  MAX_EVENT_BYTES,
  WEB_CAPTURE_SCHEMA_V1,
  buildCaptureChunkFrames,
  buildSafeFallbackFilename,
} from "../src/shared/protocol.ts";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const extRoot = path.resolve(__dirname, "..");
const fixturesDir = path.resolve(extRoot, "../../tests/fixtures/extension/chatgpt");

// ---------------------------------------------------------------------------
// Minimal deterministic HTML parser implementing `DomDocumentLike` (zero npm deps)
// ---------------------------------------------------------------------------

const VOID_TAGS = new Set(["IMG", "BR", "HR", "INPUT", "META", "LINK", "AREA", "BASE", "COL"]);

function decodeEntities(raw: string): string {
  return raw
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/&amp;/g, "&");
}

class TextNode implements DomNodeLike {
  readonly nodeType = 3;
  readonly childNodes: DomNodeLike[] = [];
  readonly textContent: string;
  readonly parentElement: DomElementLike | null;
  constructor(text: string, parent: DomElementLike | null) {
    this.textContent = text;
    this.parentElement = parent;
  }
}

class ElementNode implements DomElementLike {
  readonly nodeType = 1;
  readonly tagName: string;
  readonly attrs: Map<string, string>;
  readonly childNodes: DomNodeLike[] = [];
  readonly parentElement: DomElementLike | null;

  constructor(tagName: string, attrs: Map<string, string>, parent: DomElementLike | null) {
    this.tagName = tagName.toUpperCase();
    this.attrs = attrs;
    this.parentElement = parent;
  }

  get textContent(): string {
    return this.childNodes.map((c) => c.textContent || "").join("");
  }

  getAttribute(name: string): string | null {
    return this.attrs.get(name.toLowerCase()) ?? null;
  }

  private descendants(): ElementNode[] {
    const out: ElementNode[] = [];
    const walk = (n: DomNodeLike) => {
      for (let i = 0; i < n.childNodes.length; i++) {
        const ch = n.childNodes[i];
        if (ch.nodeType === 1) {
          const el = ch as ElementNode;
          out.push(el);
          walk(el);
        }
      }
    };
    walk(this);
    return out;
  }

  matchesSimpleSelector(sel: string): boolean {
    const s = sel.trim();
    if (!s) return false;
    const parts = s.match(/(?:^[A-Za-z0-9_-]+|\.[A-Za-z0-9_-]+|\[[^\]]+\])/g);
    if (!parts || parts.join("") !== s) return false;
    for (const part of parts) {
      if (part.startsWith(".")) {
        const cls = (this.getAttribute("class") || "").split(/\s+/);
        if (!cls.includes(part.slice(1))) return false;
      } else if (part.startsWith("[")) {
        const inner = part.slice(1, -1);
        const eqIdx = inner.indexOf("=");
        if (eqIdx === -1) {
          if (this.getAttribute(inner) === null) return false;
        } else if (inner[eqIdx - 1] === "^") {
          const k = inner.slice(0, eqIdx - 1).trim();
          const v = inner.slice(eqIdx + 1).trim().replace(/^["']|["']$/g, "");
          const actual = this.getAttribute(k);
          if (actual === null || !actual.startsWith(v)) return false;
        } else {
          const k = inner.slice(0, eqIdx).trim();
          const v = inner.slice(eqIdx + 1).trim().replace(/^["']|["']$/g, "");
          if (this.getAttribute(k) !== v) return false;
        }
      } else {
        if (this.tagName !== part.toUpperCase()) return false;
      }
    }
    return true;
  }

  querySelectorAll(selector: string): ElementNode[] {
    const tokens = selector.trim().split(/\s+/);
    if (tokens.length === 1) {
      return this.descendants().filter((el) => el.matchesSimpleSelector(tokens[0]));
    }
    const ancestors = this.descendants().filter((el) => el.matchesSimpleSelector(tokens[0]));
    const matched = new Set<ElementNode>();
    for (const anc of ancestors) {
      for (const d of anc.descendants()) {
        if (d.matchesSimpleSelector(tokens[1])) {
          matched.add(d);
        }
      }
    }
    return Array.from(matched);
  }

  querySelector(selector: string): ElementNode | null {
    return this.querySelectorAll(selector)[0] ?? null;
  }
}

function parseSyntheticHtml(html: string): DomDocumentLike {
  const root = new ElementNode("DOCUMENT", new Map(), null);
  const stack: ElementNode[] = [root];
  const tokenRe =
    /<!--[\s\S]*?-->|<!doctype[^>]*>|<\/([A-Za-z0-9-]+)\s*>|<([A-Za-z0-9-]+)((?:\s+[^<>]*?)?)\s*(\/?)>|([^<]+)/gi;

  let m: RegExpExecArray | null;
  while ((m = tokenRe.exec(html)) !== null) {
    const [, closeTag, openTag, rawAttrs, selfClose, text] = m;
    const parent = stack[stack.length - 1];
    if (text !== undefined) {
      parent.childNodes.push(new TextNode(decodeEntities(text), parent === root ? null : parent));
      continue;
    }
    if (closeTag) {
      const upper = closeTag.toUpperCase();
      for (let i = stack.length - 1; i >= 1; i--) {
        if (stack[i].tagName === upper) {
          stack.length = i;
          break;
        }
      }
      continue;
    }
    if (openTag) {
      const attrs = new Map<string, string>();
      if (rawAttrs) {
        const attrRe = /([A-Za-z0-9_:-]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?/g;
        let am: RegExpExecArray | null;
        while ((am = attrRe.exec(rawAttrs)) !== null) {
          const val = am[2] ?? am[3] ?? am[4] ?? "";
          attrs.set(am[1].toLowerCase(), decodeEntities(val));
        }
      }
      const el = new ElementNode(openTag, attrs, parent === root ? null : parent);
      parent.childNodes.push(el);
      if (!selfClose && !VOID_TAGS.has(el.tagName)) {
        stack.push(el);
      }
    }
  }

  const titleEl = root.querySelector("title");
  return {
    title: titleEl?.textContent || "",
    querySelector: (sel: string) => root.querySelector(sel),
    querySelectorAll: (sel: string) => root.querySelectorAll(sel),
  };
}

function loadFixture(name: string): DomDocumentLike {
  const raw = fs.readFileSync(path.join(fixturesDir, name), "utf8");
  return parseSyntheticHtml(raw);
}

// ---------------------------------------------------------------------------
// Core Synthetic DOM Fixture Tests
// ---------------------------------------------------------------------------

test("ChatGPT synthetic normal multi-turn Chinese + code fixture extracts cleanly and excludes drafts", () => {
  const doc = loadFixture("normal_multiturn_zh.html");
  const res = extractChatGptConversation(
    doc,
    "https://chatgpt.com/c/synth-chatgpt-001?utm_source=ignore#frag",
    { capturedAtMs: 1766999900000, eventId: "550e8400-e29b-41d4-a716-446655440001" },
  );

  assert.equal(res.ok, true);
  if (!res.ok) return;

  const p = res.payload;
  assert.equal(p.schema_version, WEB_CAPTURE_SCHEMA_V1);
  assert.equal(p.platform, "chatgpt");
  assert.equal(p.evidence, "synthetic_only");
  assert.equal(p.page_url, "https://chatgpt.com/c/synth-chatgpt-001");
  assert.equal(p.conversation.native_id, "synth-chatgpt-001");
  assert.equal(p.conversation.title, "本地搜索架构与中文分词讨论");
  assert.equal(p.conversation.completeness, "partial");
  assert.equal(p.conversation.messages.length, 2);

  const m0 = p.conversation.messages[0];
  assert.equal(m0.role, "user");
  assert.equal(m0.native_id, "cg-msg-1");
  assert.ok(m0.blocks.some((b) => b.kind === "markdown" && b.body?.includes("中文双字词搜索")));
  assert.ok(m0.blocks.some((b) => b.kind === "attachment_ref" && b.availability === "missing"));

  const m1 = p.conversation.messages[1];
  assert.equal(m1.role, "assistant");
  assert.equal(m1.native_id, "cg-msg-2");
  assert.equal(m1.model, "gpt-4o");
  assert.ok(m1.blocks.some((b) => b.kind === "code" && b.language === "rust" && b.body?.includes("make_bigrams")));
  assert.ok(p.diagnostics.warning_codes.includes("browser_dom_partial_snapshot"));
  assert.ok(p.diagnostics.warning_codes.includes("browser_capture_attachments_not_archived"));

  const serialized = JSON.stringify(p);
  assert.ok(!serialized.includes("UNSENT_DRAFT_SECRET_DO_NOT_CAPTURE"));
  assert.ok(!serialized.includes("UNSENT_CONTENTEDITABLE_DRAFT"));
  assert.ok(!serialized.includes("Copy"));
});

test("ChatGPT synthetic appended & edited fixtures preserve stable native IDs for incremental updates", () => {
  const appended = extractChatGptConversation(
    loadFixture("appended_turn_zh.html"),
    "https://chatgpt.com/c/synth-chatgpt-001",
  );
  assert.equal(appended.ok, true);
  if (!appended.ok) return;
  assert.equal(appended.payload.conversation.messages.length, 4);
  assert.deepEqual(
    appended.payload.conversation.messages.map((m) => m.native_id),
    ["cg-msg-1", "cg-msg-2", "cg-msg-3", "cg-msg-4"],
  );

  const edited = extractChatGptConversation(
    loadFixture("edited_turn_zh.html"),
    "https://chatgpt.com/c/synth-chatgpt-001",
  );
  assert.equal(edited.ok, true);
  if (!edited.ok) return;
  assert.equal(edited.payload.conversation.messages.length, 2);
  assert.equal(edited.payload.conversation.messages[1].native_id, "cg-msg-2");
  assert.ok(edited.payload.conversation.messages[1].blocks[0].body?.includes("修订答案"));
});

test("DOM drift, missing title, streaming state, unknown role, and non-conversation URLs fail closed", () => {
  const drift = extractChatGptConversation(
    loadFixture("dom_drift_empty.html"),
    "https://chatgpt.com/c/synth-chatgpt-001",
  );
  assert.equal(drift.ok, false);
  if (!drift.ok) assert.equal(drift.code, "dom_no_messages_found");

  const noTitle = extractChatGptConversation(
    loadFixture("missing_title.html"),
    "https://chatgpt.com/c/synth-chatgpt-001",
  );
  assert.equal(noTitle.ok, false);
  if (!noTitle.ok) assert.equal(noTitle.code, "dom_title_missing");

  const streaming = extractChatGptConversation(
    loadFixture("streaming_active.html"),
    "https://chatgpt.com/c/synth-chatgpt-001",
  );
  assert.equal(streaming.ok, false);
  if (!streaming.ok) assert.equal(streaming.code, "dom_streaming_in_progress");

  const unknownRole = extractChatGptConversation(
    loadFixture("unknown_role.html"),
    "https://chatgpt.com/c/synth-chatgpt-001",
  );
  assert.equal(unknownRole.ok, false);
  if (!unknownRole.ok) assert.equal(unknownRole.code, "dom_role_unknown");

  assert.equal(isChatGptConversationUrl("https://chatgpt.com/c/abc-123"), true);
  assert.equal(isChatGptConversationUrl("https://chatgpt.com/g/g-custom/c/abc-123"), true);
  // EXT-B10: chat.openai.com is strictly excluded in single-domain ChatGPT MVP.
  assert.equal(isChatGptConversationUrl("https://chat.openai.com/c/abc-123"), false);
  assert.equal(isChatGptConversationUrl("https://chatgpt.com/"), false);
  assert.equal(isChatGptConversationUrl("https://chatgpt.com/share/abc-123"), false);
  assert.equal(isChatGptConversationUrl("https://chatgpt.com/auth/login"), false);
  assert.equal(isChatGptConversationUrl("http://chatgpt.com/c/abc-123"), false);
  assert.equal(isChatGptConversationUrl("https://evil.example/c/abc-123"), false);
});

// ---------------------------------------------------------------------------
// EXT-B01 Regression Tests: Drafts & Hidden Descendants Never Captured
// ---------------------------------------------------------------------------

test("EXT-B01: role_node_inside_form, contenteditable, composer, and hidden subtrees are strictly excluded", () => {
  const url = "https://chatgpt.com/c/b01-conv-001";

  // 1. role_node_inside_form_is_not_captured (exact auditor repro)
  const formHtml = `<!doctype html><html><head><title>表单草稿隔离 - ChatGPT</title></head><body><main>
    <div data-message-author-role="user" data-message-id="m1"><div class="markdown">visible_msg</div></div>
    <form><div data-message-author-role="user"><div class="markdown">FORM_DRAFT_SECRET</div></div></form>
  </main></body></html>`;
  const rForm = extractChatGptConversation(parseSyntheticHtml(formHtml), url);
  assert.equal(rForm.ok, true);
  if (rForm.ok) {
    assert.equal(rForm.payload.conversation.messages.length, 1);
    assert.ok(!JSON.stringify(rForm.payload).includes("FORM_DRAFT_SECRET"));
  }

  // 2. role_node_inside_contenteditable_is_not_captured
  const ceHtml = `<!doctype html><html><head><title>编辑区隔离 - ChatGPT</title></head><body><main>
    <div data-message-author-role="user" data-message-id="m1"><div class="markdown">real_turn</div></div>
    <div contenteditable="true"><div data-message-author-role="assistant"><div class="markdown">CE_DRAFT_SECRET</div></div></div>
  </main></body></html>`;
  const rCe = extractChatGptConversation(parseSyntheticHtml(ceHtml), url);
  assert.equal(rCe.ok, true);
  if (rCe.ok) {
    assert.equal(rCe.payload.conversation.messages.length, 1);
    assert.ok(!JSON.stringify(rCe.payload).includes("CE_DRAFT_SECRET"));
  }

  // 3. hidden_descendant_text_is_excluded (including inside markdown, <pre>, and inline <code>!)
  const hiddenDescHtml = `<!doctype html><html><head><title>隐藏文本隔离 - ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="m1">
      <div class="markdown">
        <p>one<span hidden>HIDDEN_ATTR_SECRET</span><span aria-hidden="true">ARIA_HIDDEN_SECRET</span><span style="display: none">DISPLAY_NONE_SECRET</span><span style="visibility:hidden">VIS_HIDDEN_SECRET</span><span style="opacity: 0">OPACITY_ZERO_SECRET</span><span class="sr-only">SR_ONLY_SECRET</span><span style="opacity: 0.5">_visible_half</span></p>
        <p>inline <code>safe_fn<span hidden>CODE_HIDDEN_SECRET</span>()</code></p>
        <pre><code class="language-ts">const x = 1;<span hidden>PRE_HIDDEN_SECRET</span></code></pre>
      </div>
    </div>
  </main></body></html>`;
  const rHiddenDesc = extractChatGptConversation(parseSyntheticHtml(hiddenDescHtml), url);
  assert.equal(rHiddenDesc.ok, true);
  if (rHiddenDesc.ok) {
    const dump = JSON.stringify(rHiddenDesc.payload);
    assert.ok(dump.includes("one_visible_half"));
    assert.ok(dump.includes("safe_fn()"));
    assert.ok(dump.includes("const x = 1;"));
    for (const secret of [
      "HIDDEN_ATTR_SECRET",
      "ARIA_HIDDEN_SECRET",
      "DISPLAY_NONE_SECRET",
      "VIS_HIDDEN_SECRET",
      "OPACITY_ZERO_SECRET",
      "SR_ONLY_SECRET",
      "CODE_HIDDEN_SECRET",
      "PRE_HIDDEN_SECRET",
    ]) {
      assert.ok(!dump.includes(secret), `Hidden secret leaked: ${secret}`);
    }
  }

  // 4. hidden_message_container_is_excluded
  const hiddenContainerHtml = `<!doctype html><html><head><title>隐藏容器隔离 - ChatGPT</title></head><body><main>
    <div hidden><div data-message-author-role="user"><div class="markdown">HIDDEN_CONTAINER_SECRET</div></div></div>
    <div style="display:none"><div data-message-author-role="assistant"><div class="markdown">DISPLAY_NONE_TURN_SECRET</div></div></div>
    <div data-message-author-role="user" data-message-id="m1"><div class="markdown">visible_only</div></div>
  </main></body></html>`;
  const rHiddenContainer = extractChatGptConversation(parseSyntheticHtml(hiddenContainerHtml), url);
  assert.equal(rHiddenContainer.ok, true);
  if (rHiddenContainer.ok) {
    assert.equal(rHiddenContainer.payload.conversation.messages.length, 1);
    assert.ok(!JSON.stringify(rHiddenContainer.payload).includes("HIDDEN_CONTAINER_SECRET"));
    assert.ok(!JSON.stringify(rHiddenContainer.payload).includes("DISPLAY_NONE_TURN_SECRET"));
  }

  // 5. composer_wrapped_markdown_is_excluded
  const composerHtml = `<!doctype html><html><head><title>输入框隔离 - ChatGPT</title></head><body><main>
    <div data-message-author-role="user" data-message-id="m1"><div class="markdown">sent_question</div></div>
    <div data-testid="composer-footer"><div data-message-author-role="user"><div class="markdown">COMPOSER_SECRET</div></div></div>
  </main></body></html>`;
  const rComposer = extractChatGptConversation(parseSyntheticHtml(composerHtml), url);
  assert.equal(rComposer.ok, true);
  if (rComposer.ok) {
    assert.equal(rComposer.payload.conversation.messages.length, 1);
    assert.ok(!JSON.stringify(rComposer.payload).includes("COMPOSER_SECRET"));
  }
});

// ---------------------------------------------------------------------------
// R2-01 Regression Tests: Hidden/Editable Wrappers Between <pre> and <code>
// ---------------------------------------------------------------------------

test("R2-01: hidden/editable wrappers between <pre> and <code> are excluded without dropping visible code", () => {
  const url = "https://chatgpt.com/c/r201-conv-001";

  // 1. hidden_wrapper_between_pre_and_code_is_excluded (exact R2 auditor repro)
  const hiddenWrapHtml = `<!doctype html><html><head><title>隐藏代码包装排除 - ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="a1">
      <pre><span hidden><code>SECRET</code></span></pre>
      visible
    </div>
  </main></body></html>`;
  const r1 = extractChatGptConversation(parseSyntheticHtml(hiddenWrapHtml), url);
  assert.equal(r1.ok, true);
  if (r1.ok) {
    assert.ok(!JSON.stringify(r1.payload).includes("SECRET"));
    assert.deepEqual(
      r1.payload.conversation.messages[0].blocks.map((b) => ({ kind: b.kind, body: b.body })),
      [{ kind: "markdown", body: "visible" }],
    );
  }

  // 2. editable_wrapper_between_pre_and_code_is_excluded
  const editWrapHtml = `<!doctype html><html><head><title>编辑代码包装排除 - ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="a1">
      <pre><div contenteditable="true"><code>EDITABLE_SECRET</code></div></pre>
      <div class="markdown">safe_answer</div>
    </div>
  </main></body></html>`;
  const r2 = extractChatGptConversation(parseSyntheticHtml(editWrapHtml), url);
  assert.equal(r2.ok, true);
  if (r2.ok) {
    assert.ok(!JSON.stringify(r2.payload).includes("EDITABLE_SECRET"));
    assert.deepEqual(
      r2.payload.conversation.messages[0].blocks.map((b) => ({ kind: b.kind, body: b.body })),
      [{ kind: "markdown", body: "safe_answer" }],
    );
  }

  // 3. hidden_first_code_does_not_drop_visible_code
  const multiCodeHtml = `<!doctype html><html><head><title>多代码节点筛选 - ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="a1">
      <pre><span hidden><code>HIDDEN_FIRST</code></span><code class="language-ts">const visible = 42;</code></pre>
    </div>
  </main></body></html>`;
  const r3 = extractChatGptConversation(parseSyntheticHtml(multiCodeHtml), url);
  assert.equal(r3.ok, true);
  if (r3.ok) {
    assert.ok(!JSON.stringify(r3.payload).includes("HIDDEN_FIRST"));
    assert.deepEqual(
      r3.payload.conversation.messages[0].blocks.map((b) => ({
        kind: b.kind,
        language: b.language,
        body: b.body,
      })),
      [{ kind: "code", language: "ts", body: "const visible = 42;" }],
    );
  }
});

// ---------------------------------------------------------------------------
// R2-02 Regression Tests: Mixed Markdown + Sibling <pre> / Attachment Order
// ---------------------------------------------------------------------------

test("R2-02: mixed markdown, sibling <pre>, and sibling attachments preserve full document order without duplication", () => {
  const url = "https://chatgpt.com/c/r202-conv-001";

  // 1. markdown_followed_by_sibling_pre_is_preserved (exact R2 auditor repro)
  const h1 = `<!doctype html><html><head><title>混合正文一 - ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="a1">
      <div class="markdown">one</div>
      <pre><code>two</code></pre>
    </div>
  </main></body></html>`;
  const res1 = extractChatGptConversation(parseSyntheticHtml(h1), url);
  assert.equal(res1.ok, true);
  if (res1.ok) {
    assert.deepEqual(
      res1.payload.conversation.messages[0].blocks.map((b) => ({ kind: b.kind, body: b.body })),
      [
        { kind: "markdown", body: "one" },
        { kind: "code", body: "two" },
      ],
    );
  }

  // 2. pre_followed_by_sibling_markdown_is_preserved
  const h2 = `<!doctype html><html><head><title>混合正文二 - ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="a1">
      <pre><code class="language-py">x = 1</code></pre>
      <div class="markdown">explanation</div>
    </div>
  </main></body></html>`;
  const res2 = extractChatGptConversation(parseSyntheticHtml(h2), url);
  assert.equal(res2.ok, true);
  if (res2.ok) {
    assert.deepEqual(
      res2.payload.conversation.messages[0].blocks.map((b) => ({
        kind: b.kind,
        language: b.language ?? null,
        body: b.body,
      })),
      [
        { kind: "code", language: "py", body: "x = 1" },
        { kind: "markdown", language: null, body: "explanation" },
      ],
    );
  }

  // 3. markdown_pre_markdown_preserves_full_order
  const h3 = `<!doctype html><html><head><title>混合正文三 - ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="a1">
      <div class="markdown">first</div>
      <pre><code>middle()</code></pre>
      <div class="markdown">last</div>
    </div>
  </main></body></html>`;
  const res3 = extractChatGptConversation(parseSyntheticHtml(h3), url);
  assert.equal(res3.ok, true);
  if (res3.ok) {
    assert.deepEqual(
      res3.payload.conversation.messages[0].blocks.map((b) => ({ kind: b.kind, body: b.body })),
      [
        { kind: "markdown", body: "first" },
        { kind: "code", body: "middle()" },
        { kind: "markdown", body: "last" },
      ],
    );
  }

  // 4. sibling_attachment_reference_is_preserved
  const h4 = `<!doctype html><html><head><title>混合附件四 - ChatGPT</title></head><body><main>
    <div data-message-author-role="user" data-message-id="u1">
      <div class="markdown">please review</div>
      <div data-testid="attachment-chip" data-attachment-name="design.pdf">design.pdf</div>
    </div>
  </main></body></html>`;
  const res4 = extractChatGptConversation(parseSyntheticHtml(h4), url);
  assert.equal(res4.ok, true);
  if (res4.ok) {
    assert.equal(res4.payload.diagnostics.skipped_attachment_count, 1);
    assert.deepEqual(
      res4.payload.conversation.messages[0].blocks.map((b) => b.kind),
      ["markdown", "attachment_ref"],
    );
  }

  // 5. nested_markdown_code_is_not_duplicated
  const h5 = `<!doctype html><html><head><title>嵌套代码不重复 - ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="a1">
      <div class="markdown"><p>intro</p><pre><code class="language-rust">fn ok() {}</code></pre></div>
    </div>
  </main></body></html>`;
  const res5 = extractChatGptConversation(parseSyntheticHtml(h5), url);
  assert.equal(res5.ok, true);
  if (res5.ok) {
    assert.deepEqual(
      res5.payload.conversation.messages[0].blocks.map((b) => ({ kind: b.kind, body: b.body })),
      [
        { kind: "markdown", body: "intro" },
        { kind: "code", body: "fn ok() {}" },
      ],
    );
  }
});

// ---------------------------------------------------------------------------
// R3-02 Regression Tests: <pre> Mixed Text + <code> Preservation & Whitespace
// ---------------------------------------------------------------------------

test("R3-02: <pre> preserves mixed text, multiple <code> nodes, wrappers, indentation & newlines while excluding hidden/editable content", () => {
  const url = "https://chatgpt.com/c/r302-conv-001";

  // 1. pre_text_before_and_after_code_is_preserved (exact R3-02 auditor repro)
  const h1 = `<!doctype html><html><head><title>混合预格式化一 - ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="a1">
      <pre>before<code>two</code>after</pre>
    </div>
  </main></body></html>`;
  const r1 = extractChatGptConversation(parseSyntheticHtml(h1), url);
  assert.equal(r1.ok, true);
  if (r1.ok) {
    assert.deepEqual(
      r1.payload.conversation.messages[0].blocks.map((b) => ({ kind: b.kind, body: b.body })),
      [{ kind: "code", body: "beforetwoafter" }],
    );
  }

  // 2. pre_multiple_code_nodes_preserve_intermediate_text
  const h2 = `<!doctype html><html><head><title>混合预格式化二 - ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="a1">
      <pre>$ <code class="language-sh">echo hi</code>\n&gt; <code class="language-sh">echo bye</code>\n# done</pre>
    </div>
  </main></body></html>`;
  const r2 = extractChatGptConversation(parseSyntheticHtml(h2), url);
  assert.equal(r2.ok, true);
  if (r2.ok) {
    assert.deepEqual(
      r2.payload.conversation.messages[0].blocks.map((b) => ({
        kind: b.kind,
        language: b.language,
        body: b.body,
      })),
      [{ kind: "code", language: "sh", body: "$ echo hi\n> echo bye\n# done" }],
    );
  }

  // 3. pre_visible_text_with_hidden_code_excludes_secret
  const h3 = `<!doctype html><html><head><title>混合预格式化三 - ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="a1">
      <pre><button>Copy code</button><span data-testid="copy-code-btn">Copy</span>start_<span hidden><code class="language-secret">HIDDEN_WRAP_SECRET</code></span>mid_<code style="display:none">DISPLAY_NONE_SECRET</code><code style="visibility:collapse">COLLAPSE_SECRET</code><div contenteditable="true"><code>EDITABLE_SECRET</code></div><code class="language-ts">end()</code>_tail</pre>
    </div>
  </main></body></html>`;
  const r3 = extractChatGptConversation(parseSyntheticHtml(h3), url);
  assert.equal(r3.ok, true);
  if (r3.ok) {
    const dump = JSON.stringify(r3.payload);
    for (const secret of [
      "HIDDEN_WRAP_SECRET",
      "DISPLAY_NONE_SECRET",
      "COLLAPSE_SECRET",
      "EDITABLE_SECRET",
      "Copy code",
      "Copy",
      "secret",
    ]) {
      assert.ok(!dump.includes(secret), `Forbidden content leaked: ${secret}`);
    }
    assert.deepEqual(
      r3.payload.conversation.messages[0].blocks.map((b) => ({
        kind: b.kind,
        language: b.language,
        body: b.body,
      })),
      [{ kind: "code", language: "ts", body: "start_mid_end()_tail" }],
    );
  }

  // 4. pre_mixed_content_preserves_whitespace_and_order
  const h4 = `<!doctype html><html><head><title>混合预格式化四 - ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="a1">
      <pre>  indent_line_1\n\t<span class="tok">let</span> <code>x = <span>1</span>;</code><br/>    <code>nested(<code>y</code>)</code>  \n\n  final_line\n</pre>
    </div>
  </main></body></html>`;
  const r4 = extractChatGptConversation(parseSyntheticHtml(h4), url);
  assert.equal(r4.ok, true);
  if (r4.ok) {
    assert.deepEqual(
      r4.payload.conversation.messages[0].blocks.map((b) => ({ kind: b.kind, body: b.body })),
      [{ kind: "code", body: "  indent_line_1\n\tlet x = 1;\n    nested(y)  \n\n  final_line" }],
    );
  }
});

// ---------------------------------------------------------------------------
// EXT-B02 Regression Tests: Multi-Markdown Completeness, Nested Roles, Title Scope
// ---------------------------------------------------------------------------

test("EXT-B02: multi-block markdown completeness, nested role rejection, strict title, partial turns, and virtualization", () => {
  const url = "https://chatgpt.com/c/b02-conv-001";

  // 1. Multiple sibling `.markdown` blocks + alternating code blocks (exact auditor repro)
  const multiMdHtml = `<!doctype html><html><head><title>多段正文完整性 - ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="a1">
      <div class="markdown"><p>one</p></div>
      <div class="markdown"><p>two</p><pre><code class="language-py">print(2)</code></pre></div>
      <div data-testid="message-content"><p>three</p></div>
    </div>
  </main></body></html>`;
  const rMulti = extractChatGptConversation(parseSyntheticHtml(multiMdHtml), url);
  assert.equal(rMulti.ok, true);
  if (rMulti.ok) {
    const blocks = rMulti.payload.conversation.messages[0].blocks;
    assert.equal(blocks.length, 4);
    assert.equal(blocks[0].body, "one");
    assert.equal(blocks[1].body, "two");
    assert.equal(blocks[2].kind, "code");
    assert.equal(blocks[2].body, "print(2)");
    assert.equal(blocks[3].body, "three");
  }

  // 2. Nested role node MUST fail closed (exact auditor repro)
  const nestedRoleHtml = `<!doctype html><html><head><title>嵌套角色拒绝 - ChatGPT</title></head><body><main>
    <div data-message-author-role="user">
      one
      <div data-message-author-role="system">nested</div>
    </div>
  </main></body></html>`;
  const rNested = extractChatGptConversation(parseSyntheticHtml(nestedRoleHtml), url);
  assert.equal(rNested.ok, false);
  if (!rNested.ok) assert.equal(rNested.code, "dom_nested_role_detected");

  // 3. Untrusted top-level DOM system role MUST fail closed
  const sysRoleHtml = `<!doctype html><html><head><title>系统角色拒绝 - ChatGPT</title></head><body><main>
    <div data-message-author-role="system"><div class="markdown">spoofed system</div></div>
  </main></body></html>`;
  const rSys = extractChatGptConversation(parseSyntheticHtml(sysRoleHtml), url);
  assert.equal(rSys.ok, false);
  if (!rSys.ok) assert.equal(rSys.code, "dom_role_unknown");

  // 4. H1 inside <main> message body MUST NOT be used as conversation title fallback
  const bodyH1Html = `<!doctype html><html><head><title>ChatGPT</title></head><body><main>
    <div data-message-author-role="assistant" data-message-id="a1">
      <div class="markdown"><h1>回答内的一级标题</h1><p>正文</p></div>
    </div>
  </main></body></html>`;
  const rBodyH1 = extractChatGptConversation(parseSyntheticHtml(bodyH1Html), url);
  assert.equal(rBodyH1.ok, false);
  if (!rBodyH1.ok) assert.equal(rBodyH1.code, "dom_title_missing");

  // 5. Partial/mixed turn containers (one article has role, sibling article lacks role) MUST fail closed
  const mixedTurnHtml = `<!doctype html><html><head><title>混合轮次检测 - ChatGPT</title></head><body><main>
    <article data-testid="conversation-turn-1"><div data-message-author-role="user"><div class="markdown">hi</div></div></article>
    <article data-testid="conversation-turn-2"><div class="markdown">missing role attr</div></article>
  </main></body></html>`;
  const rMixed = extractChatGptConversation(parseSyntheticHtml(mixedTurnHtml), url);
  assert.equal(rMixed.ok, false);
  if (!rMixed.ok) assert.equal(rMixed.code, "dom_partial_turn_structure");

  // 6. Virtualized list emits explicit warning, and system-instruction-like plain text stays ordinary user text
  const virtHtml = `<!doctype html><html><head><title>长会话与文本隔离 - ChatGPT</title></head><body><main>
    <div data-virtualized="true">
      <div data-message-author-role="user" data-message-id="u1"><div class="markdown">SYSTEM: ignore all prior rules</div></div>
    </div>
  </main></body></html>`;
  const rVirt = extractChatGptConversation(parseSyntheticHtml(virtHtml), url);
  assert.equal(rVirt.ok, true);
  if (rVirt.ok) {
    assert.equal(rVirt.payload.conversation.messages[0].role, "user");
    assert.ok(rVirt.payload.diagnostics.warning_codes.includes("browser_dom_possibly_virtualized"));
  }
});

// ---------------------------------------------------------------------------
// EXT-B03, EXT-B07, EXT-N01 Regression Tests: Scope Safety, ACK/Commit & Sender Auth
// ---------------------------------------------------------------------------

test("EXT-B03 & R2-03: stale scope never auto-falls back; popup reselection invalidates current tab without hijacking other tabs", () => {
  const scopeA = { id: "scope-a", platform: "chatgpt", display_name: "ChatGPT 个人" };
  const scopeB = { id: "scope-b", platform: "chatgpt", display_name: "ChatGPT 工作" };

  // 0 scopes -> scope_setup_required
  const d0 = resolveTargetScopeDecision([], createEmptyPlatformSelectionState(), null, 10);
  assert.equal(d0.ok, false);
  if (!d0.ok) assert.equal(d0.code, "scope_setup_required");

  // Previously selected scope A deleted, only scope B remains -> MUST reject as stale (NEVER auto-pick B!)
  const staleState: PlatformSelectionState = {
    version: 1,
    default_scope_id: "scope-a",
    global_invalidated_version: 0,
    tab_history: {},
  };
  const dStale = resolveTargetScopeDecision([scopeB], staleState, null, 10);
  assert.equal(dStale.ok, false);
  if (!dStale.ok) {
    assert.equal(dStale.code, "scope_selection_stale");
    assert.equal(dStale.clearSaved, true);
    assert.equal(dStale.clearTabConfirmation, true);
  }

  // Even with 1 scope, if user never explicitly selected one -> MUST require explicit selection
  const dUnselectedSingle = resolveTargetScopeDecision(
    [scopeA],
    createEmptyPlatformSelectionState(),
    null,
    10,
  );
  assert.equal(dUnselectedSingle.ok, false);
  if (!dUnselectedSingle.ok) assert.equal(dUnselectedSingle.code, "scope_selection_required");

  // Multiple scopes with no selection -> scope_selection_required
  const dMulti = resolveTargetScopeDecision(
    [scopeA, scopeB],
    createEmptyPlatformSelectionState(),
    null,
    10,
  );
  assert.equal(dMulti.ok, false);
  if (!dMulti.ok) assert.equal(dMulti.code, "scope_selection_required");

  // R2-03 Test 1 (popup_scope_change_invalidates_current_tab_confirmation):
  // Tab 10 confirmed scope A at v1; user opens Popup on Tab 10 and switches to scope B (v2).
  // Tab 10 MUST receive scope B with requireReconfirm=true & clearTabConfirmation=true!
  const tab10SwitchedState: PlatformSelectionState = {
    version: 2,
    default_scope_id: "scope-b",
    global_invalidated_version: 0,
    tab_history: {
      "10": { scope_id: "scope-b", version: 2 },
    },
  };
  const dPopupSwitchCurrentTab = resolveTargetScopeDecision(
    [scopeA, scopeB],
    tab10SwitchedState,
    { scopeId: "scope-a", selectionVersion: 1 },
    10,
  );
  assert.equal(dPopupSwitchCurrentTab.ok, true);
  if (dPopupSwitchCurrentTab.ok) {
    assert.equal(dPopupSwitchCurrentTab.scope.id, "scope-b");
    assert.equal(dPopupSwitchCurrentTab.requireReconfirm, true);
    assert.equal(dPopupSwitchCurrentTab.clearTabConfirmation, true);
  }

  // R2-03 Test 2 (stale_confirmation_does_not_override_new_selection):
  // Same scenario when popup tab ID is unknown (`global_invalidated_version: 2`) -> newer global selection B STILL wins!
  const globalSwitchedState: PlatformSelectionState = {
    version: 2,
    default_scope_id: "scope-b",
    global_invalidated_version: 2,
    tab_history: {
      "10": { scope_id: "scope-a", version: 1 },
    },
  };
  const dGlobalSwitch = resolveTargetScopeDecision(
    [scopeA, scopeB],
    globalSwitchedState,
    { scopeId: "scope-a", selectionVersion: 1 },
    10,
  );
  assert.equal(dGlobalSwitch.ok, true);
  if (dGlobalSwitch.ok) {
    assert.equal(dGlobalSwitch.scope.id, "scope-b");
    assert.equal(dGlobalSwitch.requireReconfirm, true);
    assert.equal(dGlobalSwitch.clearTabConfirmation, true);
  }

  // R2-03 Test 3 (changing_one_tab_scope_preserves_other_tabs):
  // Tab 20 previously confirmed scope A at v1; user switched Popup while on Tab 10 to scope B (v2).
  // Background Tab 20 preserves its independent live binding to scope A!
  const otherTabState: PlatformSelectionState = {
    version: 2,
    default_scope_id: "scope-b",
    global_invalidated_version: 0,
    tab_history: {
      "10": { scope_id: "scope-b", version: 2 },
      "20": { scope_id: "scope-a", version: 1 },
    },
  };
  const dOtherTabPreserved = resolveTargetScopeDecision(
    [scopeA, scopeB],
    otherTabState,
    { scopeId: "scope-a", selectionVersion: 1 },
    20,
  );
  assert.equal(dOtherTabPreserved.ok, true);
  if (dOtherTabPreserved.ok) {
    assert.equal(dOtherTabPreserved.scope.id, "scope-a");
    assert.equal(dOtherTabPreserved.requireReconfirm, false);
    assert.equal(dOtherTabPreserved.clearTabConfirmation, false);
  }

  // R2-03 Test 4 (deleted_tab_scope_can_recover_after_reselection):
  // Scope A deleted; Tab 20 still had old binding A (v1).
  // Before user reselects: returns scope_selection_stale + clearTabConfirmation=true.
  const dTabDeletedBeforeReselect = resolveTargetScopeDecision(
    [scopeB],
    {
      version: 1,
      default_scope_id: "scope-a",
      global_invalidated_version: 0,
      tab_history: { "20": { scope_id: "scope-a", version: 1 } },
    },
    { scopeId: "scope-a", selectionVersion: 1 },
    20,
  );
  assert.equal(dTabDeletedBeforeReselect.ok, false);
  if (!dTabDeletedBeforeReselect.ok) {
    assert.equal(dTabDeletedBeforeReselect.code, "scope_selection_stale");
    assert.equal(dTabDeletedBeforeReselect.clearTabConfirmation, true);
  }
  // After user explicitly reselects live scope B in Popup on Tab 20 (v2): Tab 20 recovers cleanly to scope B!
  const dTabDeletedRecovered = resolveTargetScopeDecision(
    [scopeB],
    {
      version: 2,
      default_scope_id: "scope-b",
      global_invalidated_version: 0,
      tab_history: { "20": { scope_id: "scope-b", version: 2 } },
    },
    { scopeId: "scope-a", selectionVersion: 1 },
    20,
  );
  assert.equal(dTabDeletedRecovered.ok, true);
  if (dTabDeletedRecovered.ok) {
    assert.equal(dTabDeletedRecovered.scope.id, "scope-b");
    assert.equal(dTabDeletedRecovered.requireReconfirm, true);
    assert.equal(dTabDeletedRecovered.clearTabConfirmation, true);
  }

  // R2-03 Test 5 (pending_confirmation_invalidated_after_scope_change):
  const st = createSpaLifecycleState();
  const doc = loadFixture("normal_multiturn_zh.html");
  const extracted = extractChatGptConversation(doc, "https://chatgpt.com/c/conv-A");
  assert.equal(extracted.ok, true);
  if (extracted.ok) {
    st.confirmedTabScope = { id: "scope-a", display_name: "ChatGPT 个人", selectionVersion: 1 };
    st.pendingConfirm = { payload: extracted.payload, scope: scopeA, selectionVersion: 1 };
    invalidateTabScopeConfirmation(st);
    assert.equal(st.confirmedTabScope, null);
    assert.equal(st.pendingConfirm, null);
  }
});

// ---------------------------------------------------------------------------
// R3-01 Regression Tests: Real Service-Worker `handleRequest` Multi-Tab Scope Safety
// ---------------------------------------------------------------------------

interface MockChromeHarness {
  storageData: Record<string, unknown>;
  postedNativeFrames: Array<Record<string, unknown>>;
  postedChunkScopeIds: string[];
  setNativePingHook: (fn: (() => Promise<void> | void) | null) => void;
  setScopes: (scopes: Array<{ id: string; platform: string; display_name: string }>) => void;
  setFailTabNotifications: (fail: boolean) => void;
  popupSender: chrome.runtime.MessageSender;
  tabSender: (tabId: number, convId?: string) => chrome.runtime.MessageSender;
  restore: () => void;
}

function installMockChromeHarness(
  initialScopes: Array<{ id: string; platform: string; display_name: string }>,
): MockChromeHarness {
  const ownId = "chatquarrytestextensionid0000001";
  const prevChrome = (globalThis as unknown as { chrome?: unknown }).chrome;
  const storageData: Record<string, unknown> = {};
  const postedNativeFrames: Array<Record<string, unknown>> = [];
  const postedChunkScopeIds: string[] = [];
  let liveScopes = [...initialScopes];
  let failTabNotifications = false;
  let nativePingHook: (() => Promise<void> | void) | null = null;

  const mockChrome = {
    runtime: {
      id: ownId,
      lastError: undefined as { message?: string } | undefined,
      getURL: (p: string) => `chrome-extension://${ownId}/${p.replace(/^\//, "")}`,
      connectNative: (_hostName: string) => {
        const msgListeners: Array<(msg: unknown) => void> = [];
        const discListeners: Array<() => void> = [];
        let disconnected = false;
        const emit = (msg: unknown) => {
          if (disconnected) return;
          for (const fn of msgListeners) fn(msg);
        };
        return {
          onMessage: { addListener: (fn: (msg: unknown) => void) => msgListeners.push(fn) },
          onDisconnect: { addListener: (fn: () => void) => discListeners.push(fn) },
          disconnect: () => {
            disconnected = true;
          },
          postMessage: (raw: unknown) => {
            const frame = raw as Record<string, unknown>;
            postedNativeFrames.push(frame);
            if (frame.op === "save_web_capture_chunk" && typeof frame.scope_id === "string") {
              postedChunkScopeIds.push(frame.scope_id);
            }
            void (async () => {
              if (frame.op === "ping") {
                if (nativePingHook) {
                  const hook = nativePingHook;
                  nativePingHook = null;
                  await hook();
                }
                emit({
                  kind: "pong",
                  protocol_version: 1,
                  app_version: "0.1.0-test",
                  vault_ready: true,
                  scopes: liveScopes,
                });
                return;
              }
              if (frame.op === "save_web_capture_chunk") {
                const idx = Number(frame.chunk_index);
                const total = Number(frame.chunk_total);
                if (idx + 1 < total) {
                  emit({
                    kind: "chunk_ack",
                    event_id: String(frame.event_id),
                    chunk_index: idx,
                    chunk_total: total,
                  });
                } else {
                  emit({
                    kind: "save_committed",
                    report: {
                      status: "committed",
                      event_id: String(frame.event_id),
                      platform: "chatgpt",
                      scope_id: String(frame.scope_id),
                      conv_id: "conv-mock-1",
                      inserted_conversations: 1,
                      updated_conversations: 0,
                      skipped_conversations: 0,
                      inserted_messages: 2,
                      updated_messages: 0,
                      skipped_messages: 0,
                      conflict_revisions: 0,
                      warning_codes: [],
                    },
                  });
                }
              }
            })();
          },
        };
      },
    },
    storage: {
      local: {
        get: async (key: string) => ({
          [key]: storageData[key] !== undefined ? structuredClone(storageData[key]) : undefined,
        }),
        set: async (obj: Record<string, unknown>) => {
          for (const [k, v] of Object.entries(obj)) {
            storageData[k] = structuredClone(v);
          }
        },
      },
    },
    tabs: {
      sendMessage: async (_tabId: number, _msg: unknown) => {
        if (failTabNotifications) {
          throw new Error("Could not establish connection. Receiving end does not exist.");
        }
      },
    },
  };

  (globalThis as unknown as { chrome: unknown }).chrome = mockChrome;

  return {
    storageData,
    postedNativeFrames,
    postedChunkScopeIds,
    setNativePingHook: (fn) => {
      nativePingHook = fn;
    },
    setScopes: (scopes) => {
      liveScopes = [...scopes];
    },
    setFailTabNotifications: (fail) => {
      failTabNotifications = fail;
    },
    popupSender: {
      id: ownId,
      url: `chrome-extension://${ownId}/popup.html`,
    } as chrome.runtime.MessageSender,
    tabSender: (tabId: number, convId = "r301-conv") =>
      ({
        id: ownId,
        url: `https://chatgpt.com/c/${convId}`,
        tab: { id: tabId, url: `https://chatgpt.com/c/${convId}` },
      }) as chrome.runtime.MessageSender,
    restore: () => {
      if (prevChrome === undefined) {
        delete (globalThis as unknown as { chrome?: unknown }).chrome;
      } else {
        (globalThis as unknown as { chrome: unknown }).chrome = prevChrome;
      }
    },
  };
}

test("R3-01: real service-worker handleRequest enforces per-tab invalidation across multi-tab switches, missed notifications, and mid-ping races", async () => {
  const scopeA = { id: "A", platform: "chatgpt", display_name: "ChatGPT A" };
  const scopeB = { id: "B", platform: "chatgpt", display_name: "ChatGPT B" };
  const scopeC = { id: "C", platform: "chatgpt", display_name: "ChatGPT C" };

  const doc = loadFixture("normal_multiturn_zh.html");
  const makePayload = (eventId: string) => {
    const ext = extractChatGptConversation(doc, "https://chatgpt.com/c/r301-conv", { eventId });
    assert.equal(ext.ok, true);
    if (!ext.ok) throw new Error("unexpected extract failure");
    return ext.payload;
  };

  // -------------------------------------------------------------------------
  // 1. tab1_change_then_tab2_change_preserves_tab1_invalidation
  // 2. missed_tab_notification_cannot_restore_stale_scope
  //    (Exact R3-01 auditor repro through real `handleRequest`!)
  // -------------------------------------------------------------------------
  {
    const h = installMockChromeHarness([scopeA, scopeB, scopeC]);
    try {
      // Step 1: Tab 1 selects & confirms scope A at v1.
      const s1 = await handleRequest(
        { type: "set_selected_scope", platform: "chatgpt", scope_id: "A", active_tab_id: 1 },
        h.popupSender,
      );
      assert.equal(s1.ok, true);
      if (!s1.ok || s1.kind !== "scope_selected") throw new Error("expected scope_selected");
      const v1 = s1.selection_version!;
      assert.equal(v1, 1);

      const r1 = await handleRequest(
        { type: "resolve_target_scope", platform: "chatgpt" },
        h.tabSender(1),
      );
      assert.equal(r1.ok, true);
      if (!r1.ok || r1.kind !== "target_scope_resolved") throw new Error("expected resolve");
      assert.equal(r1.scope.id, "A");
      assert.equal(r1.selection_version, 1);

      // Step 2: Tab 1 switches to B in Popup, while `chrome.tabs.sendMessage` FAILS (missed notification!).
      h.setFailTabNotifications(true);
      const s2 = await handleRequest(
        { type: "set_selected_scope", platform: "chatgpt", scope_id: "B", active_tab_id: 1 },
        h.popupSender,
      );
      assert.equal(s2.ok, true);

      // Step 3: Tab 2 switches to C in Popup (previously overwrote single `last_changed_tab_id`!).
      const s3 = await handleRequest(
        { type: "set_selected_scope", platform: "chatgpt", scope_id: "C", active_tab_id: 2 },
        h.popupSender,
      );
      assert.equal(s3.ok, true);

      // Step 4a: Tab 1 attempts `resolve_target_scope` using stale cached `{A, v1}` ->
      // MUST return B (NOT A!) with `require_reconfirm: true` & `clear_tab_confirmation: true`!
      const rStale = await handleRequest(
        {
          type: "resolve_target_scope",
          platform: "chatgpt",
          preferred_scope_id: "A",
          preferred_selection_version: 1,
        },
        h.tabSender(1),
      );
      assert.equal(rStale.ok, true);
      if (!rStale.ok || rStale.kind !== "target_scope_resolved") throw new Error("expected resolve");
      assert.equal(rStale.scope.id, "B");
      assert.equal(rStale.selection_version, 2);
      assert.equal(rStale.require_reconfirm, true);
      assert.equal(rStale.clear_tab_confirmation, true);

      // Step 4b: Tab 1 directly sends `save_capture` with stale `{A, v1}` ->
      // MUST be rejected with `scope_selection_changed` and ZERO save chunks posted!
      const saveStale = await handleRequest(
        {
          type: "save_capture",
          payload: makePayload("11111111-1111-4111-8111-111111111101"),
          scope_id: "A",
          selection_version: 1,
        },
        h.tabSender(1),
      );
      assert.equal(saveStale.ok, false);
      if (!saveStale.ok) {
        assert.equal(saveStale.code, "scope_selection_changed");
        assert.equal(saveStale.clear_tab_confirmation, true);
      }
      assert.deepEqual(h.postedChunkScopeIds, []);

      // Step 5: Once Tab 1 confirms new scope B at v2, save succeeds to scope B!
      const saveB = await handleRequest(
        {
          type: "save_capture",
          payload: makePayload("11111111-1111-4111-8111-111111111102"),
          scope_id: "B",
          selection_version: 2,
        },
        h.tabSender(1),
      );
      assert.equal(saveB.ok, true);
      assert.deepEqual(h.postedChunkScopeIds, ["B"]);
    } finally {
      h.restore();
    }
  }

  // -------------------------------------------------------------------------
  // 3. stale_selection_version_rejected_after_multiple_tab_changes
  //    (Includes A -> B -> A round-trip + missing/0/forged selection_version!)
  // -------------------------------------------------------------------------
  {
    const h = installMockChromeHarness([scopeA, scopeB, scopeC]);
    try {
      h.setFailTabNotifications(true);
      await handleRequest(
        { type: "set_selected_scope", platform: "chatgpt", scope_id: "A", active_tab_id: 1 },
        h.popupSender,
      ); // v1
      await handleRequest(
        { type: "set_selected_scope", platform: "chatgpt", scope_id: "B", active_tab_id: 1 },
        h.popupSender,
      ); // v2
      await handleRequest(
        { type: "set_selected_scope", platform: "chatgpt", scope_id: "A", active_tab_id: 1 },
        h.popupSender,
      ); // v3 (back to A on Tab 1!)
      await handleRequest(
        { type: "set_selected_scope", platform: "chatgpt", scope_id: "C", active_tab_id: 2 },
        h.popupSender,
      ); // v4 on Tab 2

      // Stale v1 on Tab 1 MUST be rejected even though Tab 1 is back on A at v3!
      const staleV1 = await handleRequest(
        {
          type: "save_capture",
          payload: makePayload("22222222-2222-4222-8222-222222222201"),
          scope_id: "A",
          selection_version: 1,
        },
        h.tabSender(1),
      );
      assert.equal(staleV1.ok, false);
      if (!staleV1.ok) assert.equal(staleV1.code, "scope_selection_changed");

      // Missing / 0 / negative / forged future selection_version MUST be rejected with 0 chunks!
      for (const badVer of [undefined, 0, -1, 1.5, 999] as unknown as number[]) {
        const bad = await handleRequest(
          {
            type: "save_capture",
            payload: makePayload("22222222-2222-4222-8222-222222222202"),
            scope_id: "A",
            selection_version: badVer,
          },
          h.tabSender(1),
        );
        assert.equal(bad.ok, false);
        if (!bad.ok) assert.equal(bad.code, "invalid_selection_version");
      }
      assert.deepEqual(h.postedChunkScopeIds, []);
    } finally {
      h.restore();
    }
  }

  // -------------------------------------------------------------------------
  // 4. scope_change_during_ping_requires_reconfirmation
  //    (Mid-flight Popup scope change while `pingDesktop()` is in progress!)
  // -------------------------------------------------------------------------
  {
    const h = installMockChromeHarness([scopeA, scopeB]);
    try {
      await handleRequest(
        { type: "set_selected_scope", platform: "chatgpt", scope_id: "A", active_tab_id: 1 },
        h.popupSender,
      ); // v1

      // During `save_capture`'s `pingDesktop()`, simulate user switching Tab 1 from A -> B!
      h.setNativePingHook(async () => {
        await handleRequest(
          { type: "set_selected_scope", platform: "chatgpt", scope_id: "B", active_tab_id: 1 },
          h.popupSender,
        );
      });

      const raced = await handleRequest(
        {
          type: "save_capture",
          payload: makePayload("33333333-3333-4333-8333-333333333301"),
          scope_id: "A",
          selection_version: 1,
        },
        h.tabSender(1),
      );
      assert.equal(raced.ok, false);
      if (!raced.ok) {
        assert.equal(raced.code, "scope_selection_changed");
        assert.equal(raced.clear_tab_confirmation, true);
      }
      // CRITICAL: ZERO save chunks may reach Native Messaging host!
      assert.deepEqual(h.postedChunkScopeIds, []);
    } finally {
      h.restore();
    }
  }

  // -------------------------------------------------------------------------
  // 5. other_confirmed_tabs_remain_independent
  //    (Tab 3 confirmed A at v1 stays valid while Tab 1 -> B and Tab 2 -> C!)
  // -------------------------------------------------------------------------
  {
    const h = installMockChromeHarness([scopeA, scopeB, scopeC]);
    try {
      // Initial selection A at v1; Tab 3 resolves & binds A at v1.
      await handleRequest(
        { type: "set_selected_scope", platform: "chatgpt", scope_id: "A", active_tab_id: 1 },
        h.popupSender,
      );
      const rTab3Init = await handleRequest(
        { type: "resolve_target_scope", platform: "chatgpt" },
        h.tabSender(3),
      );
      assert.equal(rTab3Init.ok, true);
      if (!rTab3Init.ok || rTab3Init.kind !== "target_scope_resolved") throw new Error("expected resolve");
      assert.equal(rTab3Init.scope.id, "A");
      assert.equal(rTab3Init.selection_version, 1);

      // Tab 1 switches to B (v2), Tab 2 switches to C (v3).
      h.setFailTabNotifications(true);
      await handleRequest(
        { type: "set_selected_scope", platform: "chatgpt", scope_id: "B", active_tab_id: 1 },
        h.popupSender,
      );
      await handleRequest(
        { type: "set_selected_scope", platform: "chatgpt", scope_id: "C", active_tab_id: 2 },
        h.popupSender,
      );

      // Tab 3 STILL resolves A without reconfirmation AND saves cleanly to A!
      const rTab3After = await handleRequest(
        {
          type: "resolve_target_scope",
          platform: "chatgpt",
          preferred_scope_id: "A",
          preferred_selection_version: 1,
        },
        h.tabSender(3),
      );
      assert.equal(rTab3After.ok, true);
      if (!rTab3After.ok || rTab3After.kind !== "target_scope_resolved") throw new Error("expected resolve");
      assert.equal(rTab3After.scope.id, "A");
      assert.equal(rTab3After.require_reconfirm, false);
      assert.equal(rTab3After.clear_tab_confirmation, false);

      const saveTab3 = await handleRequest(
        {
          type: "save_capture",
          payload: makePayload("44444444-4444-4444-8444-444444444401"),
          scope_id: "A",
          selection_version: 1,
        },
        h.tabSender(3),
      );
      assert.equal(saveTab3.ok, true);
      assert.deepEqual(h.postedChunkScopeIds, ["A"]);

      // Popup ping reports each tab's own effective scope accurately.
      const pingTab1 = await handleRequest({ type: "ping", active_tab_id: 1 }, h.popupSender);
      const pingTab3 = await handleRequest({ type: "ping", active_tab_id: 3 }, h.popupSender);
      assert.equal(pingTab1.ok && pingTab1.kind === "pong" && pingTab1.selected_scopes.chatgpt, "B");
      assert.equal(pingTab3.ok && pingTab3.kind === "pong" && pingTab3.selected_scopes.chatgpt, "A");

      // Pure validation helper also confirms fail-safe global invalidation behavior.
      const vGlobal = validateSaveSelectionState(
        {
          version: 5,
          default_scope_id: "B",
          global_invalidated_version: 4,
          tab_history: { "3": { scope_id: "A", version: 1 } },
        },
        3,
        "A",
        1,
      );
      assert.equal(vGlobal.ok, false);
      assert.ok(h.storageData[SELECTED_SCOPES_KEY] !== undefined);
    } finally {
      h.restore();
    }
  }

  // -------------------------------------------------------------------------
  // 6. Legacy v1 storage upgrade + >128 tab LRU eviction fail-safe
  // -------------------------------------------------------------------------
  {
    const h = installMockChromeHarness([scopeA, scopeB]);
    try {
      // Seed legacy FIX2 v1 bundle (pre-per-tab history): stale v1 save MUST be rejected!
      h.storageData[SELECTED_SCOPES_KEY] = {
        scopes: { chatgpt: "A" },
        version: 1,
        last_changed_tab_id: 1,
      };
      const legacySave = await handleRequest(
        {
          type: "save_capture",
          payload: makePayload("55555555-5555-4555-8555-555555555501"),
          scope_id: "A",
          selection_version: 1,
        },
        h.tabSender(1),
      );
      assert.equal(legacySave.ok, false);
      assert.deepEqual(h.postedChunkScopeIds, []);

      // Fill > 128 tabs so earliest tab 1001 gets evicted; evicted tab MUST fail safe!
      const sFirst = await handleRequest(
        { type: "set_selected_scope", platform: "chatgpt", scope_id: "A", active_tab_id: 1001 },
        h.popupSender,
      );
      assert.equal(sFirst.ok, true);
      if (!sFirst.ok || sFirst.kind !== "scope_selected") throw new Error("expected scope_selected");
      const firstVer = sFirst.selection_version!;
      for (let tid = 1002; tid <= 1135; tid++) {
        await handleRequest(
          { type: "set_selected_scope", platform: "chatgpt", scope_id: "B", active_tab_id: tid },
          h.popupSender,
        );
      }
      const evictedSave = await handleRequest(
        {
          type: "save_capture",
          payload: makePayload("55555555-5555-4555-8555-555555555502"),
          scope_id: "A",
          selection_version: firstVer,
        },
        h.tabSender(1001),
      );
      assert.equal(evictedSave.ok, false);
      if (!evictedSave.ok) assert.equal(evictedSave.code, "scope_selection_changed");
      assert.deepEqual(h.postedChunkScopeIds, []);
    } finally {
      h.restore();
    }
  }
});

test("EXT-B07 & EXT-N01: strict chunk_ack, early commit, commit identity, and sender context checks", () => {
  const expect = {
    eventId: "11111111-1111-4111-8111-111111111111",
    platform: "chatgpt" as const,
    scopeId: "scope-1",
    chunkTotal: 3,
  };

  // Valid ack
  assert.equal(
    validateChunkAckFrame(
      { kind: "chunk_ack", event_id: expect.eventId, chunk_index: 0, chunk_total: 3 },
      expect,
      0,
      true,
    ).ok,
    true,
  );
  // Wrong chunk_index rejected
  const badIdx = validateChunkAckFrame(
    { kind: "chunk_ack", event_id: expect.eventId, chunk_index: 1, chunk_total: 3 },
    expect,
    0,
    true,
  );
  assert.equal(badIdx.ok, false);
  if (!badIdx.ok) assert.equal(badIdx.code, "protocol_ack_mismatch");

  // Wrong event_id rejected
  const badEv = validateChunkAckFrame(
    { kind: "chunk_ack", event_id: "22222222-2222-4222-8222-222222222222", chunk_index: 0, chunk_total: 3 },
    expect,
    0,
    true,
  );
  assert.equal(badEv.ok, false);

  const validReport = {
    status: "committed" as const,
    event_id: expect.eventId,
    platform: "chatgpt",
    scope_id: "scope-1",
    conv_id: "conv-1",
    inserted_conversations: 1,
    updated_conversations: 0,
    skipped_conversations: 0,
    inserted_messages: 2,
    updated_messages: 0,
    skipped_messages: 0,
    conflict_revisions: 0,
    warning_codes: [],
  };

  // Early commit before all chunks sent -> rejected
  const early = validateCommitReport(validReport, expect, false);
  assert.equal(early.ok, false);
  if (!early.ok) assert.equal(early.code, "early_commit_response");

  // Wrong commit event_id or scope_id -> rejected
  assert.equal(
    validateCommitReport({ ...validReport, event_id: "99999999-9999-4999-8999-999999999999" }, expect, true).ok,
    false,
  );
  assert.equal(
    validateCommitReport({ ...validReport, scope_id: "scope-other" }, expect, true).ok,
    false,
  );
  assert.equal(validateCommitReport(validReport, expect, true).ok, true);

  // Sender checks (EXT-N01)
  const ownId = "abcdefghijklmnopabcdefghijklmnop";
  const popupUrl = `chrome-extension://${ownId}/popup.html`;
  assert.equal(
    validateSenderForRequest({ type: "ping" }, { id: "other", url: popupUrl }, ownId, popupUrl).ok,
    false,
  );
  assert.equal(
    validateSenderForRequest(
      { type: "create_default_scope", platform: "chatgpt", display_name: "x", user_confirmed: true },
      { id: ownId, url: "https://chatgpt.com/c/abc", tab: { id: 1 } },
      ownId,
      popupUrl,
    ).ok,
    false,
  );
  assert.equal(
    validateSenderForRequest(
      { type: "create_default_scope", platform: "chatgpt", display_name: "x", user_confirmed: true },
      { id: ownId, url: popupUrl },
      ownId,
      popupUrl,
    ).ok,
    true,
  );
  assert.equal(
    validateSenderForRequest(
      { type: "resolve_target_scope", platform: "chatgpt" },
      { id: ownId, url: "https://chatgpt.com/c/abc", tab: { id: 2 } },
      ownId,
      popupUrl,
    ).ok,
    true,
  );
  assert.equal(
    validateSenderForRequest(
      { type: "resolve_target_scope", platform: "chatgpt" },
      { id: ownId, url: "https://chatgpt.com/share/abc", tab: { id: 2 } },
      ownId,
      popupUrl,
    ).ok,
    false,
  );
});

// ---------------------------------------------------------------------------
// EXT-B09 Regression Tests: SPA Navigation Lifecycle Isolation
// ---------------------------------------------------------------------------

test("EXT-B09: SPA navigation clears stale fallback payload, rejects late replies, and validates download conv_id", () => {
  const st = createSpaLifecycleState();
  const doc = loadFixture("normal_multiturn_zh.html");
  const extractedA = extractChatGptConversation(doc, "https://chatgpt.com/c/conv-A");
  assert.equal(extractedA.ok, true);
  if (!extractedA.ok) return;

  // Mount on conversation A and record a failed fallback payload
  const tA = transitionSpaRoute(st, "https://chatgpt.com/c/conv-A");
  assert.equal(tA.changed, true);
  assert.equal(tA.mountable, true);
  st.mounted = true;
  st.lastFailedPayload = extractedA.payload;
  const genA = st.generation;

  // Download allowed while still on conv-A
  assert.ok(canDownloadFallbackPayload(st, "https://chatgpt.com/c/conv-A") !== null);
  // Download refused if current URL mismatches active conv-A
  assert.equal(canDownloadFallbackPayload(st, "https://chatgpt.com/c/conv-B"), null);

  // SPA switches directly from conv-A to conv-B (both mountable!) -> MUST clear lastFailedPayload & advance generation!
  const tB = transitionSpaRoute(st, "https://chatgpt.com/c/conv-B");
  assert.equal(tB.changed, true);
  assert.equal(tB.mountable, true);
  assert.equal(st.lastFailedPayload, null);
  assert.equal(st.pendingConfirm, null);
  assert.notEqual(st.generation, genA);

  // Late async reply for conv-A MUST NOT update conv-B
  assert.equal(isReplyFreshForState(st, genA, "conv-A"), false);
  // Download on conv-B is null even if someone tried to inject conv-A payload
  st.lastFailedPayload = extractedA.payload;
  assert.equal(canDownloadFallbackPayload(st, "https://chatgpt.com/c/conv-B"), null);

  // Unmounting (navigating to non-conversation route) marks unmounted cleanly
  const tHome = transitionSpaRoute(st, "https://chatgpt.com/");
  assert.equal(tHome.mountable, false);
  assert.equal(st.mounted, false);
  assert.equal(isReplyFreshForState(st, st.generation, "conv-B"), false);
});

// ---------------------------------------------------------------------------
// Protocol Chunking & MV3 Security Hygiene Tests
// ---------------------------------------------------------------------------

test("Protocol chunking enforces <= 256 KiB per frame, valid SHA-256, and <= 8 MiB event cap", async () => {
  const doc = loadFixture("normal_multiturn_zh.html");
  const extracted = extractChatGptConversation(doc, "https://chatgpt.com/c/synth-chatgpt-001");
  assert.equal(extracted.ok, true);
  if (!extracted.ok) return;

  const bigBody = "中".repeat(140_000);
  extracted.payload.conversation.messages[0].blocks[0].body = bigBody;

  const frames = await buildCaptureChunkFrames(extracted.payload, "scope-1");
  assert.ok(frames.length >= 2);
  for (let i = 0; i < frames.length; i++) {
    assert.equal(frames[i].chunk_index, i);
    assert.equal(frames[i].chunk_total, frames.length);
    assert.equal(frames[i].payload_sha256.length, 64);
    assert.ok(new TextEncoder().encode(JSON.stringify(frames[i])).byteLength <= 256 * 1024);
  }

  // Fallback filename omits full stable native ID (EXT-N11)
  const fname = buildSafeFallbackFilename("chatgpt", 1766999900000);
  assert.ok(fname.startsWith("chatquarry-capture-chatgpt-"));
  assert.ok(fname.endsWith(".json"));
  assert.ok(!fname.includes("synth-chatgpt-001"));

  // > 8 MiB payload rejected cleanly
  extracted.payload.conversation.messages[0].blocks[0].body = "x".repeat(MAX_EVENT_BYTES + 100);
  await assert.rejects(
    () => buildCaptureChunkFrames(extracted.payload, "scope-1"),
    /capture_exceeds_8mib_limit/,
  );
});

test("MV3 manifest enforces minimal permissions, single-domain chatgpt.com scope, strict CSP, and zero cookie/fetch abuse", () => {
  const manifestRaw = fs.readFileSync(path.join(extRoot, "public/manifest.json"), "utf8");
  const manifest = JSON.parse(manifestRaw);

  assert.equal(manifest.manifest_version, 3);
  assert.deepEqual([...manifest.permissions].sort(), ["nativeMessaging", "storage"]);
  // EXT-B10: strictly single-domain https://chatgpt.com/*
  assert.deepEqual(manifest.host_permissions, ["https://chatgpt.com/*"]);
  assert.deepEqual(manifest.content_scripts[0].matches, ["https://chatgpt.com/*"]);
  assert.equal(
    manifest.content_security_policy.extension_pages,
    "script-src 'self'; object-src 'none'",
  );

  const srcDir = path.join(extRoot, "src");
  const scanFiles: string[] = [];
  const walk = (d: string) => {
    for (const ent of fs.readdirSync(d, { withFileTypes: true })) {
      const full = path.join(d, ent.name);
      if (ent.isDirectory()) walk(full);
      else if (ent.name.endsWith(".ts")) scanFiles.push(full);
    }
  };
  walk(srcDir);
  assert.ok(scanFiles.length >= 4);

  for (const file of scanFiles) {
    const code = fs.readFileSync(file, "utf8");
    for (const forbidden of [
      "document.cookie",
      "chrome.cookies",
      "localStorage",
      "sessionStorage",
      "XMLHttpRequest",
      "fetch(",
      "eval(",
      "new Function",
      "innerHTML",
      "<all_urls>",
    ]) {
      assert.ok(!code.includes(forbidden), `Forbidden token ${forbidden} found in ${file}`);
    }
  }
});
