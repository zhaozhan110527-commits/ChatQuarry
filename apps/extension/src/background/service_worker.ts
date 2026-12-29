/**
 * Manifest V3 Service Worker for ChatQuarry Local Archive Saver (ChatGPT MVP).
 *
 * Security invariants:
 * - Connects to `app.chatquarry.native_host` ONLY on explicit user action (zero polling).
 * - Strictly authorizes every internal message sender (extension ID + popup vs content-tab origin).
 * - Persists ONLY non-sensitive per-platform & per-tab `scope_id` selection history and monotonic
 *   versions in `chrome.storage.local` (bounded LRU with fail-safe global version bump on eviction).
 * - NEVER silently falls back to another remaining scope when a selected scope is deleted (`EXT-B03`).
 * - Maintains independent per-tab invalidation history so even if a tab misses UI notifications AND
 *   other tabs subsequently change their scopes, the invalidated tab can NEVER send chunks for its
 *   old scope; re-verifies selection state right before sending the first save chunk (`R3-01`).
 * - Strictly validates protocol version, every `chunk_ack` (`event_id`, `chunk_index`, `chunk_total`),
 *   and final `save_committed` report (`event_id`, `platform`, `scope_id`) (`EXT-B07`).
 * - Enforces explicit request timeout and distinguishes pre-send failures from post-final-chunk
 *   uncertain outcomes (`EXT-B06`, `EXT-N14`).
 * - Never writes any offline spool.
 */

import { parseChatGptConversationUrl } from "../extractors/chatgpt.ts";
import {
  IPC_PROTOCOL_VERSION,
  NATIVE_HOST_NAME,
  buildCaptureChunkFrames,
  type ExtensionBgRequest,
  type ExtensionBgResponse,
  type IpcScopeSummary,
  type SaveChunkFrame,
  type SupportedPlatform,
  type WebCaptureReport,
} from "../shared/protocol.ts";

export const SELECTED_SCOPES_KEY = "cq_selected_scopes_v1";
const NATIVE_REQUEST_TIMEOUT_MS = 15_000;
const MAX_TRACKED_TABS = 128;

export type RawHostResponse =
  | {
      kind: "pong";
      protocol_version: number;
      app_version: string;
      vault_ready: boolean;
      scopes: IpcScopeSummary[];
    }
  | { kind: "scope_created"; scope: IpcScopeSummary }
  | { kind: "chunk_ack"; event_id: string; chunk_index: number; chunk_total: number }
  | { kind: "save_committed"; report: WebCaptureReport }
  | { kind: "error"; code: string; message: string; outcome_uncertain?: boolean };

export interface SaveSequenceExpectation {
  eventId: string;
  platform: SupportedPlatform;
  scopeId: string;
  chunkTotal: number;
}

export interface TabScopeHistoryEntry {
  scope_id: string | null;
  version: number;
}

export interface PlatformSelectionState {
  version: number;
  default_scope_id: string | null;
  global_invalidated_version: number;
  tab_history: Record<string, TabScopeHistoryEntry>;
}

export interface TabScopeBinding {
  scopeId: string;
  selectionVersion: number;
}

export type TargetScopeDecision =
  | {
      ok: true;
      scope: IpcScopeSummary;
      selectionVersion: number;
      requireReconfirm: boolean;
      clearTabConfirmation: boolean;
    }
  | {
      ok: false;
      code: "scope_setup_required" | "scope_selection_stale" | "scope_selection_required";
      clearSaved: boolean;
      staleScopeId?: string;
      clearTabConfirmation: boolean;
      message: string;
    };

export function createEmptyPlatformSelectionState(): PlatformSelectionState {
  return {
    version: 0,
    default_scope_id: null,
    global_invalidated_version: 0,
    tab_history: {},
  };
}

/**
 * Pure per-tab & global selection-state validation run before `pingDesktop()` AND again
 * immediately before posting chunk 0 in `save_capture` (`R3-01`).
 */
