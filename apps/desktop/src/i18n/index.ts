export type Locale = "zh-CN" | "en";

export const EXPERIMENTAL_NOTICE_ZH =
  "实验性导入 · 仅经合成样本测试，尚未验证真实平台导出文件。";
export const EXPERIMENTAL_NOTICE_EN =
  "Experimental import · Tested with synthetic fixtures only. Real platform exports have not been verified.";
export const EXPERIMENTAL_MIXED_NOTICE_ZH =
  "实验性导入 · ChatGPT 已通过真实官方导出验证（2026-12-31）；DeepSeek 与 Claude 仅经合成样本测试，尚未验证真实导出文件。";
export const EXPERIMENTAL_MIXED_NOTICE_EN =
  "Experimental import · ChatGPT verified against a real official export (2026-12-31); DeepSeek and Claude tested with synthetic fixtures only, real exports not yet verified.";
export const PLAINTEXT_BACKUP_WARNING_ZH =
  "警告：此备份包包含明文 SQLite 对话数据库，不含外置身份密钥；请妥善保管并依赖系统权限或磁盘加密，切勿上传至公开位置。";
export const PLAINTEXT_BACKUP_WARNING_EN =
  "WARNING: This backup contains a plaintext SQLite conversation database without the external identity key. Store it privately with OS permissions or disk encryption and never upload it publicly.";

export interface Messages {
  appSubtitle: string;
  langToggle: string;
  importBtn: string;
  demoBtn: string;
  clearDemoBtn: string;
  plaintextNotice: string;
  browserPreviewNotice: string;
  healthReady: string;
  healthKeyUnavailable: string;
  searchPlaceholder: string;
  searchSubmit: string;
  searchClear: string;
  filterAll: string;
  filterPlatform: string;
  filterRole: string;
  roleUser: string;
  roleAssistant: string;
  roleSystem: string;
  roleUnknown: string;
  filterFavoriteOnly: string;
  filterUnknownTime: string;
  sortRelevance: string;
  sortNewest: string;
  sortOldest: string;
  recentConversations: string;
  searchStats: (convs: number, ms: number, mode: string) => string;
  scanModeFts: string;
  scanModeControlled: string;
  scanTruncatedNotice: string;
  staleCursorNotice: string;
  refreshBtn: string;
  loadMore: string;
  noConversationsYet: string;
  noSearchResults: string;
  hitCountLabel: (n: number) => string;
  inactiveBranchTag: string;
  demoBadge: string;
  selectConversationPrompt: string;
  inConvFindPlaceholder: string;
  prevMatch: string;
  nextMatch: string;
  completenessFull: string;
  completenessPartial: string;
  completenessUnknown: string;
  metaMessages: (n: number) => string;
  metaMissingAttachments: (n: number) => string;
  metaUnknownBlocks: string;
  metaOtherBranches: string;
  inactiveBranchBanner: string;
  returnActiveBranch: string;
  loadEarlier: string;
  loadLater: string;
  copyPlain: string;
  copyMarkdown: string;
  copyCode: string;
  copiedToast: string;
  favoriteAdd: string;
  favoriteRemove: string;
  timeUnknown: string;
  reasoningToggle: string;
  missingAttachmentLabel: string;
  unknownBlockLabel: string;
  remoteImageBlocked: (alt: string, host?: string | null) => string;
  expandChunkBtn: (shown: number, total: number) => string;
  externalLinkTitle: string;
  externalLinkDesc: string;
  externalLinkConfirm: string;
  cancelBtn: string;
  closeBtn: string;
  importModalTitle: string;
  tabManualPaste: string;
  tabLocalFile: string;
  tabDemoArchive: string;
  scopeLabel: string;
  newScopePlaceholder: string;
  createScopeBtn: string;
  platformLabel: string;
  pasteModeLabel: string;
  modeFragment: string;
  modeQa: string;
  modeDocument: string;
  titleOptionalLabel: string;
  sourceUrlOptionalLabel: string;
  pasteContentLabel: string;
  pasteQuestionLabel: string;
  pasteAnswerLabel: string;
  savePasteBtn: string;
  manualUsableHint: string;
  filePathLabel: string;
  filePathPlaceholder: string;
  dropHint: string;
  txtMdFallbackLabel: string;
  previewFileBtn: string;
  commitImportBtn: string;
  previewSummaryTitle: string;
  previewPlatform: string;
  previewFormat: string;
  previewCounts: (convs: number, msgs: number) => string;
  previewStrongTagYes: string;
  previewStrongTagNo: string;
  previewConflictWarn: string;
  importSuccessTitle: string;
  importSuccessDetail: (insertedC: number, updatedC: number, skippedC: number, insertedM: number) => string;
  importFastSkipped: string;
  partialFailureTitle: string;
  partialFailureBody: (committed: number, failedIdx: number, runId: string, reason: string) => string;
  legacyTagTitle: string;
  legacyTagBody: string;
  legacyTagConfirmBtn: string;
  keyUnavailableWarn: string;
  demoSectionDesc: string;
  demoLoadBtn: string;
  demoClearBtn: string;
  demoLoadedNotice: string;
  demoClearedNotice: (scopes: number, convs: number) => string;
  experimentalBadge: string;
  experimentalNotice: string;
  platformManual: string;
  branchCountLabel: (n: number) => string;
  revisionCountLabel: (n: number) => string;
  openSourceUrlBtn: string;
  autoCreateScopeOption: string;
  autoDetectPlatformOption: string;
  platformExperimentalOption: (name: string) => string;
  loadedDemoScopesLabel: (names: string) => string;
  dropOverlayText: string;
  copyFailedToast: string;
  indexRebuildNotice: string;
  indexRebuildBtn: string;
  indexRebuiltToast: (docs: number) => string;
  expandEarlierChunkBtn: (shownStart: number, total: number) => string;
  expandLaterChunkBtn: (shownEnd: number, total: number) => string;
  blockPageStatus: (start1: number, end: number, total: number) => string;
  loadPrevBlocksBtn: string;
  loadNextBlocksBtn: string;
  sourceFileChangedNotice: string;
  fileTooLargeError: (maxMiB: number) => string;
  unsupportedTextExtError: string;
  backupRestoreBtn: string;
  exportMdBtn: string;
  deleteConvBtn: string;
  exportModalTitle: string;
  exportFormatLabel: string;
  exportFormatMarkdown: string;
  exportFormatObsidian: string;
  exportOutputDirLabel: string;
  exportOutputDirPlaceholder: string;
  exportIncludeReasoningLabel: string;
  exportPlaintextNotice: string;
  exportScopeHint: string;
  exportSubmitBtn: string;
  exportSuccessTitle: string;
  exportSuccessMeta: (msgs: number, blocks: number, bytes: number) => string;
  exportOmissionsLabel: string;
  exportSanitizationLabel: string;
  exportBranchLabel: string;
  exportBranchRequiredWarn: (count: number) => string;
  exportBranchPlaceholder: string;
  exportBranchOptionLabel: (idx: number, msgs: number, isActive: boolean, preview: string) => string;
  restoreCarryOverScopesNote: (scopes: number, markers: number) => string;
  restoreUnpreservableMarkersWarn: (count: number) => string;
  deleteModalTitle: string;
  deleteImpactSummary: (msgs: number, revs: number, blocks: number) => string;
  deleteBlockReimportLabel: string;
  deleteNoReliableIdWarn: string;
  deleteKeyUnavailableWarn: string;
  deleteScopeLimitNote: string;
  deleteConfirmCheckLabel: string;
  deleteConfirmBtn: string;
  deleteSuccessToast: (blocked: boolean) => string;
  deleteWalPendingToast: string;
  backupModalTitle: string;
  tabCreateBackup: string;
  tabRestoreBackup: string;
  tabDeletionMarkers: string;
  plaintextBackupWarning: string;
  backupDestLabel: string;
  backupDestPlaceholder: string;
  backupCreateBtn: string;
  backupSuccessTitle: string;
  backupSuccessMeta: (convs: number, msgs: number, bytes: number) => string;
  restorePathLabel: string;
  restorePathPlaceholder: string;
  restoreVerifyBtn: string;
  restorePreviewTitle: string;
  restoreSnapshotLabel: string;
  restoreCurrentLabel: string;
  restoreCountsLine: (convs: number, msgs: number, branches: number, favs: number, markers: number) => string;
  restoreResurrectWarn: string;
  restoreCrossVaultKeyWarn: string;
  restoreFtsRebuildNote: string;
  restorePreserveMarkersLabel: string;
  restoreAutoBackupNote: string;
  restoreConfirmCheckLabel: string;
  restoreCommitBtn: string;
  restoreSuccessTitle: string;
  restoreSuccessMeta: (convs: number, msgs: number, preserved: number) => string;
  restorePreBackupLabel: string;
  markersDesc: string;
  markersEmpty: string;
  markersCountBadge: (n: number) => string;
  markersClearBtn: string;
  markersClearConfirm: (name: string, count: number) => string;
  markersClearedToast: (n: number) => string;
  loadingLabel: string;
}

