/**
 * Isolated-world Content Script for ChatGPT conversation pages (ChatGPT MVP).
 *
 * Hard boundaries:
 * - Passive until user clicks the Shadow DOM「保存到 ChatQuarry」button (`event.isTrusted === true`).
 * - Zero background scraping, zero history crawling, zero cookie/token reads.
 * - Strict SPA navigation lifecycle: changing conversation URL or native_id immediately clears
 *   any cached fallback payload, pending scope confirmation, and stale async replies (`EXT-B09`).
 * - Explicit target scope confirmation before write; popup scope change or `scope_selection_stale`
 *   immediately invalidates this tab's prior confirmation & pendingConfirm (`EXT-B03`, `R2-03`).
 * - Explicit plaintext privacy warning on user-triggered fallback JSON download (`EXT-N11`).
 */

import {
  extractChatGptConversation,
  parseChatGptConversationUrl,
} from "../extractors/chatgpt.ts";
import {
  EXT_EXPERIMENTAL_NOTICE_ZH,
  buildSafeFallbackFilename,
  type ExtensionBgResponse,
  type IpcScopeSummary,
  type WebCapturePayloadV1,
} from "../shared/protocol.ts";

const HOST_ELEMENT_ID = "chatquarry-local-saver-host";

/**
 * Pure SPA conversation & tab-scope lifecycle controller (exported for deterministic Node testing).
 */
export interface ConfirmedTabScope {
  id: string;
  display_name: string;
  selectionVersion: number;
}

export interface PendingScopeConfirm {
  payload: WebCapturePayloadV1;
  scope: IpcScopeSummary;
  selectionVersion: number;
}

export interface SpaLifecycleState {
  activeUrl: string;
  activeConvId: string | null;
  generation: number;
  lastFailedPayload: WebCapturePayloadV1 | null;
  pendingConfirm: PendingScopeConfirm | null;
  confirmedTabScope: ConfirmedTabScope | null;
  mounted: boolean;
}

export function createSpaLifecycleState(): SpaLifecycleState {
  return {
    activeUrl: "",
    activeConvId: null,
    generation: 0,
    lastFailedPayload: null,
    pendingConfirm: null,
    confirmedTabScope: null,
    mounted: false,
  };
}

/**
 * Clears this tab's cached scope confirmation and any open `pendingConfirm` (R2-03).
 */
export function invalidateTabScopeConfirmation(state: SpaLifecycleState): void {
  state.confirmedTabScope = null;
  state.pendingConfirm = null;
}

export function transitionSpaRoute(
  state: SpaLifecycleState,
  nextUrl: string,
): { changed: boolean; mountable: boolean; convId: string | null } {
  const parsed = parseChatGptConversationUrl(nextUrl);
  const nextConvId = parsed.ok ? parsed.nativeId : null;
  const changed = nextUrl !== state.activeUrl || nextConvId !== state.activeConvId;
  if (!changed) {
    return { changed: false, mountable: parsed.ok, convId: nextConvId };
  }
  state.activeUrl = nextUrl;
  state.activeConvId = nextConvId;
  state.generation += 1;
  state.lastFailedPayload = null;
  state.pendingConfirm = null;
  if (!parsed.ok) {
    state.mounted = false;
  }
  return { changed: true, mountable: parsed.ok, convId: nextConvId };
}

export function isReplyFreshForState(
  state: SpaLifecycleState,
  requestGeneration: number,
  requestConvId: string,
): boolean {
  return (
    state.mounted &&
    state.generation === requestGeneration &&
    state.activeConvId === requestConvId
  );
}

export function canDownloadFallbackPayload(
  state: SpaLifecycleState,
  currentUrl: string,
): WebCapturePayloadV1 | null {
  if (!state.mounted || !state.lastFailedPayload || !state.activeConvId) {
    return null;
  }
  const parsed = parseChatGptConversationUrl(currentUrl);
  if (!parsed.ok || parsed.nativeId !== state.activeConvId) {
    return null;
  }
  if (state.lastFailedPayload.conversation.native_id !== state.activeConvId) {
    return null;
  }
  return state.lastFailedPayload;
}