export function validateSaveSelectionState(
  platState: PlatformSelectionState,
  senderTabId: number | null,
  targetScopeId: string,
  selectionVersion: unknown,
): { ok: true } | { ok: false; code: string; message: string } {
  if (
    typeof selectionVersion !== "number" ||
    !Number.isInteger(selectionVersion) ||
    selectionVersion < 0
  ) {
    return {
      ok: false,
      code: "invalid_selection_version",
      message: "保存请求缺少有效的选择版本号，已拒绝发送，请重新点击保存并确认目标空间。",
    };
  }

  if (platState.version === 0) {
    return {
      ok: false,
      code: "scope_selection_required",
      message: "尚未明确选定目标账号空间，请先在扩展弹窗明确选择后再保存。",
    };
  }

  if (selectionVersion === 0 || selectionVersion > platState.version) {
    return {
      ok: false,
      code: "invalid_selection_version",
      message: "保存请求的选择版本号无效，已拒绝发送，请重新确认目标空间。",
    };
  }

  if (platState.global_invalidated_version > selectionVersion) {
    return {
      ok: false,
      code: "scope_selection_changed",
      message: "目标账号空间选择已更新，请重新点击保存并确认新的归档目标。",
    };
  }

  if (senderTabId === null) {
    // Unknown tab identity: fail safe whenever any newer selection occurred or default differs.
    if (platState.version > selectionVersion || platState.default_scope_id !== targetScopeId) {
      return {
        ok: false,
        code: "scope_selection_changed",
        message: "目标账号空间选择已更新，请重新点击保存并确认新的归档目标。",
      };
    }
    return { ok: true };
  }

  const tabEntry = platState.tab_history[String(senderTabId)] ?? null;
  if (tabEntry === null || tabEntry.scope_id === null) {
    return {
      ok: false,
      code: "scope_selection_required",
      message: "当前标签页尚未建立有效的目标空间确认记录，请重新点击保存并确认目标空间。",
    };
  }
  if (tabEntry.version !== selectionVersion || tabEntry.scope_id !== targetScopeId) {
    return {
      ok: false,
      code: "scope_selection_changed",
      message: "当前标签页的目标账号空间已变更，已拦截旧确认；请重新点击保存并确认新空间。",
    };
  }

  return { ok: true };
}

function getValidTabEntry(
  platState: PlatformSelectionState,
  tabId: number | null,
): TabScopeHistoryEntry | null {
  if (tabId === null) {
    return null;
  }
  const entry = platState.tab_history[String(tabId)] ?? null;
  if (!entry) {
    return null;
  }
  if (platState.global_invalidated_version > entry.version) {
    return null;
  }
  return entry;
}

/**
 * Pure per-tab scope-resolution decision helper (exported for deterministic unit testing of EXT-B03, R2-03 & R3-01).
 *
 * Rules:
 * - 0 live scopes -> `scope_setup_required` (`clearTabConfirmation: true`).
 * - Each tab tracks its own independent history in `platState.tab_history[tabId]` so another tab's
 *   subsequent Popup change NEVER overwrites or erases this tab's invalidation record (`R3-01`).
 * - Global changes (`activeTabId === null` or LRU eviction) bump `global_invalidated_version` so
 *   earlier tab bindings fail safe and require explicit re-confirmation.
 * - Unrelated tabs whose own `tab_history[tabId]` was NOT modified and whose confirmed scope is still
 *   live retain their independent binding seamlessly.
 * - Deleted bound scopes return `scope_selection_stale` unless the user explicitly selected a live
 *   replacement at a strictly newer version, in which case recovery proposes the replacement with
 *   `requireReconfirm: true`.
 */
export function resolveTargetScopeDecision(
  platformScopes: IpcScopeSummary[],
  platState: PlatformSelectionState,
  tabBinding: TabScopeBinding | null,
  currentTabId: number | null = null,
): TargetScopeDecision {
  if (platformScopes.length === 0) {
    return {
      ok: false,
      code: "scope_setup_required",
      clearSaved: Boolean(platState.default_scope_id),
      clearTabConfirmation: true,
      message:
        "当前档案库尚无 ChatGPT 账号空间；请点击浏览器右上角 ChatQuarry 扩展图标确认创建默认空间后再保存。",
    };
  }

  const tabEntry: TabScopeHistoryEntry | null = getValidTabEntry(platState, currentTabId);

  // Determine the most recent explicitly chosen target for THIS tab.
  let desiredScopeId: string | null = null;
  let desiredVersion = platState.version;
  if (tabEntry !== null) {
    if (tabEntry.scope_id) {
      desiredScopeId = tabEntry.scope_id;
      desiredVersion = tabEntry.version;
    } else if (platState.default_scope_id && platState.version > tabEntry.version) {
      desiredScopeId = platState.default_scope_id;
      desiredVersion = platState.version;
    }
  } else {
    desiredScopeId = platState.default_scope_id;
    desiredVersion = platState.version;
  }

  let tabInvalidated = false;
  const trimmedTabScope = tabBinding?.scopeId?.trim() || null;

  if (tabBinding && trimmedTabScope) {
    const validVer =
      typeof tabBinding.selectionVersion === "number" &&
      Number.isInteger(tabBinding.selectionVersion) &&
      tabBinding.selectionVersion > 0 &&
      tabBinding.selectionVersion <= platState.version;

    const invalidatedGlobally =
      !validVer || platState.global_invalidated_version > tabBinding.selectionVersion;
    const invalidatedForThisTab =
      tabEntry !== null &&
      (tabEntry.version > tabBinding.selectionVersion ||
        (tabEntry.scope_id !== null && tabEntry.scope_id !== trimmedTabScope));
    const unknownTabStale =
      currentTabId === null && platState.version > tabBinding.selectionVersion;

    if (invalidatedGlobally || invalidatedForThisTab || unknownTabStale) {
      tabInvalidated = true;
    } else {
      const matchedTab = platformScopes.find((s) => s.id === trimmedTabScope);
      if (matchedTab) {
        return {
          ok: true,
          scope: matchedTab,
          selectionVersion: tabBinding.selectionVersion,
          requireReconfirm: false,
          clearTabConfirmation: false,
        };
      }
      // Tab's previously bound scope was deleted on Desktop: allow clean recovery ONLY if user
      // explicitly chose a live replacement at a strictly newer version!
      const liveReplacement =
        desiredScopeId && desiredVersion > tabBinding.selectionVersion
          ? platformScopes.find((s) => s.id === desiredScopeId)
          : undefined;
      if (liveReplacement) {
        return {
          ok: true,
          scope: liveReplacement,
          selectionVersion: desiredVersion,
          requireReconfirm: true,
          clearTabConfirmation: true,
        };
      }
      return {
        ok: false,
        code: "scope_selection_stale",
        clearSaved: true,
        staleScopeId: trimmedTabScope,
        clearTabConfirmation: true,
        message:
          "本标签页此前确认的目标账号空间已不存在或已被删除；为防止静默误投递，请在扩展弹窗重新选择目标空间。",
      };
    }
  }

  if (desiredScopeId) {
    const matchedDesired = platformScopes.find((s) => s.id === desiredScopeId);
    if (matchedDesired) {
      return {
        ok: true,
        scope: matchedDesired,
        selectionVersion: desiredVersion,
        requireReconfirm: true,
        clearTabConfirmation: tabInvalidated,
      };
    }
    return {
      ok: false,
      code: "scope_selection_stale",
      clearSaved: true,
      staleScopeId: desiredScopeId,
      clearTabConfirmation: true,
      message:
        "此前选中的账号空间已不存在或已被删除；扩展不会自动切换到其他空间，请在扩展弹窗重新明确选择目标空间。",
    };
  }

  return {
    ok: false,
    code: "scope_selection_required",
    clearSaved: false,
    clearTabConfirmation: tabInvalidated,
    message:
      "尚未明确选定 ChatGPT 目标账号空间；为防止跨账号误投递，请先点击浏览器右上角 ChatQuarry 扩展图标明确选择归档空间后再保存。",
  };
}