export const MESSAGES: Record<Locale, Messages> = {
  "zh-CN": {
    appSubtitle: "v0.1.0-alpha · 本地优先 AI 对话档案库",
    langToggle: "EN",
    importBtn: "+ 导入对话",
    demoBtn: "合成演示",
    clearDemoBtn: "清除演示",
    plaintextNotice:
      "当前版本本地数据库为明文存储，依赖操作系统账号权限与磁盘加密（FileVault / BitLocker）。",
    browserPreviewNotice:
      "当前运行在浏览器预览模式，未连接桌面端 Rust 内核。请通过 Tauri 桌面端启动以使用本地存储与检索。",
    healthReady: "本地库就绪 · FTS5 安全删除已启用",
    healthKeyUnavailable: "身份密钥不可用（已暂停强账号绑定，阅读与手动保存不受影响）",
    searchPlaceholder: "搜索所有已归档 AI 对话（支持中文两字词、代码标识符、\"精确短语\"）…  ⌘K / Ctrl+K",
    searchSubmit: "搜索",
    searchClear: "清空",
    filterAll: "全部",
    filterPlatform: "平台",
    filterRole: "角色",
    roleUser: "用户",
    roleAssistant: "AI",
    roleSystem: "系统",
    roleUnknown: "未标注",
    filterFavoriteOnly: "仅收藏",
    filterUnknownTime: "时间未知",
    sortRelevance: "相关度",
    sortNewest: "最新",
    sortOldest: "最早",
    recentConversations: "最近归档会话",
    searchStats: (convs, ms, mode) => `命中 ${convs} 个会话 · ${ms} ms · ${mode}`,
    scanModeFts: "FTS5 索引",
    scanModeControlled: "受控扫描",
    scanTruncatedNotice: "受控扫描达到单次上限，未穷尽全部记录；建议补充更具体关键词缩小范围。",
    staleCursorNotice: "档案库在翻页期间发生了变更，请刷新当前搜索结果。",
    refreshBtn: "刷新结果",
    loadMore: "加载更多",
    noConversationsYet: "本地档案库为空。点击右上角「+ 导入对话」粘贴内容、导入本地文件或加载三站合成演示。",
    noSearchResults: "未找到匹配的对话记录。",
    hitCountLabel: (n) => `${n} 处命中`,
    inactiveBranchTag: "非活动分支",
    demoBadge: "演示",
    selectConversationPrompt: "从左侧选择一条会话或搜索结果即可查看完整上下文。",
    inConvFindPlaceholder: "会话内查找… (⌘F / Ctrl+F)",
    prevMatch: "上一处",
    nextMatch: "下一处",
    completenessFull: "完整记录",
    completenessPartial: "部分记录",
    completenessUnknown: "完整性未知",
    metaMessages: (n) => `${n} 条消息`,
    metaMissingAttachments: (n) => `缺失 ${n} 个附件`,
    metaUnknownBlocks: "含未解析块",
    metaOtherBranches: "存在其他分支",
    inactiveBranchBanner: "当前正在只读查看非活动历史分支的命中上下文（不会改写原平台活动路径）。",
    returnActiveBranch: "返回默认活动路径",
    loadEarlier: "加载更早消息",
    loadLater: "加载后续消息",
    copyPlain: "复制纯文本",
    copyMarkdown: "复制 Markdown",
    copyCode: "复制代码",
    copiedToast: "已复制到剪贴板",
    favoriteAdd: "收藏",
    favoriteRemove: "已收藏",
    timeUnknown: "时间未知",
    reasoningToggle: "查看折叠的可见思考过程（默认不参与搜索）",
    missingAttachmentLabel: "缺失附件引用",
    unknownBlockLabel: "未解析内容块",
    remoteImageBlocked: (alt, host) =>
      `[远程图片已离线拦截${alt ? `：${alt}` : ""}${host ? ` (${host})` : ""}]`,
    expandChunkBtn: (shown, total) => `展开更多正文（已预览 ${shown} / ${total} 字符）`,
    externalLinkTitle: "确认打开外部链接",
    externalLinkDesc: "为保护本地离线安全，应用不会自动访问或预取任何外链。是否使用系统浏览器打开以下规范化地址？",
    externalLinkConfirm: "确认在浏览器打开",
    cancelBtn: "取消",
    closeBtn: "关闭",
    importModalTitle: "导入本地档案",
    tabManualPaste: "手动粘贴（可用）",
    tabLocalFile: "本地文件导入",
    tabDemoArchive: "三站合成演示",
    scopeLabel: "目标账号空间",
    newScopePlaceholder: "输入新空间名称（如：个人工作）",
    createScopeBtn: "新建空间",
    platformLabel: "来源平台",
    pasteModeLabel: "归档模式",
    modeFragment: "保存片段（单条正文/提示词）",
    modeQa: "保存一轮问答（分别填问与答）",
    modeDocument: "保存完整文本（不猜角色）",
    titleOptionalLabel: "标题（可选，留空自动提取首行）",
    sourceUrlOptionalLabel: "原始链接（可选，仅接受 http/https）",
    pasteContentLabel: "粘贴正文",
    pasteQuestionLabel: "用户提问",
    pasteAnswerLabel: "AI 回答",
    savePasteBtn: "保存到本地档案",
    manualUsableHint: "无需等待平台适配器，任意平台内容均可直接离线保存、搜索与复制；缺少结构时不强猜角色。",
    filePathLabel: "本地文件路径（支持将 ZIP / JSON / TXT / MD 拖入窗口，或直接输入路径）",
    filePathPlaceholder: "例如：/path/to/export.zip 或 conversations.json",
    dropHint: "支持将文件拖放到窗口中自动填充路径；所有文件仅在本地流式校验并生成短期后端句柄。",
    txtMdFallbackLabel: "或直接选择本地 .txt / .md 文本文件导入：",
    previewFileBtn: "校验并预览",
    commitImportBtn: "确认导入到本空间",
    previewSummaryTitle: "导入预览（尚未写入数据库）",
    previewPlatform: "识别平台",
    previewFormat: "来源格式",
    previewCounts: (convs, msgs) => `预计 ${convs} 个会话，${msgs} 条可见消息`,
    previewStrongTagYes: "包含强账号标识（将使用库外独立 HMAC 密钥校验与隔离）",
    previewStrongTagNo: "无强账号标识（按所选账号空间归档）",
    previewConflictWarn: "账号空间存在冲突或需先确认旧标签升级，请检查目标空间。",
    importSuccessTitle: "导入已完成",
    importSuccessDetail: (ic, uc, sc, im) =>
      `新增 ${ic} 个会话、更新 ${uc} 个、跳过 ${sc} 个，新增 ${im} 条消息。`,
    importFastSkipped: "与已提交历史包完全一致，已安全快速跳过（新增 0 条）。",
    partialFailureTitle: "部分提交后导入中断",
    partialFailureBody: (committed, failedIdx, runId, reason) =>
      `已安全提交前 ${committed} 个会话，在第 ${failedIdx + 1} 个会话处中止（运行 ID：${runId}，原因码：${reason}）。失败批次已整批回滚，修复后可直接重试，已提交会话不会重复。`,
    legacyTagTitle: "检测到旧版无密钥账号标签，需您显式确认",
    legacyTagBody:
      "该账号空间保留了升级前的旧格式账号标签，且与当前导出包匹配。系统不会静默重绑，请确认是否将其升级为独立密钥 HMAC-SHA256 标签后继续导入。",
    legacyTagConfirmBtn: "确认升级旧账号标签并继续导入",
    keyUnavailableWarn:
      "当前库的外置身份密钥缺失或校验不匹配，系统已暂停强账号绑定以避免错误混写。",
    demoSectionDesc:
      "加载 ChatGPT、DeepSeek、Claude 三组完全由人工合成的脱敏样本，立即体验跨平台中文检索、分支与高亮。演示数据与个人空间严格隔离，可随时一键彻底清除。",
    demoLoadBtn: "一键加载三站合成演示",
    demoClearBtn: "一键清除全部演示数据（保留个人档案）",
    demoLoadedNotice: "已加载三站合成演示数据（is_demo=true，与个人空间严格隔离）。",
    demoClearedNotice: (scopes, convs) =>
      `已彻底清除 ${scopes} 个演示空间与 ${convs} 个演示会话（含对应 FTS5 索引），个人数据未受影响。`,
    experimentalBadge: "实验性 · 仅合成已测",
    experimentalNotice: EXPERIMENTAL_NOTICE_ZH,
    platformManual: "手动归档",
    branchCountLabel: (n) => `分支 ×${n}`,
    revisionCountLabel: (n) => `修订 ×${n}`,
    openSourceUrlBtn: "打开原会话链接",
    autoCreateScopeOption: "（自动创建默认空间）",
    autoDetectPlatformOption: "自动识别 / Auto",
    platformExperimentalOption: (name) => `${name}（实验）`,
    loadedDemoScopesLabel: (names) => `当前已加载演示空间：${names}`,
    dropOverlayText: "释放文件以校验并预览导入（仅本地处理，不会上传）",
    copyFailedToast: "无法写入剪贴板，请手动选择复制",
    indexRebuildNotice: "检测到搜索索引需要重建（已自动启用正文受控回退搜索，不会漏检历史记录）。",
    indexRebuildBtn: "立即重建索引",
    indexRebuiltToast: (docs) => `已完成搜索索引重建（${docs} 个文档）`,
    expandEarlierChunkBtn: (shownStart, total) =>
      `向上展开前文（当前自第 ${shownStart} / ${total} 字符起）`,
    expandLaterChunkBtn: (shownEnd, total) =>
      `向下展开更多正文（已展示至第 ${shownEnd} / ${total} 字符）`,
    blockPageStatus: (start1, end, total) =>
      `当前展示第 ${start1}–${end} / ${total} 个内容块（为控制单次响应在 1 MiB 内分页返回，前后可翻页续读；复制仍返回完整正文）`,
    loadPrevBlocksBtn: "↑ 上一页内容块",
    loadNextBlocksBtn: "↓ 下一页内容块",
    sourceFileChangedNotice: "所选文件在预览后发生了变化，旧预览句柄已作废且未写入数据，请重新校验并预览后再导入。",
    fileTooLargeError: (maxMiB) => `文本文件超过 ${maxMiB} MiB 单块大小上限，已拒绝读取。`,
    unsupportedTextExtError: "仅支持选择 .txt、.md 或 .markdown 文本文件。",
    backupRestoreBtn: "备份与恢复",
    exportMdBtn: "导出 MD",
    deleteConvBtn: "删除",
    exportModalTitle: "导出单会话 Markdown",
    exportFormatLabel: "导出格式",
    exportFormatMarkdown: "标准 Markdown (.md)",
    exportFormatObsidian: "Obsidian Markdown（含安全 YAML Frontmatter）",
    exportOutputDirLabel: "本地导出目录（不会覆盖已有文件，同名自动追加后缀）",
    exportOutputDirPlaceholder: "例如：/path/to/ChatQuarryExports",
    exportIncludeReasoningLabel: "包含已折叠的可见思考过程（默认不导出）",
    exportPlaintextNotice:
      "提示：导出的 Markdown 为明文文件，包含该会话数据库中的全部持久化内容块（不受阅读窗口分页截断），且不泄露本地数据库路径或账号标识。",
    exportScopeHint:
      "导出会自动清理危险 HTML/脚本与不安全链接，并将远程图片转为静态占位符；非活动分支、缺失附件和修订省略情况将如实记录。",
    exportSubmitBtn: "导出到本地目录",
    exportSuccessTitle: "Markdown 导出成功",
    exportSuccessMeta: (msgs, blocks, bytes) =>
      `已导出 ${msgs} 条消息、${blocks} 个完整内容块（${bytes} 字节）。`,
    exportOmissionsLabel: "省略与完整性说明",
    exportSanitizationLabel: "导出安全清理记录",
    exportBranchLabel: "导出分支路径（不会修改原会话活动状态）",
    exportBranchRequiredWarn: (count) =>
      `该会话未记录默认活动路径且存在 ${count} 条互斥分支，请先选择要导出的单一路径（绝不混拼互斥分支）。`,
    exportBranchPlaceholder: "请选择一条分支路径…",
    exportBranchOptionLabel: (idx, msgs, isActive, preview) =>
      `分支 ${idx}${isActive ? "（当前活动）" : ""} · ${msgs} 条消息${preview ? ` · ${preview}` : ""}`,
    restoreCarryOverScopesNote: (scopes, markers) =>
      `勾选保留防重导标记时，系统会同步保留 ${scopes} 个在旧备份之后新建的账号空间身份，以确保全部 ${markers} 条防重导标记不丢失。`,
    restoreUnpreservableMarkersWarn: (count) =>
      `警告：有 ${count} 条防重导标记与旧备份内的账号空间存在唯一身份冲突，无法安全保留；若继续恢复，必须取消勾选「保留防重导标记」以明确放弃这些标记。`,
    deleteModalTitle: "永久删除该会话",
    deleteImpactSummary: (msgs, revs, blocks) =>
      `将永久删除此会话及其 ${msgs} 条消息、${revs} 条修订、${blocks} 个内容块与对应 FTS5 全文索引。`,
    deleteBlockReimportLabel: "阻止从旧导出包重复导入（写入带密钥 HMAC 不可逆标记，不含明文 ID）",
    deleteNoReliableIdWarn:
      "该会话缺少可靠的平台原生 ID（例如手动粘贴）。删除后无法阻止重复导入，也不会按短文本全局封锁其他内容。",
    deleteKeyUnavailableWarn:
      "当前库的外置身份密钥不可用，无法写入防重导标记。若要立即删除，请取消勾选「阻止重复导入」，或先恢复身份密钥。",
    deleteScopeLimitNote:
      "安全边界说明：删除会在本机 SQLite 主库、FTS5（secure-delete）与 WAL 截断检查点中移除正文，但无法保证擦除 SSD 底层闪存块、系统快照（如 Time Machine / 卷影副本）或外部历史备份中的既有副本。",
    deleteConfirmCheckLabel: "我已了解这是永久删除操作，确认删除该会话",
    deleteConfirmBtn: "确认永久删除",
    deleteSuccessToast: (blocked) =>
      blocked
        ? "已永久删除会话并启用防重导标记"
        : "已永久删除会话（未启用防重导标记）",
    deleteWalPendingToast: "会话已删除，WAL 截断待空闲时完成",
    backupModalTitle: "本地备份、恢复与防重导管理",
    tabCreateBackup: "创建手动备份",
    tabRestoreBackup: "校验并恢复备份",
    tabDeletionMarkers: "防重导标记",
    plaintextBackupWarning: PLAINTEXT_BACKUP_WARNING_ZH,
    backupDestLabel: "备份保存目录或新 .zip 文件路径（绝不覆盖已有文件）",
    backupDestPlaceholder: "例如：/path/to/Backups/chatquarry-backup.zip 或备份目录",
    backupCreateBtn: "生成一致性备份包",
    backupSuccessTitle: "本地一致性备份已生成",
    backupSuccessMeta: (convs, msgs, bytes) =>
      `已验证快照包含 ${convs} 个会话、${msgs} 条消息，压缩包大小 ${bytes} 字节。`,
    restorePathLabel: "待恢复的本地备份 .zip 文件路径",
    restorePathPlaceholder: "例如：/path/to/Backups/chatquarry-backup.zip",
    restoreVerifyBtn: "隔离校验并预览恢复范围",
    restorePreviewTitle: "备份校验通过（尚未改动当前档案库）",
    restoreSnapshotLabel: "备份快照内容",
    restoreCurrentLabel: "当前档案库内容",
    restoreCountsLine: (convs, msgs, branches, favs, markers) =>
      `${convs} 会话 · ${msgs} 消息 · ${branches} 分支点 · ${favs} 收藏 · ${markers} 防重导标记`,
    restoreResurrectWarn:
      "注意：当前库存在更新的删除记录或防重导标记；恢复较旧备份可能导致之前已删除的会话重新出现在档案库中。",
    restoreCrossVaultKeyWarn:
      "提示：此备份来自另一档案库或本机缺少对应的外置身份密钥。恢复后仍可正常离线阅读、检索与导出，但强账号绑定与新增防重导标记将暂停。",
    restoreFtsRebuildNote: "检测到备份内的搜索索引需要更新，恢复时会在临时隔离区自动完整重建后再切换。",
    restorePreserveMarkersLabel: "保留当前同库的防重导标记（推荐，避免旧导出包重导其他已删会话）",
    restoreAutoBackupNote: "正式切换前，系统会自动为当前档案库生成一份可回滚的预恢复备份；若切换失败将自动回滚，原库不受损。",
    restoreConfirmCheckLabel: "我已核对恢复范围与明文/已删重现提示，确认用此备份替换当前库",
    restoreCommitBtn: "执行安全恢复",
    restoreSuccessTitle: "备份恢复完成",
    restoreSuccessMeta: (convs, msgs, preserved) =>
      `已恢复 ${convs} 个会话、${msgs} 条消息，保留 ${preserved} 条防重导标记。`,
    restorePreBackupLabel: "自动生成的恢复前备份位置",
    markersDesc:
      "每条防重导标记仅以库外密钥计算的 HMAC-SHA256 摘要存储（不含明文会话 ID）。清除某空间的标记后，再次导入历史导出包将允许重新导入对应会话。",
    markersEmpty: "当前所有账号空间均无防重导标记。",
    markersCountBadge: (n) => `${n} 条阻止标记`,
    markersClearBtn: "清除标记以允许重导",
    markersClearConfirm: (name, count) => `确认清除「${name}」的 ${count} 条防重导标记？`,
    markersClearedToast: (n) => `已清除 ${n} 条防重导标记，现可重新导入历史记录`,
    loadingLabel: "处理中…",
  },
  en: {
    appSubtitle: "v0.1.0-alpha · Local-First AI Conversation Archive",
    langToggle: "中文",
    importBtn: "+ Import",
    demoBtn: "Demo",
    clearDemoBtn: "Clear Demo",
    plaintextNotice:
      "Local archive SQLite storage is currently plaintext and relies on OS user permissions and disk encryption (FileVault / BitLocker).",
    browserPreviewNotice:
      "Running in standalone browser preview without the Rust desktop backend. Launch via Tauri desktop to use local storage and search.",
    healthReady: "Local Vault Ready · FTS5 Secure-Delete Active",
    healthKeyUnavailable:
      "Identity key unavailable (strong account binding paused; reading & manual paste remain available)",
    searchPlaceholder:
      'Search archived AI conversations (CJK 2-char, code symbols, "exact phrase")…  ⌘K / Ctrl+K',
    searchSubmit: "Search",
    searchClear: "Clear",
    filterAll: "All",
    filterPlatform: "Platform",
    filterRole: "Role",
    roleUser: "User",
    roleAssistant: "Assistant",
    roleSystem: "System",
    roleUnknown: "Unknown",
    filterFavoriteOnly: "Favorites",
    filterUnknownTime: "Unknown Time",
    sortRelevance: "Relevance",
    sortNewest: "Newest",
    sortOldest: "Oldest",
    recentConversations: "Recent Conversations",
    searchStats: (convs, ms, mode) => `${convs} conversations · ${ms} ms · ${mode}`,
    scanModeFts: "FTS5 Index",
    scanModeControlled: "Controlled Scan",
    scanTruncatedNotice:
      "Controlled scan reached its single-pass limit; refine your query to search exhaustively.",
    staleCursorNotice: "Archive changed while paging. Please refresh results.",
    refreshBtn: "Refresh",
    loadMore: "Load More",
    noConversationsYet:
      'Archive is empty. Click "+ Import" to paste content, import a local file, or load the synthetic 3-platform demo.',
    noSearchResults: "No matching conversations found.",
    hitCountLabel: (n) => `${n} hits`,
    inactiveBranchTag: "Inactive Branch",
    demoBadge: "DEMO",
    selectConversationPrompt: "Select a conversation or search hit on the left to inspect its context.",
    inConvFindPlaceholder: "Find in conversation… (⌘F / Ctrl+F)",
    prevMatch: "Prev",
    nextMatch: "Next",
    completenessFull: "Full",
    completenessPartial: "Partial",
    completenessUnknown: "Unknown",
    metaMessages: (n) => `${n} msgs`,
    metaMissingAttachments: (n) => `${n} missing attachments`,
    metaUnknownBlocks: "Unparsed blocks",
    metaOtherBranches: "Other branches exist",
    inactiveBranchBanner:
      "Viewing an inactive sibling branch in read-only mode (the platform's active path is unchanged).",
    returnActiveBranch: "Return to Active Branch",
    loadEarlier: "Load Earlier Messages",
    loadLater: "Load Later Messages",
    copyPlain: "Copy Plain",
    copyMarkdown: "Copy Markdown",
    copyCode: "Copy Code",
    copiedToast: "Copied to clipboard",
    favoriteAdd: "Star",
    favoriteRemove: "Starred",
    timeUnknown: "Time unknown",
    reasoningToggle: "Show collapsed visible reasoning (excluded from default search)",
    missingAttachmentLabel: "Missing attachment reference",
    unknownBlockLabel: "Unparsed content block",
    remoteImageBlocked: (alt, host) =>
      `[Remote image blocked offline${alt ? `: ${alt}` : ""}${host ? ` (${host})` : ""}]`,
    expandChunkBtn: (shown, total) => `Load more text (showing ${shown} / ${total} chars)`,
    externalLinkTitle: "Confirm External Link",
    externalLinkDesc:
      "For offline safety, ChatQuarry never auto-fetches or navigates external URLs. Open this normalized link in your system browser?",
    externalLinkConfirm: "Open in Browser",
    cancelBtn: "Cancel",
    closeBtn: "Close",
    importModalTitle: "Import into Local Archive",
    tabManualPaste: "Manual Paste (Ready)",
    tabLocalFile: "Local File Import",
    tabDemoArchive: "Synthetic Demo",
    scopeLabel: "Target Account Scope",
    newScopePlaceholder: "New scope display name (e.g. Work)",
    createScopeBtn: "Create Scope",
    platformLabel: "Platform",
    pasteModeLabel: "Archive Mode",
    modeFragment: "Fragment (single reply / prompt)",
    modeQa: "Single Q&A Turn (explicit question & answer)",
    modeDocument: "Full Raw Document (do not guess roles)",
    titleOptionalLabel: "Title (optional; defaults to first line)",
    sourceUrlOptionalLabel: "Source URL (optional, http/https only)",
    pasteContentLabel: "Content",
    pasteQuestionLabel: "User Question",
    pasteAnswerLabel: "AI Answer",
    savePasteBtn: "Save to Local Archive",
    manualUsableHint:
      "Works offline for any AI platform right now without guessing missing roles or thread structure.",
    filePathLabel: "Local File Path (drag & drop ZIP / JSON / TXT / MD into window, or enter path)",
    filePathPlaceholder: "e.g. /path/to/export.zip or conversations.json",
    dropHint:
      "Dropping a file onto the window fills the path automatically; files are streamed locally via a short-lived backend handle.",
    txtMdFallbackLabel: "Or pick a local .txt / .md text file directly:",
    previewFileBtn: "Validate & Preview",
    commitImportBtn: "Commit Import",
    previewSummaryTitle: "Import Preview (No Database Writes Yet)",
    previewPlatform: "Detected Platform",
    previewFormat: "Source Kind",
    previewCounts: (convs, msgs) => `${convs} conversations, ${msgs} visible messages`,
    previewStrongTagYes: "Strong account ID detected (verified with external vault HMAC key)",
    previewStrongTagNo: "No strong account ID (archived under selected scope)",
    previewConflictWarn: "Scope conflict or legacy tag upgrade confirmation required.",
    importSuccessTitle: "Import Completed",
    importSuccessDetail: (ic, uc, sc, im) =>
      `Inserted ${ic}, updated ${uc}, skipped ${sc} conversations; inserted ${im} messages.`,
    importFastSkipped: "Identical to previously committed archive; safely fast-skipped (0 new).",
    partialFailureTitle: "Import Stopped After Partial Commit",
    partialFailureBody: (committed, failedIdx, runId, reason) =>
      `Committed first ${committed} conversations; failed at conversation #${failedIdx + 1} (run ID: ${runId}, reason: ${reason}). The failed batch was rolled back cleanly; retrying will not duplicate committed records.`,
    legacyTagTitle: "Legacy Unkeyed Account Tag Requires Explicit Confirmation",
    legacyTagBody:
      "This scope holds a pre-upgrade unkeyed account tag matching the import. ChatQuarry never rebinds silently. Confirm to upgrade it to a keyed HMAC-SHA256 tag and continue.",
    legacyTagConfirmBtn: "Confirm Legacy Tag Upgrade & Import",
    keyUnavailableWarn:
      "The external vault identity key is missing or mismatched; strong account binding is paused.",
    demoSectionDesc:
      "Load three synthetic redacted fixtures (ChatGPT, DeepSeek, Claude) to test cross-platform Chinese search, branches, and highlights. Demo scopes are strictly isolated from personal data and can be removed in one click.",
    demoLoadBtn: "Load 3-Platform Synthetic Demo",
    demoClearBtn: "Clear All Demo Data (Keep Personal Data)",
    demoLoadedNotice: "Loaded synthetic 3-platform demo archive (is_demo=true, strictly isolated).",
    demoClearedNotice: (scopes, convs) =>
      `Removed ${scopes} demo scopes and ${convs} demo conversations (including FTS5 postings). Personal data untouched.`,
    experimentalBadge: "Experimental · Synthetic Only",
    experimentalNotice: EXPERIMENTAL_NOTICE_EN,
    platformManual: "Manual",
    branchCountLabel: (n) => `Branches ×${n}`,
    revisionCountLabel: (n) => `Revisions ×${n}`,
    openSourceUrlBtn: "Open Source Link",
    autoCreateScopeOption: "(Auto-create default scope)",
    autoDetectPlatformOption: "Auto Detect",
    platformExperimentalOption: (name) => `${name} (Experimental)`,
    loadedDemoScopesLabel: (names) => `Loaded demo scopes: ${names}`,
    dropOverlayText: "Drop file to validate and preview import (processed locally only)",
    copyFailedToast: "Clipboard write unavailable; please copy manually",
    indexRebuildNotice:
      "Search index requires rebuild (canonical fallback scan is active so historical records remain searchable).",
    indexRebuildBtn: "Rebuild Index",
    indexRebuiltToast: (docs) => `Search index rebuilt (${docs} indexed docs)`,
    expandEarlierChunkBtn: (shownStart, total) =>
      `Load earlier text (starting at char ${shownStart} / ${total})`,
    expandLaterChunkBtn: (shownEnd, total) =>
      `Load more text (showing up to char ${shownEnd} / ${total})`,
    blockPageStatus: (start1, end, total) =>
      `Showing blocks ${start1}–${end} of ${total} (paginated within the 1 MiB response budget; use previous/next controls to read all blocks; Copy still returns full text)`,
    loadPrevBlocksBtn: "↑ Earlier Blocks",
    loadNextBlocksBtn: "↓ More Blocks",
    sourceFileChangedNotice:
      "The file changed after preview. The previous handle was invalidated with zero writes; please preview again.",
    fileTooLargeError: (maxMiB) =>
      `Text file exceeds the ${maxMiB} MiB single-block limit and was rejected before reading.`,
    unsupportedTextExtError: "Only .txt, .md, or .markdown files are supported by the text picker.",
    backupRestoreBtn: "Backup & Restore",
    exportMdBtn: "Export MD",
    deleteConvBtn: "Delete",
    exportModalTitle: "Export Conversation to Markdown",
    exportFormatLabel: "Export Format",
    exportFormatMarkdown: "Standard Markdown (.md)",
    exportFormatObsidian: "Obsidian Markdown (with safe YAML Frontmatter)",
    exportOutputDirLabel: "Local Output Directory (never overwrites existing files)",
    exportOutputDirPlaceholder: "e.g. /path/to/ChatQuarryExports",
    exportIncludeReasoningLabel: "Include collapsed visible reasoning (omitted by default)",
    exportPlaintextNotice:
      "Note: Exported Markdown is a plaintext file containing ALL persisted blocks directly from SQLite (never truncated by reader pagination) without leaking vault paths or account tags.",
    exportScopeHint:
      "Export escapes raw HTML/scripts, strips unsafe links, neutralizes remote images into static placeholders, and discloses omitted branches, revisions, and missing attachments.",
    exportSubmitBtn: "Export to Directory",
    exportSuccessTitle: "Markdown Export Complete",
    exportSuccessMeta: (msgs, blocks, bytes) =>
      `Exported ${msgs} messages and ${blocks} complete blocks (${bytes} bytes).`,
    exportOmissionsLabel: "Omissions & Completeness",
    exportSanitizationLabel: "Sanitization Notes",
    exportBranchLabel: "Branch Path to Export (read-only; never alters active branch)",
    exportBranchRequiredWarn: (count) =>
      `This conversation has no recorded active path and ${count} mutually exclusive branches. Select one branch path before exporting.`,
    exportBranchPlaceholder: "Select a branch path…",
    exportBranchOptionLabel: (idx, msgs, isActive, preview) =>
      `Branch ${idx}${isActive ? " (active)" : ""} · ${msgs} msgs${preview ? ` · ${preview}` : ""}`,
    restoreCarryOverScopesNote: (scopes, markers) =>
      `Preserving deletion markers will carry over ${scopes} post-backup account scope(s) cleanly so all ${markers} deletion marker(s) remain enforced.`,
    restoreUnpreservableMarkersWarn: (count) =>
      `Warning: ${count} deletion marker(s) conflict with an account scope identity in the backup and cannot be safely preserved. Uncheck preserve markers to explicitly abandon them before restoring.`,
    deleteModalTitle: "Permanently Delete Conversation",
    deleteImpactSummary: (msgs, revs, blocks) =>
      `This will permanently delete the conversation, ${msgs} messages, ${revs} revisions, ${blocks} blocks, and its FTS5 index entries.`,
    deleteBlockReimportLabel:
      "Block re-import from older export packages (stores keyed HMAC tag only, no plaintext IDs)",
    deleteNoReliableIdWarn:
      "This conversation has no reliable native platform ID (e.g. manual paste). Re-import blocking is unavailable, and ChatQuarry will never globally block identical short text.",
    deleteKeyUnavailableWarn:
      "The external vault identity key is unavailable, so keyed deletion markers cannot be created. Uncheck re-import blocking to delete now, or restore the vault key first.",
    deleteScopeLimitNote:
      "Scope boundary: Deletion scrubs the local SQLite database, FTS5 postings (secure-delete), and attempts WAL truncation, but cannot guarantee physical media erasure on SSDs, OS snapshots (Time Machine / VSS), or existing external backups.",
    deleteConfirmCheckLabel: "I understand this is permanent and confirm deleting this conversation",
    deleteConfirmBtn: "Delete Permanently",
    deleteSuccessToast: (blocked) =>
      blocked
        ? "Conversation permanently deleted with re-import blocking"
        : "Conversation permanently deleted (without re-import blocking)",
    deleteWalPendingToast: "Conversation deleted; WAL truncation pending while database is busy",
    backupModalTitle: "Local Backup, Restore & Deletion Markers",
    tabCreateBackup: "Create Backup",
    tabRestoreBackup: "Verify & Restore",
    tabDeletionMarkers: "Deletion Markers",
    plaintextBackupWarning: PLAINTEXT_BACKUP_WARNING_EN,
    backupDestLabel: "Destination Directory or New .zip Path (never overwrites existing files)",
    backupDestPlaceholder: "e.g. /path/to/Backups/chatquarry-backup.zip or a directory",
    backupCreateBtn: "Create Consistent Backup",
    backupSuccessTitle: "Consistent Local Backup Created",
    backupSuccessMeta: (convs, msgs, bytes) =>
      `Verified snapshot contains ${convs} conversations and ${msgs} messages (${bytes} bytes ZIP).`,
    restorePathLabel: "Local Backup .zip File Path to Verify",
    restorePathPlaceholder: "e.g. /path/to/Backups/chatquarry-backup.zip",
    restoreVerifyBtn: "Verify in Isolation & Preview",
    restorePreviewTitle: "Backup Verified (Live Vault Untouched)",
    restoreSnapshotLabel: "Backup Snapshot",
    restoreCurrentLabel: "Current Live Vault",
    restoreCountsLine: (convs, msgs, branches, favs, markers) =>
      `${convs} convs · ${msgs} msgs · ${branches} branches · ${favs} starred · ${markers} markers`,
    restoreResurrectWarn:
      "Warning: Newer deletions or deletion markers exist in the current vault. Restoring an older backup may resurrect previously deleted conversations.",
    restoreCrossVaultKeyWarn:
      "Notice: This backup belongs to a different vault or the external identity key is missing on this machine. Reading, search, and export work offline, while strong account binding and new re-import markers are paused.",
    restoreFtsRebuildNote:
      "The backup search index needs repair and will be rebuilt cleanly in staging before switching.",
    restorePreserveMarkersLabel:
      "Preserve current same-vault deletion markers (recommended to keep other deleted items blocked)",
    restoreAutoBackupNote:
      "An automatic pre-restore backup of your current vault is created before switching, and any swap error rolls back automatically.",
    restoreConfirmCheckLabel:
      "I have reviewed the restore counts and warnings and confirm replacing the active vault",
    restoreCommitBtn: "Restore Verified Backup",
    restoreSuccessTitle: "Backup Restored Successfully",
    restoreSuccessMeta: (convs, msgs, preserved) =>
      `Restored ${convs} conversations and ${msgs} messages; preserved ${preserved} deletion markers.`,
    restorePreBackupLabel: "Automatic pre-restore backup saved at",
    markersDesc:
      "Re-import deletion markers store keyed HMAC-SHA256 digests only (never plaintext conversation IDs). Clearing markers for a scope allows re-importing those conversations from historical exports.",
    markersEmpty: "No active re-import deletion markers in any account scope.",
    markersCountBadge: (n) => `${n} blocked markers`,
    markersClearBtn: "Clear to Allow Re-import",
    markersClearConfirm: (name, count) =>
      `Clear ${count} deletion markers in "${name}"?`,
    markersClearedToast: (n) => `Cleared ${n} deletion markers; historical re-import allowed`,
    loadingLabel: "Working…",
  },
};