const lifecycle = createSpaLifecycleState();

let uiState: {
  button: HTMLButtonElement;
  statusBox: HTMLDivElement;
  statusText: HTMLDivElement;
  confirmBtn: HTMLButtonElement;
  fallbackBtn: HTMLButtonElement;
  closeBtn: HTMLButtonElement;
} | null = null;

function clearStatusUi(): void {
  if (!uiState) return;
  uiState.statusBox.hidden = true;
  uiState.statusText.textContent = "";
  uiState.confirmBtn.hidden = true;
  uiState.fallbackBtn.hidden = true;
  uiState.button.disabled = false;
}

function setStatus(
  kind: "info" | "success" | "warning" | "error",
  text: string,
  opts: {
    fallbackPayload?: WebCapturePayloadV1 | null;
    pendingConfirm?: PendingScopeConfirm | null;
  } = {},
): void {
  if (!uiState || !lifecycle.mounted) return;
  lifecycle.lastFailedPayload = opts.fallbackPayload ?? null;
  lifecycle.pendingConfirm = opts.pendingConfirm ?? null;
  uiState.statusBox.dataset.kind = kind;
  uiState.statusText.textContent = text;
  uiState.statusBox.hidden = false;
  uiState.fallbackBtn.hidden = !lifecycle.lastFailedPayload;
  if (lifecycle.pendingConfirm) {
    uiState.confirmBtn.textContent = `确认保存到「${lifecycle.pendingConfirm.scope.display_name}」`;
    uiState.confirmBtn.hidden = false;
  } else {
    uiState.confirmBtn.hidden = true;
  }
}