/**
 * Pure sender authorization helper (`EXT-N01`).
 */
export function validateSenderForRequest(
  req: ExtensionBgRequest,
  sender: { id?: string; url?: string; tab?: { id?: number; url?: string } } | undefined,
  ownExtensionId: string,
  popupUrlPrefix: string,
): { ok: true } | { ok: false; code: string; message: string } {
  if (!sender || sender.id !== ownExtensionId) {
    return { ok: false, code: "unauthorized_sender", message: "拒绝来自未授权来源的扩展消息。" };
  }
  const senderUrl = sender.url || sender.tab?.url || "";
  const isPopup = !sender.tab && senderUrl.startsWith(popupUrlPrefix);

  if (
    req.type === "create_default_scope" ||
    req.type === "set_selected_scope" ||
    req.type === "get_selected_scope" ||
    req.type === "ping"
  ) {
    if (!isPopup) {
      return {
        ok: false,
        code: "unauthorized_sender_context",
        message: "仅允许扩展弹窗执行该管理操作。",
      };
    }
    return { ok: true };
  }

  if (req.type === "resolve_target_scope" || req.type === "save_capture") {
    if (!sender.tab || !parseChatGptConversationUrl(senderUrl).ok) {
      return {
        ok: false,
        code: "unauthorized_sender_context",
        message: "仅允许受支持的 ChatGPT 对话页面发起保存请求。",
      };
    }
    return { ok: true };
  }

  return { ok: false, code: "unknown_request", message: "未知扩展内部请求。" };
}

/**
 * Validates a single `chunk_ack` reply against the just-sent chunk frame (`EXT-B07`).
 */
export function validateChunkAckFrame(
  msg: Extract<RawHostResponse, { kind: "chunk_ack" }>,
  expect: SaveSequenceExpectation,
  sentChunkIndex: number,
  moreChunksRemaining: boolean,
): { ok: true } | { ok: false; code: string; message: string } {
  if (!moreChunksRemaining) {
    return {
      ok: false,
      code: "incomplete_save_ack",
      message: "分片发送完成但收到 chunk_ack 而非提交确认，本次未确认保存。",
    };
  }
  if (
    msg.event_id !== expect.eventId ||
    msg.chunk_index !== sentChunkIndex ||
    msg.chunk_total !== expect.chunkTotal
  ) {
    return {
      ok: false,
      code: "protocol_ack_mismatch",
      message: "本地通道返回的分片确认与当前发送分片不一致，已中止保存。",
    };
  }
  return { ok: true };
}

/**
 * Validates a final `save_committed` reply against request identity (`EXT-B07`).
 */
export function validateCommitReport(
  report: WebCaptureReport,
  expect: SaveSequenceExpectation,
  allChunksSent: boolean,
): { ok: true } | { ok: false; code: string; message: string } {
  if (!allChunksSent) {
    return {
      ok: false,
      code: "early_commit_response",
      message: "分片尚未发送完毕即收到提交响应，已拒绝该异常响应。",
    };
  }
  if (
    !report ||
    typeof report !== "object" ||
    report.event_id !== expect.eventId ||
    report.platform !== expect.platform ||
    report.scope_id !== expect.scopeId
  ) {
    return {
      ok: false,
      code: "protocol_commit_mismatch",
      message: "桌面端返回的提交回执与本次事件或目标账号空间不匹配，已拒绝确认。",
    };
  }
  return { ok: true };
}

