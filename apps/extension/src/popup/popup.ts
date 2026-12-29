import {
  EXT_EXPERIMENTAL_NOTICE_EN,
  EXT_EXPERIMENTAL_NOTICE_ZH,
  type ExtensionBgResponse,
} from "../shared/protocol.ts";

const DEFAULT_CHATGPT_SCOPE_NAME = "ChatGPT（浏览器保存）";

const expNotice = document.getElementById("exp-notice") as HTMLElement;
const connStatus = document.getElementById("conn-status") as HTMLElement;
const refreshBtn = document.getElementById("refresh-btn") as HTMLButtonElement;
const noScopeBox = document.getElementById("no-scope-box") as HTMLElement;
const createDefaultBtn = document.getElementById("create-default-btn") as HTMLButtonElement;
const scopeListBox = document.getElementById("scope-list-box") as HTMLElement;
const scopeSelect = document.getElementById("scope-select") as HTMLSelectElement;
const feedback = document.getElementById("feedback") as HTMLElement;

expNotice.textContent = `${EXT_EXPERIMENTAL_NOTICE_ZH} ${EXT_EXPERIMENTAL_NOTICE_EN}`;

function showFeedback(text: string, isError = false): void {
  feedback.textContent = text;
  feedback.dataset.kind = isError ? "error" : "ok";
  feedback.hidden = false;
}

async function getActiveTabId(): Promise<number | null> {
  if (typeof chrome.tabs?.query !== "function") {
    return null;
  }
  try {
    const tabs = await chrome.tabs.query({ active: true, currentWindow: true });
    const id = tabs[0]?.id;
    return typeof id === "number" ? id : null;
  } catch {
    return null;
  }
}

async function refreshState(): Promise<void> {
  connStatus.textContent = "正在检测本机 ChatQuarry 桌面端…";
  noScopeBox.hidden = true;
  scopeListBox.hidden = true;

  const activeTabId = await getActiveTabId();
  const resp = await chrome.runtime.sendMessage<ExtensionBgResponse>({
    type: "ping",
    active_tab_id: activeTabId,
  });
  if (!resp || !resp.ok || resp.kind !== "pong") {
    const msg = resp && !resp.ok ? `${resp.message} (${resp.code})` : "桌面端未连接";
    connStatus.textContent = `未连接：${msg}`;
    return;
  }

  connStatus.textContent = `已连接本机桌面端 v${resp.app_version}（档案库就绪）`;
  const chatgptScopes = resp.scopes.filter((s) => s.platform === "chatgpt");
  if (chatgptScopes.length === 0) {
    noScopeBox.hidden = false;
    if (resp.stale_platforms.includes("chatgpt")) {
      showFeedback("此前选中的 ChatGPT 账号空间已不存在，请重新确认创建或导入。", true);
    }
    return;
  }

  scopeListBox.hidden = false;
  scopeSelect.replaceChildren();
  const selectedId = resp.selected_scopes["chatgpt"] || "";

  // Always show explicit placeholder when user has not explicitly selected a live scope (never auto-pick silently).
  if (!selectedId) {
    const placeholder = document.createElement("option");
    placeholder.value = "";
    placeholder.textContent = "— 请明确选择归档目标空间 —";
    placeholder.selected = true;
    scopeSelect.appendChild(placeholder);
  }

  for (const sc of chatgptScopes) {
    const opt = document.createElement("option");
    opt.value = sc.id;
    opt.textContent = sc.display_name;
    if (sc.id === selectedId) {
      opt.selected = true;
    }
    scopeSelect.appendChild(opt);
  }

  if (resp.stale_platforms.includes("chatgpt")) {
    showFeedback(
      "此前选中的账号空间已不存在；为防止跨账号误投递，扩展未自动切换，请重新选择目标空间。",
      true,
    );
  }
}

refreshBtn.addEventListener("click", () => {
  feedback.hidden = true;
  void refreshState();
});

createDefaultBtn.addEventListener("click", async (ev) => {
  if (!ev.isTrusted) return;
  createDefaultBtn.disabled = true;
  const activeTabId = await getActiveTabId();
  const resp = await chrome.runtime.sendMessage<ExtensionBgResponse>({
    type: "create_default_scope",
    platform: "chatgpt",
    display_name: DEFAULT_CHATGPT_SCOPE_NAME,
    user_confirmed: true,
    active_tab_id: activeTabId,
  });
  createDefaultBtn.disabled = false;
  if (resp && resp.ok && resp.kind === "scope_created") {
    showFeedback(`已创建并选中默认空间：${resp.scope.display_name}`);
    await refreshState();
  } else {
    const msg = resp && !resp.ok ? resp.message : "创建失败";
    showFeedback(msg, true);
  }
});

scopeSelect.addEventListener("change", async () => {
  const val = scopeSelect.value.trim();
  if (!val) return;
  const activeTabId = await getActiveTabId();
  const resp = await chrome.runtime.sendMessage<ExtensionBgResponse>({
    type: "set_selected_scope",
    platform: "chatgpt",
    scope_id: val,
    active_tab_id: activeTabId,
  });
  if (resp && resp.ok) {
    showFeedback("已显式更新 ChatGPT 归档目标空间（当前标签页下次保存将重新确认目标空间）。");
  } else {
    const msg = resp && !resp.ok ? resp.message : "更新目标空间失败";
    showFeedback(msg, true);
  }
});

void refreshState();