function triggerManualJsonDownload(payload: WebCapturePayloadV1): void {
  const filename = buildSafeFallbackFilename(payload.platform);
  const blob = new Blob([JSON.stringify(payload, null, 2)], { type: "application/json" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  a.rel = "noopener noreferrer";
  document.body.appendChild(a);
  a.click();
  a.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 5000);
}

async function commitSaveToScope(
  payload: WebCapturePayloadV1,
  scope: IpcScopeSummary,
  selectionVersion: number,
  reqGen: number,
): Promise<void> {
  if (!uiState || !isReplyFreshForState(lifecycle, reqGen, payload.conversation.native_id)) {
    return;
  }
  uiState.button.disabled = true;
  setStatus("info", `正在写入目标账号空间「${scope.display_name}」…`);

  let response: ExtensionBgResponse;
  try {
    response = await chrome.runtime.sendMessage<ExtensionBgResponse>({
      type: "save_capture",
      payload,
      scope_id: scope.id,
      selection_version: selectionVersion,
    });
  } catch {
    if (!isReplyFreshForState(lifecycle, reqGen, payload.conversation.native_id) || !uiState) {
      return;
    }
    uiState.button.disabled = false;
    setStatus(
      "error",
      "扩展后台通道暂时不可用，本次未保存。可点击下方按钮下载明文 JSON 手动拖入 ChatQuarry。",
      { fallbackPayload: payload },
    );
    return;
  }

  if (!isReplyFreshForState(lifecycle, reqGen, payload.conversation.native_id) || !uiState) {
    return;
  }

  uiState.button.disabled = false;

  if (!response) {
    setStatus("error", "未收到保存确认，本次视为失败。", { fallbackPayload: payload });
    return;
  }

  if (response.ok && response.kind === "saved") {
    const r = response.report;
    if (r.status === "blocked_by_deletion_marker") {
      setStatus(
        "warning",
        "该会话存在防重导删除标记，本次未重新写入（如需恢复保存请在桌面端清除对应删除标记）。",
      );
      return;
    }
    if (r.status === "duplicate_event_deleted" || (r.status === "duplicate_event" && !r.conv_id)) {
      setStatus(
        "warning",
        "该事件此前已处理，但对应会话当前已不在档案库中（可能已被删除）；本次未重新写入。",
      );
      return;
    }
    if (r.status === "duplicate_event") {
      setStatus(
        "success",
        `已归档至「${scope.display_name}」（重复请求已幂等去重，未重复建档）。`,
      );
      return;
    }
    const partialHint = payload.diagnostics.warning_codes.includes("browser_dom_possibly_virtualized")
      ? "（注意：当前页面可能仅加载了部分历史消息）"
      : "";
    setStatus(
      "success",
      `已保存到「${scope.display_name}」：新增消息 ${r.inserted_messages} 条，更新 ${r.updated_messages} 条，跳过未变 ${r.skipped_messages} 条。${partialHint}`,
    );
    return;
  }

  if (!response.ok) {
    if (
      response.clear_tab_confirmation ||
      response.code === "scope_selection_stale" ||
      response.code === "scope_selection_changed" ||
      response.code === "invalid_selection_version"
    ) {
      invalidateTabScopeConfirmation(lifecycle);
    }
    if (response.outcome_uncertain) {
      setStatus("warning", `保存结果未确认（${response.code}）：${response.message}`);
      return;
    }
    const fallback = response.can_download_fallback ? payload : null;
    const hint = fallback ? " 您也可以点击下方按钮下载明文 JSON 后拖入桌面端导入。" : "";
    setStatus("error", `未保存（${response.code}）：${response.message}${hint}`, {
      fallbackPayload: fallback,
    });
    return;
  }

  setStatus("error", "本地通道返回未预期响应，本次未确认保存。");
}

async function onSaveClicked(ev: MouseEvent): Promise<void> {
  if (!ev.isTrusted || !uiState || !lifecycle.mounted) {
    return;
  }
  const reqGen = lifecycle.generation;

  uiState.button.disabled = true;
  setStatus("info", "正在提取当前可见对话并核对目标账号空间…");

  const extracted = extractChatGptConversation(document, window.location.href);
  if (!extracted.ok) {
    if (!uiState || lifecycle.generation !== reqGen) return;
    uiState.button.disabled = false;
    setStatus("error", `保存中止（${extracted.code}）：${extracted.message}`);
    return;
  }

  const convId = extracted.payload.conversation.native_id;
  let scopeResp: ExtensionBgResponse;
  try {
    scopeResp = await chrome.runtime.sendMessage<ExtensionBgResponse>({
      type: "resolve_target_scope",
      platform: "chatgpt",
      preferred_scope_id: lifecycle.confirmedTabScope?.id,
      preferred_selection_version: lifecycle.confirmedTabScope?.selectionVersion,
    });
  } catch {
    if (!isReplyFreshForState(lifecycle, reqGen, convId) || !uiState) return;
    uiState.button.disabled = false;
    setStatus(
      "error",
      "扩展后台通道暂时不可用，本次未保存。可点击下方按钮下载明文 JSON 手动导入。",
      { fallbackPayload: extracted.payload },
    );
    return;
  }

  if (!isReplyFreshForState(lifecycle, reqGen, convId) || !uiState) {
    return;
  }

  if (!scopeResp || !scopeResp.ok || scopeResp.kind !== "target_scope_resolved") {
    uiState.button.disabled = false;
    if (
      scopeResp &&
      !scopeResp.ok &&
      (scopeResp.clear_tab_confirmation ||
        scopeResp.code === "scope_selection_stale" ||
        scopeResp.code === "scope_setup_required")
    ) {
      invalidateTabScopeConfirmation(lifecycle);
    }
    const errCode = scopeResp && !scopeResp.ok ? scopeResp.code : "scope_resolve_failed";
    const errMsg = scopeResp && !scopeResp.ok ? scopeResp.message : "无法确认目标账号空间。";
    const fallback = scopeResp && !scopeResp.ok && scopeResp.can_download_fallback ? extracted.payload : null;
    const hint = fallback ? " 您也可以点击下方按钮下载明文 JSON 后拖入桌面端导入。" : "";
    setStatus("error", `未保存（${errCode}）：${errMsg}${hint}`, { fallbackPayload: fallback });
    return;
  }

  if (scopeResp.clear_tab_confirmation) {
    invalidateTabScopeConfirmation(lifecycle);
  }

  const targetScope = scopeResp.scope;
  const selVer = scopeResp.selection_version;

  // Require explicit per-tab confirmation whenever scope is new, changed, or invalidated (R2-03, R3-01).
  if (
    scopeResp.require_reconfirm ||
    !lifecycle.confirmedTabScope ||
    lifecycle.confirmedTabScope.id !== targetScope.id ||
    lifecycle.confirmedTabScope.selectionVersion !== selVer
  ) {
    uiState.button.disabled = false;
    setStatus(
      "warning",
      `即将保存到目标账号空间：「${targetScope.display_name}」。扩展不读取网页登录账号，请确认该空间与当前页面账号一致后点击确认保存（可在扩展弹窗更换目标空间）。`,
      { pendingConfirm: { payload: extracted.payload, scope: targetScope, selectionVersion: selVer } },
    );
    return;
  }

  await commitSaveToScope(extracted.payload, targetScope, selVer, reqGen);
}

function mountButton(): void {
  if (document.getElementById(HOST_ELEMENT_ID)) {
    lifecycle.mounted = true;
    return;
  }
  const host = document.createElement("div");
  host.id = HOST_ELEMENT_ID;
  host.style.position = "fixed";
  host.style.right = "20px";
  host.style.bottom = "88px";
  host.style.zIndex = "2147483640";
  host.style.fontFamily =
    '-apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "PingFang SC", sans-serif';

  const shadow = host.attachShadow({ mode: "closed" });
  const style = document.createElement("style");
  style.textContent = `
    .cq-wrap { display: flex; flex-direction: column; align-items: flex-end; gap: 8px; }
    .cq-btn {
      cursor: pointer; border: 1px solid #1d4ed8; background: #2563eb; color: #fff;
      font-size: 13px; font-weight: 600; padding: 8px 14px; border-radius: 999px;
      box-shadow: 0 4px 12px rgba(15, 23, 42, 0.22);
    }
    .cq-btn:hover { background: #1d4ed8; }
    .cq-btn:disabled { opacity: 0.65; cursor: wait; }
    .cq-status {
      max-width: 360px; font-size: 12px; line-height: 1.45; padding: 10px 12px;
      border-radius: 10px; box-shadow: 0 6px 18px rgba(15, 23, 42, 0.24);
      background: #0f172a; color: #f8fafc; border: 1px solid #334155;
    }
    .cq-status[data-kind="success"] { border-color: #16a34a; background: #052e16; }
    .cq-status[data-kind="warning"] { border-color: #d97706; background: #451a03; }
    .cq-status[data-kind="error"] { border-color: #dc2626; background: #450a0a; }
    .cq-note { margin-top: 6px; font-size: 11px; opacity: 0.78; }
    .cq-actions { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 8px; }
    .cq-sec-btn {
      cursor: pointer; font-size: 12px; padding: 4px 10px; border-radius: 6px;
      border: 1px solid rgba(255,255,255,0.35); background: rgba(255,255,255,0.12); color: #fff;
    }
    .cq-confirm-btn {
      cursor: pointer; font-size: 12px; font-weight: 600; padding: 5px 10px; border-radius: 6px;
      border: 1px solid #22c55e; background: #15803d; color: #fff;
    }
  `;

  const wrap = document.createElement("div");
  wrap.className = "cq-wrap";

  const statusBox = document.createElement("div");
  statusBox.className = "cq-status";
  statusBox.hidden = true;

  const statusText = document.createElement("div");
  const note = document.createElement("div");
  note.className = "cq-note";
  note.textContent = EXT_EXPERIMENTAL_NOTICE_ZH;

  const actions = document.createElement("div");
  actions.className = "cq-actions";

  const confirmBtn = document.createElement("button");
  confirmBtn.type = "button";
  confirmBtn.className = "cq-confirm-btn";
  confirmBtn.hidden = true;
  confirmBtn.addEventListener("click", (ev) => {
    if (!ev.isTrusted || !lifecycle.pendingConfirm) return;
    const { payload, scope, selectionVersion } = lifecycle.pendingConfirm;
    if (payload.conversation.native_id !== lifecycle.activeConvId) {
      clearStatusUi();
      return;
    }
    lifecycle.confirmedTabScope = {
      id: scope.id,
      display_name: scope.display_name,
      selectionVersion,
    };
    const reqGen = lifecycle.generation;
    lifecycle.pendingConfirm = null;
    void commitSaveToScope(payload, scope, selectionVersion, reqGen);
  });

  const fallbackBtn = document.createElement("button");
  fallbackBtn.type = "button";
  fallbackBtn.className = "cq-sec-btn";
  fallbackBtn.textContent = "下载明文 JSON 手动导入";
  fallbackBtn.hidden = true;
  fallbackBtn.addEventListener("click", (ev) => {
    if (!ev.isTrusted) return;
    const safePayload = canDownloadFallbackPayload(lifecycle, window.location.href);
    if (!safePayload) {
      clearStatusUi();
      return;
    }
    triggerManualJsonDownload(safePayload);
    setStatus(
      "warning",
      "已下载明文 JSON 导入文件（文件未加密，请注意本机隐私保护并尽快拖入 ChatQuarry 桌面端导入；本次尚未自动入库）。",
    );
  });

  const closeBtn = document.createElement("button");
  closeBtn.type = "button";
  closeBtn.className = "cq-sec-btn";
  closeBtn.textContent = "关闭";
  closeBtn.addEventListener("click", (ev) => {
    if (!ev.isTrusted) return;
    lifecycle.lastFailedPayload = null;
    lifecycle.pendingConfirm = null;
    clearStatusUi();
  });

  actions.append(confirmBtn, fallbackBtn, closeBtn);
  statusBox.append(statusText, note, actions);

  const button = document.createElement("button");
  button.type = "button";
  button.className = "cq-btn";
  button.textContent = "保存到 ChatQuarry";
  button.title = EXT_EXPERIMENTAL_NOTICE_ZH;
  button.addEventListener("click", (ev) => {
    void onSaveClicked(ev);
  });

  wrap.append(statusBox, button);
  shadow.append(style, wrap);
  document.documentElement.appendChild(host);

  lifecycle.mounted = true;
  uiState = { button, statusBox, statusText, confirmBtn, fallbackBtn, closeBtn };
}

function unmountButton(): void {
  const existing = document.getElementById(HOST_ELEMENT_ID);
  if (existing) {
    existing.remove();
  }
  lifecycle.mounted = false;
  lifecycle.lastFailedPayload = null;
  lifecycle.pendingConfirm = null;
  uiState = null;
}

function syncRouteMount(): void {
  const res = transitionSpaRoute(lifecycle, window.location.href);
  if (!res.changed) {
    return;
  }
  if (res.mountable) {
    mountButton();
    clearStatusUi();
  } else {
    unmountButton();
  }
}

if (typeof window !== "undefined" && typeof document !== "undefined") {
  syncRouteMount();
  window.addEventListener("popstate", syncRouteMount);
  window.setInterval(syncRouteMount, 1500);

  // Immediately clear this tab's stale confirmation & pendingConfirm when Popup switches scope on THIS tab (R2-03).
  if (typeof chrome !== "undefined" && chrome.runtime?.onMessage) {
    chrome.runtime.onMessage.addListener((msg, sender) => {
      if (
        sender?.id === chrome.runtime.id &&
        msg &&
        typeof msg === "object" &&
        (msg as { type?: unknown }).type === "cq_scope_selection_changed"
      ) {
        invalidateTabScopeConfirmation(lifecycle);
        clearStatusUi();
      }
    });
  }
}