interface StoredSelectionBundleV2 {
  format: 2;
  platforms: Record<string, PlatformSelectionState>;
}

function sanitizePlatformState(raw: unknown): PlatformSelectionState {
  const empty = createEmptyPlatformSelectionState();
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    return empty;
  }
  const obj = raw as Record<string, unknown>;
  const version =
    typeof obj.version === "number" && Number.isInteger(obj.version) && obj.version >= 0
      ? obj.version
      : 0;
  const default_scope_id =
    typeof obj.default_scope_id === "string" && obj.default_scope_id.trim().length > 0
      ? obj.default_scope_id.trim()
      : null;
  const global_invalidated_version =
    typeof obj.global_invalidated_version === "number" &&
    Number.isInteger(obj.global_invalidated_version) &&
    obj.global_invalidated_version >= 0
      ? obj.global_invalidated_version
      : 0;

  const tab_history: Record<string, TabScopeHistoryEntry> = {};
  if (obj.tab_history && typeof obj.tab_history === "object" && !Array.isArray(obj.tab_history)) {
    for (const [k, v] of Object.entries(obj.tab_history as Record<string, unknown>)) {
      if (!/^\d+$/.test(k) || !v || typeof v !== "object" || Array.isArray(v)) continue;
      const ev = v as Record<string, unknown>;
      const eVer =
        typeof ev.version === "number" && Number.isInteger(ev.version) && ev.version >= 0
          ? ev.version
          : 0;
      const eScope =
        typeof ev.scope_id === "string" && ev.scope_id.trim().length > 0
          ? ev.scope_id.trim()
          : null;
      tab_history[k] = { scope_id: eScope, version: eVer };
    }
  }

  return { version, default_scope_id, global_invalidated_version, tab_history };
}

async function loadSelectionBundle(): Promise<StoredSelectionBundleV2> {
  const stored = await chrome.storage.local.get(SELECTED_SCOPES_KEY);
  const raw = stored[SELECTED_SCOPES_KEY];
  if (raw && typeof raw === "object" && !Array.isArray(raw)) {
    const obj = raw as Record<string, unknown>;
    if (obj.format === 2 && obj.platforms && typeof obj.platforms === "object") {
      const platforms: Record<string, PlatformSelectionState> = {};
      for (const [plat, pRaw] of Object.entries(obj.platforms as Record<string, unknown>)) {
        platforms[plat] = sanitizePlatformState(pRaw);
      }
      return { format: 2, platforms };
    }
    // Migrate v1 `{ scopes, version, last_changed_tab_id }` or legacy flat `{ chatgpt: "id" }` safely.
    const platforms: Record<string, PlatformSelectionState> = {};
    const legacyScopes =
      obj.scopes && typeof obj.scopes === "object" && !Array.isArray(obj.scopes)
        ? (obj.scopes as Record<string, unknown>)
        : obj;
    const legacyVer =
      typeof obj.version === "number" && Number.isInteger(obj.version) && obj.version > 0
        ? obj.version
        : 1;
    // Upgrade from v0/v1 (which lacked per-tab history) bumps version + global invalidation so
    // any pre-upgrade cached tab confirmation fails safe and requires one-time re-confirmation.
    const migratedVer = legacyVer + 1;
    for (const [k, v] of Object.entries(legacyScopes)) {
      if (typeof v === "string" && v.trim().length > 0) {
        platforms[k] = {
          version: migratedVer,
          default_scope_id: v.trim(),
          global_invalidated_version: migratedVer,
          tab_history: {},
        };
      }
    }
    return { format: 2, platforms };
  }
  return { format: 2, platforms: {} };
}

function getPlatformState(
  bundle: StoredSelectionBundleV2,
  platform: SupportedPlatform,
): PlatformSelectionState {
  if (!bundle.platforms[platform]) {
    bundle.platforms[platform] = createEmptyPlatformSelectionState();
  }
  return bundle.platforms[platform];
}

let selectionStateLock: Promise<void> = Promise.resolve();

function withSelectionStateLock<T>(fn: () => Promise<T>): Promise<T> {
  const prev = selectionStateLock;
  let release!: () => void;
  selectionStateLock = new Promise<void>((resolve) => {
    release = resolve;
  });
  return prev.then(fn).finally(() => release());
}

function pruneTabHistoryFailSafe(platState: PlatformSelectionState): void {
  const entries = Object.entries(platState.tab_history);
  if (entries.length <= MAX_TRACKED_TABS) {
    return;
  }
  entries.sort((a, b) => a[1].version - b[1].version);
  const toDrop = entries.length - MAX_TRACKED_TABS;
  for (let i = 0; i < toDrop; i++) {
    const [tabKey, entry] = entries[i];
    const nextGlobal = entry.version + 1;
    if (nextGlobal > platState.global_invalidated_version) {
      platState.global_invalidated_version = nextGlobal;
    }
    if (nextGlobal > platState.version) {
      platState.version = nextGlobal;
    }
    delete platState.tab_history[tabKey];
  }
}

async function saveSelectedScope(
  platform: SupportedPlatform,
  scopeId: string,
  activeTabId: number | null = null,
): Promise<number> {
  const nextVersion = await withSelectionStateLock(async () => {
    const bundle = await loadSelectionBundle();
    const platState = getPlatformState(bundle, platform);
    const ver = platState.version + 1;
    platState.version = ver;
    platState.default_scope_id = scopeId;

    if (activeTabId !== null && Number.isInteger(activeTabId) && activeTabId >= 0) {
      platState.tab_history[String(activeTabId)] = {
        scope_id: scopeId,
        version: ver,
      };
      pruneTabHistoryFailSafe(platState);
    } else {
      // Active tab unknown -> bump global invalidation so no stale tab confirmation survives.
      platState.global_invalidated_version = ver;
    }

    await chrome.storage.local.set({ [SELECTED_SCOPES_KEY]: bundle });
    return ver;
  });

  // Best-effort UI refresh for active tab (storage per-tab history enforces correctness even if this fails!).
  if (activeTabId !== null && typeof chrome.tabs?.sendMessage === "function") {
    try {
      await chrome.tabs.sendMessage(activeTabId, {
        type: "cq_scope_selection_changed",
        platform,
        selection_version: nextVersion,
      });
    } catch {
      // Tab may not host content script or may be suspended; per-tab history still enforces invalidation.
    }
  }
  return nextVersion;
}

function scrubDeletedScopeInBundle(
  bundle: StoredSelectionBundleV2,
  platform: SupportedPlatform,
  deletedScopeId: string,
): boolean {
  const platState = getPlatformState(bundle, platform);
  let mutated = false;
  const nextVersion = platState.version + 1;

  if (platState.default_scope_id === deletedScopeId) {
    platState.default_scope_id = null;
    mutated = true;
  }
  for (const [tabKey, entry] of Object.entries(platState.tab_history)) {
    if (entry.scope_id === deletedScopeId) {
      platState.tab_history[tabKey] = { scope_id: null, version: nextVersion };
      mutated = true;
    }
  }
  if (mutated) {
    platState.version = nextVersion;
  }
  return mutated;
}

async function scrubDeletedScopeFromState(
  platform: SupportedPlatform,
  deletedScopeId: string,
): Promise<void> {
  await withSelectionStateLock(async () => {
    const bundle = await loadSelectionBundle();
    if (scrubDeletedScopeInBundle(bundle, platform, deletedScopeId)) {
      await chrome.storage.local.set({ [SELECTED_SCOPES_KEY]: bundle });
    }
  });
}

export function sendNativeSequence(
  frames: unknown[],
  expectSave?: SaveSequenceExpectation,
  timeoutMs = NATIVE_REQUEST_TIMEOUT_MS,
): Promise<RawHostResponse> {
  return new Promise((resolve) => {
    let port: chrome.runtime.Port;
    try {
      port = chrome.runtime.connectNative(NATIVE_HOST_NAME);
    } catch {
      resolve({
        kind: "error",
        code: "native_host_unavailable",
        message: "无法连接本地 ChatQuarry Native Messaging Host，请确认已注册本地通道。",
      });
      return;
    }

    let settled = false;
    let nextIdx = 0;
    let finalSaveFrameSent = false;

    const timer = setTimeout(() => {
      if (finalSaveFrameSent) {
        finish({
          kind: "error",
          code: "save_outcome_uncertain",
          outcome_uncertain: true,
          message:
            "最后分片已发出但在超时前未收到桌面端确认，保存结果未知；请打开 ChatQuarry 桌面端确认是否已入库后再决定是否重试。",
        });
      } else {
        finish({
          kind: "error",
          code: "native_host_timeout",
          message: "等待本机 ChatQuarry 响应超时，本次未保存。",
        });
      }
    }, timeoutMs);

    const finish = (resp: RawHostResponse) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try {
        port.disconnect();
      } catch {
        // Ignore disconnect error on already-closed port.
      }
      resolve(resp);
    };

    const sendNext = () => {
      if (nextIdx >= frames.length) {
        return;
      }
      const frame = frames[nextIdx];
      const isLast = nextIdx === frames.length - 1;
      nextIdx += 1;
      try {
        port.postMessage(frame);
        if (expectSave && isLast) {
          finalSaveFrameSent = true;
        }
      } catch {
        finish({
          kind: "error",
          code: "native_post_failed",
          message: "发送消息到本地通道失败，本次未保存。",
        });
      }
    };

    port.onMessage.addListener((raw) => {
      const msg = raw as RawHostResponse | null;
      if (!msg || typeof msg !== "object" || typeof msg.kind !== "string") {
        finish({
          kind: "error",
          code: "malformed_host_response",
          message: "本地通道返回格式异常，本次未保存。",
        });
        return;
      }

      if (msg.kind === "chunk_ack") {
        if (!expectSave) {
          finish({
            kind: "error",
            code: "unexpected_chunk_ack",
            message: "非分片保存请求收到异常 chunk_ack，已中止。",
          });
          return;
        }
        const check = validateChunkAckFrame(msg, expectSave, nextIdx - 1, nextIdx < frames.length);
        if (!check.ok) {
          finish({ kind: "error", code: check.code, message: check.message });
          return;
        }
        sendNext();
        return;
      }

      if (msg.kind === "save_committed") {
        if (!expectSave) {
          finish({
            kind: "error",
            code: "unexpected_commit",
            message: "收到未预期的提交响应，已拒绝。",
          });
          return;
        }
        const check = validateCommitReport(msg.report, expectSave, nextIdx === frames.length);
        if (!check.ok) {
          finish({ kind: "error", code: check.code, message: check.message });
          return;
        }
        finish(msg);
        return;
      }

      finish(msg);
    });

    port.onDisconnect.addListener(() => {
      const errMsg = chrome.runtime.lastError?.message || "";
      const notFound =
        errMsg.toLowerCase().includes("not found") ||
        errMsg.toLowerCase().includes("specified native messaging host");
      if (finalSaveFrameSent && !notFound) {
        finish({
          kind: "error",
          code: "save_outcome_uncertain",
          outcome_uncertain: true,
          message:
            "最后分片已发出但本地通道在返回确认前断开，保存结果未知；请打开 ChatQuarry 桌面端确认是否已入库。",
        });
        return;
      }
      finish({
        kind: "error",
        code: notFound ? "native_host_not_registered" : "native_host_disconnected",
        message: notFound
          ? "未注册 ChatQuarry 本地 Native Messaging Host（请先运行 cq-native-host register）。"
          : "本地通道意外断开，本次未保存。",
      });
    });

    sendNext();
  });
}

function isFallbackEligible(code: string): boolean {
  return [
    "desktop_not_running",
    "native_host_not_registered",
    "native_host_unavailable",
    "native_host_disconnected",
    "native_host_timeout",
    "vault_locked",
    "vault_closed",
  ].includes(code);
}

async function pingDesktop(): Promise<
  | { ok: true; app_version: string; vault_ready: boolean; scopes: IpcScopeSummary[] }
  | { ok: false; code: string; message: string; can_download_fallback: boolean }
> {
  const resp = await sendNativeSequence([{ op: "ping" }]);
  if (resp.kind === "pong") {
    if (resp.protocol_version !== IPC_PROTOCOL_VERSION) {
      return {
        ok: false,
        code: "unsupported_protocol_version",
        message: `桌面端 IPC 协议版本（v${resp.protocol_version}）与当前扩展（v${IPC_PROTOCOL_VERSION}）不兼容，请同步升级后再试。`,
        can_download_fallback: true,
      };
    }
    return {
      ok: true,
      app_version: resp.app_version,
      vault_ready: resp.vault_ready,
      scopes: resp.scopes,
    };
  }
  const err =
    resp.kind === "error"
      ? resp
      : { code: "desktop_not_running", message: "ChatQuarry 桌面端未运行，本次未保存。" };
  return {
    ok: false,
    code: err.code,
    message: err.message,
    can_download_fallback: isFallbackEligible(err.code),
  };
}

/**
 * Full service-worker message handler (exported for end-to-end mocked Chrome integration tests, R3-01).
 */
export async function handleRequest(
  req: ExtensionBgRequest,
  sender?: chrome.runtime.MessageSender,
): Promise<ExtensionBgResponse> {
  if (!req || typeof req !== "object" || typeof (req as { type?: unknown }).type !== "string") {
    return { ok: false, code: "malformed_request", message: "扩展内部消息格式无效。" };
  }

  const auth = validateSenderForRequest(
    req,
    sender,
    chrome.runtime.id,
    chrome.runtime.getURL("popup.html"),
  );
  if (!auth.ok) {
    return { ok: false, code: auth.code, message: auth.message };
  }

  if (req.type === "get_selected_scope") {
    const activeTabId =
      typeof req.active_tab_id === "number" && Number.isInteger(req.active_tab_id) && req.active_tab_id >= 0
        ? req.active_tab_id
        : null;
    const bundle = await withSelectionStateLock(() => loadSelectionBundle());
    const platState = getPlatformState(bundle, req.platform);
    const tabEntry = getValidTabEntry(platState, activeTabId);
    const effectiveScope = tabEntry ? tabEntry.scope_id : platState.default_scope_id;
    const effectiveVer = tabEntry ? tabEntry.version : platState.version;
    return {
      ok: true,
      kind: "scope_selected",
      platform: req.platform,
      scope_id: effectiveScope,
      selection_version: effectiveVer,
    };
  }

  if (req.type === "set_selected_scope") {
    if (req.platform !== "chatgpt" || !req.scope_id || !req.scope_id.trim()) {
      return { ok: false, code: "invalid_input", message: "目标账号空间参数无效。" };
    }
    const activeTabId =
      typeof req.active_tab_id === "number" && Number.isInteger(req.active_tab_id) && req.active_tab_id >= 0
        ? req.active_tab_id
        : null;
    const ver = await saveSelectedScope(req.platform, req.scope_id.trim(), activeTabId);
    return {
      ok: true,
      kind: "scope_selected",
      platform: req.platform,
      scope_id: req.scope_id.trim(),
      selection_version: ver,
    };
  }

  if (req.type === "ping") {
    const ping = await pingDesktop();
    if (!ping.ok) {
      return {
        ok: false,
        code: ping.code,
        message: ping.message,
        can_download_fallback: ping.can_download_fallback,
      };
    }
    const selected_scopes: Record<string, string> = {};
    const stale_platforms: string[] = [];
    const activeTabId =
      typeof req.active_tab_id === "number" && Number.isInteger(req.active_tab_id) && req.active_tab_id >= 0
        ? req.active_tab_id
        : null;

    await withSelectionStateLock(async () => {
      const bundle = await loadSelectionBundle();
      let dirty = false;
      for (const plat of ["chatgpt"] as SupportedPlatform[]) {
        const platState = getPlatformState(bundle, plat);
        const tabEntry = getValidTabEntry(platState, activeTabId);
        const effective = tabEntry ? tabEntry.scope_id : platState.default_scope_id;
        if (effective) {
          if (ping.scopes.some((s) => s.platform === plat && s.id === effective)) {
            selected_scopes[plat] = effective;
          } else {
            stale_platforms.push(plat);
            if (scrubDeletedScopeInBundle(bundle, plat, effective)) {
              dirty = true;
            }
          }
        }
      }
      if (dirty) {
        await chrome.storage.local.set({ [SELECTED_SCOPES_KEY]: bundle });
      }
    });
    return {
      ok: true,
      kind: "pong",
      app_version: ping.app_version,
      vault_ready: ping.vault_ready,
      scopes: ping.scopes,
      selected_scopes,
      stale_platforms,
    };
  }

  if (req.type === "create_default_scope") {
    if (req.platform !== "chatgpt") {
      return { ok: false, code: "unsupported_platform", message: "当前 MVP 仅支持 ChatGPT 空间。" };
    }
    if (!req.user_confirmed) {
      return {
        ok: false,
        code: "confirmation_required",
        message: "创建默认账号空间需要用户明确确认。",
      };
    }
    const resp = await sendNativeSequence([
      {
        op: "create_default_scope",
        platform: req.platform,
        display_name: req.display_name,
        user_confirmed: true,
      },
    ]);
    if (resp.kind === "scope_created") {
      const activeTabId =
        typeof req.active_tab_id === "number" && Number.isInteger(req.active_tab_id) && req.active_tab_id >= 0
          ? req.active_tab_id
          : null;
      await saveSelectedScope(req.platform, resp.scope.id, activeTabId);
      return { ok: true, kind: "scope_created", scope: resp.scope };
    }
    const err = resp.kind === "error" ? resp : { code: "unexpected_reply", message: "创建空间失败" };
    return {
      ok: false,
      code: err.code,
      message: err.message,
      can_download_fallback: isFallbackEligible(err.code),
    };
  }

  if (req.type === "resolve_target_scope") {
    if (req.platform !== "chatgpt") {
      return { ok: false, code: "unsupported_platform", message: "当前 MVP 仅支持 ChatGPT。" };
    }
    const ping = await pingDesktop();
    if (!ping.ok) {
      return {
        ok: false,
        code: ping.code,
        message: ping.message,
        can_download_fallback: ping.can_download_fallback,
      };
    }
    const platformScopes = ping.scopes.filter((s) => s.platform === req.platform);
    const tabBinding: TabScopeBinding | null = req.preferred_scope_id?.trim()
      ? {
          scopeId: req.preferred_scope_id.trim(),
          selectionVersion: req.preferred_selection_version ?? 0,
        }
      : null;
    const senderTabId =
      typeof sender?.tab?.id === "number" && Number.isInteger(sender.tab.id) && sender.tab.id >= 0
        ? sender.tab.id
        : null;

    const decision = await withSelectionStateLock(async () => {
      const bundle = await loadSelectionBundle();
      const platState = getPlatformState(bundle, req.platform);
      const res = resolveTargetScopeDecision(platformScopes, platState, tabBinding, senderTabId);
      if (!res.ok) {
        if (res.clearSaved && res.staleScopeId) {
          if (scrubDeletedScopeInBundle(bundle, req.platform, res.staleScopeId)) {
            await chrome.storage.local.set({ [SELECTED_SCOPES_KEY]: bundle });
          }
        }
        return res;
      }

      // Bind this tab's resolved scope & exact version into persistent per-tab history so
      // `save_capture` always enforces an exact `(tabId, scope_id, version)` match (R3-01).
      if (senderTabId !== null) {
        const existing = platState.tab_history[String(senderTabId)];
        if (
          !existing ||
          existing.scope_id !== res.scope.id ||
          existing.version !== res.selectionVersion
        ) {
          platState.tab_history[String(senderTabId)] = {
            scope_id: res.scope.id,
            version: res.selectionVersion,
          };
          pruneTabHistoryFailSafe(platState);
          await chrome.storage.local.set({ [SELECTED_SCOPES_KEY]: bundle });
        }
      }
      return res;
    });

    if (!decision.ok) {
      return {
        ok: false,
        code: decision.code,
        message: decision.message,
        clear_tab_confirmation: decision.clearTabConfirmation,
        scopes: platformScopes,
        can_download_fallback: false,
      };
    }

    return {
      ok: true,
      kind: "target_scope_resolved",
      scope: decision.scope,
      all_platform_scopes: platformScopes,
      selection_version: decision.selectionVersion,
      require_reconfirm: decision.requireReconfirm,
      clear_tab_confirmation: decision.clearTabConfirmation,
    };
  }

  if (req.type === "save_capture") {
    if (!req.payload || req.payload.platform !== "chatgpt") {
      return { ok: false, code: "unsupported_platform", message: "当前 MVP 仅支持 ChatGPT 采集载荷。" };
    }
    const targetScopeId = req.scope_id?.trim() || "";
    if (!targetScopeId) {
      return {
        ok: false,
        code: "scope_selection_required",
        message: "必须指定明确的目标账号空间后再保存。",
        clear_tab_confirmation: true,
        can_download_fallback: false,
      };
    }

    const senderTabId =
      typeof sender?.tab?.id === "number" && Number.isInteger(sender.tab.id) && sender.tab.id >= 0
        ? sender.tab.id
        : null;

    // 1. Pre-check per-tab & global selection state BEFORE contacting Desktop (R3-01).
    const preBundle = await withSelectionStateLock(() => loadSelectionBundle());
    const preCheck = validateSaveSelectionState(
      getPlatformState(preBundle, req.payload.platform),
      senderTabId,
      targetScopeId,
      req.selection_version,
    );
    if (!preCheck.ok) {
      return {
        ok: false,
        code: preCheck.code,
        message: preCheck.message,
        clear_tab_confirmation: true,
        can_download_fallback: false,
      };
    }

    const ping = await pingDesktop();
    if (!ping.ok) {
      return {
        ok: false,
        code: ping.code,
        message: ping.message,
        can_download_fallback: ping.can_download_fallback,
      };
    }

    const platformScopes = ping.scopes.filter((s) => s.platform === req.payload.platform);
    if (!platformScopes.some((s) => s.id === targetScopeId)) {
      await scrubDeletedScopeFromState(req.payload.platform, targetScopeId);
      return {
        ok: false,
        code: "scope_selection_stale",
        message: "目标账号空间已不存在或已被删除，为防止误投递已拒绝保存，请重新选择空间。",
        clear_tab_confirmation: true,
        scopes: platformScopes,
        can_download_fallback: false,
      };
    }

    let frames: SaveChunkFrame[];
    try {
      frames = await buildCaptureChunkFrames(req.payload, targetScopeId);
    } catch (e) {
      return {
        ok: false,
        code: "payload_chunk_error",
        message: e instanceof Error ? e.message : "序列化对话载荷失败，本次未保存。",
      };
    }

    // 2. Re-verify per-tab & global selection state IMMEDIATELY BEFORE posting chunk 0,
    // catching any Popup scope change that raced during `pingDesktop()` or chunk encoding (R3-01)!
    const postBundle = await withSelectionStateLock(() => loadSelectionBundle());
    const postCheck = validateSaveSelectionState(
      getPlatformState(postBundle, req.payload.platform),
      senderTabId,
      targetScopeId,
      req.selection_version,
    );
    if (!postCheck.ok) {
      return {
        ok: false,
        code: postCheck.code,
        message: postCheck.message,
        clear_tab_confirmation: true,
        can_download_fallback: false,
      };
    }

    const saveResp = await sendNativeSequence(frames, {
      eventId: req.payload.event_id,
      platform: req.payload.platform,
      scopeId: targetScopeId,
      chunkTotal: frames.length,
    });

    if (saveResp.kind === "save_committed") {
      return { ok: true, kind: "saved", report: saveResp.report };
    }
    const err =
      saveResp.kind === "error"
        ? saveResp
        : {
            code: "unexpected_reply",
            message: "保存未返回明确确认，本次视为失败。",
            outcome_uncertain: false,
          };
    return {
      ok: false,
      code: err.code,
      message: err.message,
      outcome_uncertain: Boolean(err.outcome_uncertain),
      can_download_fallback: !err.outcome_uncertain && isFallbackEligible(err.code),
    };
  }

  return { ok: false, code: "unknown_request", message: "未知扩展内部请求。" };
}

if (typeof chrome !== "undefined" && chrome.runtime?.onMessage) {
  chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
    handleRequest(message as ExtensionBgRequest, sender)
      .then(sendResponse)
      .catch(() => {
        sendResponse({
          ok: false,
          code: "internal_extension_error",
          message: "扩展内部处理异常，本次未保存。",
        } satisfies ExtensionBgResponse);
      });
    return true;
  });
}
