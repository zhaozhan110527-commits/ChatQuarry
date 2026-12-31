import React, { useEffect, useState } from "react";
import type {
  AccountScopeView,
  CommandError,
  ImportReport,
  ManualPasteMode,
  StagedImportPreview,
} from "../api";
import { desktopApi } from "../api";
import {
  EXPERIMENTAL_MIXED_NOTICE_EN,
  EXPERIMENTAL_MIXED_NOTICE_ZH,
  EXPERIMENTAL_NOTICE_EN,
  EXPERIMENTAL_NOTICE_ZH,
} from "../i18n";
import type { Locale, Messages } from "../i18n";
import {
  MAX_TEXT_FILE_MIB,
  findMatchingScope,
  resolveScopePlatformForAutoCreate,
  stagePickedTextFile,
} from "../utils/importFlow";

interface ImportModalProps {
  t: Messages;
  locale: Locale;
  initialTab: "manual" | "file" | "demo";
  droppedPath: string | null;
  scopes: AccountScopeView[];
  identityKeyAvailable: boolean;
  onClose: () => void;
  onDataChanged: () => Promise<void>;
}

export const ImportModal: React.FC<ImportModalProps> = ({
  t,
  locale,
  initialTab,
  droppedPath,
  scopes,
  identityKeyAvailable,
  onClose,
  onDataChanged,
}) => {
  const [tab, setTab] = useState<"manual" | "file" | "demo">(initialTab);
  const personalScopes = scopes.filter((s) => !s.is_demo);
  const demoScopes = scopes.filter((s) => s.is_demo);

  // Scope creation state
  const [newScopePlatform, setNewScopePlatform] = useState<string>("manual");
  const [newScopeName, setNewScopeName] = useState<string>("");

  // Manual paste state
  const [manualScopeId, setManualScopeId] = useState<string>(personalScopes[0]?.id ?? "");
  const [manualPlatform, setManualPlatform] = useState<string>("manual");
  const [pasteMode, setPasteMode] = useState<ManualPasteMode>("fragment");
  const [pasteTitle, setPasteTitle] = useState<string>("");
  const [pasteUrl, setPasteUrl] = useState<string>("");
  const [pasteText, setPasteText] = useState<string>("");
  const [pasteAnswer, setPasteAnswer] = useState<string>("");

  // Local file import state
  const [fileScopeId, setFileScopeId] = useState<string>(personalScopes[0]?.id ?? "");
  const [filePath, setFilePath] = useState<string>(droppedPath ?? "");
  const [explicitPlatform, setExplicitPlatform] = useState<string>("");
  const [stagedPreview, setStagedPreview] = useState<StagedImportPreview | null>(null);

  // Shared status / error / report state
  const [busy, setBusy] = useState<boolean>(false);
  const [error, setError] = useState<CommandError | null>(null);
  const [report, setReport] = useState<ImportReport | null>(null);
  const [statusNote, setStatusNote] = useState<string | null>(null);

  useEffect(() => {
    if (droppedPath) {
      setTab("file");
      setFilePath(droppedPath);
    }
  }, [droppedPath]);

  useEffect(() => {
    if (!manualScopeId && personalScopes.length > 0) {
      setManualScopeId(personalScopes[0].id);
    }
    if (!fileScopeId && personalScopes.length > 0) {
      setFileScopeId(personalScopes[0].id);
    }
  }, [personalScopes, manualScopeId, fileScopeId]);

  useEffect(() => {
    return () => {
      if (stagedPreview) {
        void desktopApi.discardStagedHandle(stagedPreview.handle_id).catch(() => {});
      }
    };
  }, [stagedPreview]);

  const handleClose = () => {
    if (stagedPreview) {
      void desktopApi.discardStagedHandle(stagedPreview.handle_id).catch(() => {});
      setStagedPreview(null);
    }
    onClose();
  };

  const handleCreateScope = async () => {
    const trimmed = newScopeName.trim();
    if (!trimmed) return;
    setBusy(true);
    setError(null);
    try {
      const created = await desktopApi.createAccountScope(newScopePlatform, trimmed);
      setNewScopeName("");
      await onDataChanged();
      if (tab === "manual") setManualScopeId(created.id);
      if (tab === "file") setFileScopeId(created.id);
    } catch (err) {
      setError(err as CommandError);
    } finally {
      setBusy(false);
    }
  };

  const ensurePersonalScope = async (preferredPlatform: string): Promise<string> => {
    const currentId = tab === "manual" ? manualScopeId : fileScopeId;
    const matched = findMatchingScope(personalScopes, currentId, preferredPlatform);
    if (matched) return matched.id;
    const created = await desktopApi.createAccountScope(
      preferredPlatform,
      preferredPlatform === "manual" ? t.platformManual : `${preferredPlatform} (Default)`
    );
    await onDataChanged();
    return created.id;
  };

  const handleSaveManualPaste = async () => {
    setBusy(true);
    setError(null);
    setReport(null);
    try {
      const scopeId = await ensurePersonalScope(manualPlatform || "manual");
      const res = await desktopApi.ingestManualPaste({
        scope_id: scopeId,
        platform: manualPlatform || "manual",
        mode: pasteMode,
        title: pasteTitle.trim() ? pasteTitle.trim() : null,
        text: pasteText,
        answer_text: pasteMode === "qa" ? pasteAnswer : null,
        source_url: pasteUrl.trim() ? pasteUrl.trim() : null,
        is_demo: false,
      });
      setReport(res);
      setPasteTitle("");
      setPasteText("");
      setPasteAnswer("");
      await onDataChanged();
    } catch (err) {
      setError(err as CommandError);
    } finally {
      setBusy(false);
    }
  };

  // B3-05: Local .txt/.md picker uses the EXACT SAME bounded preview, UTF-8/size check,
  // scope/platform validation, SHA-256 fingerprint, and single-use commit flow as path import.
  const handleSelectLocalTextFile = async (file: File | undefined) => {
    if (!file) return;
    setBusy(true);
    setError(null);
    setReport(null);
    setStagedPreview(null);
    try {
      const scopePlatform = resolveScopePlatformForAutoCreate(explicitPlatform, "manual");
      const scopeId = await ensurePersonalScope(scopePlatform);
      setFileScopeId(scopeId);
      const preview = await stagePickedTextFile(
        file,
        scopeId,
        explicitPlatform || null,
        (req) => desktopApi.previewImportTextBytes(req)
      );
      setStagedPreview(preview);
    } catch (err) {
      setError(err as CommandError);
    } finally {
      setBusy(false);
    }
  };

  const handlePreviewFile = async () => {
    setBusy(true);
    setError(null);
    setReport(null);
    setStagedPreview(null);
    try {
      const scopePlatform = resolveScopePlatformForAutoCreate(explicitPlatform, "chatgpt");
      const scopeId = await ensurePersonalScope(scopePlatform);
      setFileScopeId(scopeId);
      const res = await desktopApi.previewImportFile({
        path: filePath,
        scope_id: scopeId,
        explicit_platform: explicitPlatform || null,
        title_override: null,
        confirm_legacy_tag_upgrade: false,
      });
      setStagedPreview(res);
    } catch (err) {
      setError(err as CommandError);
    } finally {
      setBusy(false);
    }
  };

  const handleCommitFile = async (confirmLegacyUpgrade: boolean) => {
    if (!stagedPreview) return;
    setBusy(true);
    setError(null);
    setReport(null);
    try {
      const res = await desktopApi.commitImportFile({
        handle_id: stagedPreview.handle_id,
        confirm_legacy_tag_upgrade: confirmLegacyUpgrade,
      });
      setReport(res);
      setStagedPreview(null);
      await onDataChanged();
    } catch (err) {
      const ce = err as CommandError;
      setError(ce);
      // B3-02: Invalidate stale preview UI immediately unless awaiting explicit legacy tag upgrade confirmation.
      if (ce.code !== "legacy_account_tag_reconfirmation_required") {
        setStagedPreview(null);
      }
      if (ce.code === "partial_import_failure") {
        await onDataChanged();
      }
    } finally {
      setBusy(false);
    }
  };

  const handleLoadDemo = async () => {
    setBusy(true);
    setError(null);
    setStatusNote(null);
    try {
      await desktopApi.loadDemoArchive();
      setStatusNote(t.demoLoadedNotice);
      await onDataChanged();
    } catch (err) {
      setError(err as CommandError);
    } finally {
      setBusy(false);
    }
  };

  const handleClearDemo = async () => {
    setBusy(true);
    setError(null);
    setStatusNote(null);
    try {
      const cleared = await desktopApi.clearDemoArchive();
      setStatusNote(t.demoClearedNotice(cleared.removed_scopes, cleared.removed_conversations));
      await onDataChanged();
    } catch (err) {
      setError(err as CommandError);
    } finally {
      setBusy(false);
    }
  };

  const renderDisclosure = (
    noticeZh: string,
    noticeEn: string,
    isDemo: boolean,
    evidence?: string,
    realExportVerified?: boolean
  ) => (
    <div className="banner warn" role="status">
      <div className="inline-row">
        <span className="tag warn">{t.experimentalBadge}</span>
        {isDemo && <span className="tag demo">{t.demoBadge} · is_demo=true</span>}
        {evidence !== undefined && <span className="tag">evidence={evidence}</span>}
        {realExportVerified !== undefined && (
          <span className="tag">real_export_verified={String(realExportVerified)}</span>
        )}
      </div>
      <div>{locale === "zh-CN" ? noticeZh : noticeEn}</div>
    </div>
  );

  return (
    <div className="modal-backdrop" role="dialog" aria-modal="true" aria-label={t.importModalTitle}>
      <div className="modal-card">
        <div className="modal-header">
          <h2>{t.importModalTitle}</h2>
          <button type="button" className="btn small" onClick={handleClose}>
            {t.closeBtn}
          </button>
        </div>

        <div className="modal-tabs" role="tablist">
          <button
            type="button"
            role="tab"
            aria-selected={tab === "manual"}
            className={`tab-btn ${tab === "manual" ? "active" : ""}`}
            onClick={() => {
              setTab("manual");
              setError(null);
              setReport(null);
            }}
          >
            {t.tabManualPaste}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "file"}
            className={`tab-btn ${tab === "file" ? "active" : ""}`}
            onClick={() => {
              setTab("file");
              setError(null);
              setReport(null);
            }}
          >
            {t.tabLocalFile}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "demo"}
            className={`tab-btn ${tab === "demo" ? "active" : ""}`}
            onClick={() => {
              setTab("demo");
              setError(null);
              setReport(null);
            }}
          >
            {t.tabDemoArchive}
          </button>
        </div>

        <div className="modal-body">
          {!identityKeyAvailable && (
            <div className="banner warn" role="alert">
              {t.keyUnavailableWarn}
            </div>
          )}

          {/* Structured Error Display: PartialImportFailure, LegacyTagUpgrade, and General Errors */}
          {error && error.code === "partial_import_failure" && (
            <div className="banner error" role="alert">
              <strong>{t.partialFailureTitle}</strong>
              <div>
                {t.partialFailureBody(
                  error.committed_conversations ?? 0,
                  error.failed_at_conversation ?? 0,
                  error.run_id ?? "unknown",
                  error.reason_code ?? error.code
                )}
              </div>
            </div>
          )}

          {error && error.code === "legacy_account_tag_reconfirmation_required" && (
            <div className="banner warn" role="alert">
              <strong>{t.legacyTagTitle}</strong>
              <div>{t.legacyTagBody}</div>
              {stagedPreview && (
                <div>
                  <button
                    type="button"
                    className="btn primary small"
                    disabled={busy}
                    onClick={() => handleCommitFile(true)}
                  >
                    {t.legacyTagConfirmBtn}
                  </button>
                </div>
              )}
            </div>
          )}

          {error && error.code === "source_file_changed" && (
            <div className="banner error" role="alert">
              <strong>{error.code}</strong>
              <div>{t.sourceFileChangedNotice}</div>
            </div>
          )}

          {error &&
            error.code !== "partial_import_failure" &&
            error.code !== "legacy_account_tag_reconfirmation_required" &&
            error.code !== "source_file_changed" && (
              <div className="banner error" role="alert">
                <strong>{error.code}</strong>
                <div>
                  {error.code === "security_limit_exceeded" &&
                  error.message.includes("single block byte limit")
                    ? t.fileTooLargeError(MAX_TEXT_FILE_MIB)
                    : error.code === "unsupported_format" &&
                        error.message.includes(".markdown")
                      ? t.unsupportedTextExtError
                      : error.message}
                </div>
              </div>
            )}

          {statusNote && (
            <div className="banner ok" role="status">
              {statusNote}
            </div>
          )}

          {report && (
            <div className="banner ok" role="status">
              <strong>{t.importSuccessTitle}</strong>
              <div>
                {report.fast_skipped
                  ? t.importFastSkipped
                  : t.importSuccessDetail(
                      report.inserted_conversations,
                      report.updated_conversations,
                      report.skipped_conversations,
                      report.inserted_messages
                    )}
              </div>
              {report.disclosure &&
                renderDisclosure(
                  report.disclosure.notice_zh,
                  report.disclosure.notice_en,
                  report.is_demo,
                  report.disclosure.evidence,
                  report.disclosure.real_export_verified
                )}
            </div>
          )}

          {tab !== "demo" && (
            <div className="field">
              <label>{t.scopeLabel}</label>
              <div className="inline-row">
                <select
                  value={tab === "manual" ? manualScopeId : fileScopeId}
                  onChange={(e) => {
                    if (tab === "manual") {
                      setManualScopeId(e.target.value);
                    } else {
                      setFileScopeId(e.target.value);
                      setStagedPreview(null);
                    }
                  }}
                >
                  {personalScopes.length === 0 && (
                    <option value="">{t.autoCreateScopeOption}</option>
                  )}
                  {personalScopes.map((s) => (
                    <option key={s.id} value={s.id}>
                      [{s.platform}] {s.display_name} ({s.conversation_count})
                    </option>
                  ))}
                </select>

                <select
                  aria-label={t.platformLabel}
                  value={newScopePlatform}
                  onChange={(e) => setNewScopePlatform(e.target.value)}
                >
                  <option value="manual">{t.platformManual}</option>
                  <option value="chatgpt">ChatGPT</option>
                  <option value="deepseek">DeepSeek</option>
                  <option value="claude">Claude</option>
                </select>
                <input
                  type="text"
                  placeholder={t.newScopePlaceholder}
                  value={newScopeName}
                  onChange={(e) => setNewScopeName(e.target.value)}
                />
                <button
                  type="button"
                  className="btn small"
                  disabled={busy || !newScopeName.trim()}
                  onClick={handleCreateScope}
                >
                  {t.createScopeBtn}
                </button>
              </div>
            </div>
          )}

          {tab === "manual" && (
            <>
              <div className="muted">{t.manualUsableHint}</div>
              <div className="inline-row">
                <div className="field flex-1">
                  <label>{t.pasteModeLabel}</label>
                  <select
                    value={pasteMode}
                    onChange={(e) => setPasteMode(e.target.value as ManualPasteMode)}
                  >
                    <option value="fragment">{t.modeFragment}</option>
                    <option value="qa">{t.modeQa}</option>
                    <option value="document">{t.modeDocument}</option>
                  </select>
                </div>
                <div className="field w-160">
                  <label>{t.platformLabel}</label>
                  <input
                    type="text"
                    value={manualPlatform}
                    onChange={(e) => setManualPlatform(e.target.value)}
                  />
                </div>
              </div>

              <div className="field">
                <label>{t.titleOptionalLabel}</label>
                <input
                  type="text"
                  value={pasteTitle}
                  onChange={(e) => setPasteTitle(e.target.value)}
                />
              </div>

              <div className="field">
                <label>{t.sourceUrlOptionalLabel}</label>
                <input
                  type="url"
                  placeholder="https://..."
                  value={pasteUrl}
                  onChange={(e) => setPasteUrl(e.target.value)}
                />
              </div>

              <div className="field">
                <label>{pasteMode === "qa" ? t.pasteQuestionLabel : t.pasteContentLabel}</label>
                <textarea
                  value={pasteText}
                  onChange={(e) => setPasteText(e.target.value)}
                />
              </div>

              {pasteMode === "qa" && (
                <div className="field">
                  <label>{t.pasteAnswerLabel}</label>
                  <textarea
                    value={pasteAnswer}
                    onChange={(e) => setPasteAnswer(e.target.value)}
                  />
                </div>
              )}

              <div>
                <button
                  type="button"
                  className="btn primary"
                  disabled={
                    busy || !pasteText.trim() || (pasteMode === "qa" && !pasteAnswer.trim())
                  }
                  onClick={handleSaveManualPaste}
                >
                  {t.savePasteBtn}
                </button>
              </div>
            </>
          )}

          {tab === "file" && (
            <>
              {/* Source Cards with Explicit Experimental Notice */}
              {renderDisclosure(EXPERIMENTAL_MIXED_NOTICE_ZH, EXPERIMENTAL_MIXED_NOTICE_EN, false)}

              <div className="field">
                <label>{t.filePathLabel}</label>
                <div className="inline-row">
                  <input
                    className="flex-1"
                    type="text"
                    placeholder={t.filePathPlaceholder}
                    value={filePath}
                    onChange={(e) => {
                      setFilePath(e.target.value);
                      setStagedPreview(null);
                    }}
                  />
                  <select
                    aria-label={t.platformLabel}
                    value={explicitPlatform}
                    onChange={(e) => {
                      setExplicitPlatform(e.target.value);
                      setStagedPreview(null);
                    }}
                  >
                    <option value="">{t.autoDetectPlatformOption}</option>
                    <option value="chatgpt">{t.platformExperimentalOption("ChatGPT")}</option>
                    <option value="deepseek">{t.platformExperimentalOption("DeepSeek")}</option>
                    <option value="claude">{t.platformExperimentalOption("Claude")}</option>
                    <option value="manual">TXT / Markdown</option>
                  </select>
                  <button
                    type="button"
                    className="btn primary"
                    disabled={busy || !filePath.trim()}
                    onClick={handlePreviewFile}
                  >
                    {t.previewFileBtn}
                  </button>
                </div>
                <div className="muted">{t.dropHint}</div>
              </div>

              <div className="field">
                <label>{t.txtMdFallbackLabel}</label>
                <input
                  type="file"
                  accept=".txt,.md,.markdown"
                  disabled={busy}
                  onChange={(e) => {
                    const picked = e.target.files?.[0];
                    e.currentTarget.value = "";
                    void handleSelectLocalTextFile(picked);
                  }}
                />
              </div>

              {stagedPreview && (
                <div className="banner ok" role="region" aria-label={t.previewSummaryTitle}>
                  <strong>
                    {t.previewSummaryTitle} · {stagedPreview.file_name}
                  </strong>
                  <div>
                    {t.previewPlatform}: <strong>{stagedPreview.preview.detected_platform}</strong>{" "}
                    · {t.previewFormat}: <code>{stagedPreview.preview.source_kind}</code>
                  </div>
                  <div>
                    {t.previewCounts(
                      stagedPreview.preview.conversation_count,
                      stagedPreview.preview.message_count
                    )}
                  </div>
                  <div className="muted">
                    {stagedPreview.preview.has_strong_account_tag
                      ? t.previewStrongTagYes
                      : t.previewStrongTagNo}
                  </div>
                  {stagedPreview.preview.disclosure &&
                    renderDisclosure(
                      stagedPreview.preview.disclosure.notice_zh,
                      stagedPreview.preview.disclosure.notice_en,
                      stagedPreview.preview.is_demo,
                      stagedPreview.preview.disclosure.evidence,
                      stagedPreview.preview.disclosure.real_export_verified
                    )}
                  {stagedPreview.preview.scope_conflict && (
                    <div className="banner warn">{t.previewConflictWarn}</div>
                  )}
                  <div className="inline-row">
                    <button
                      type="button"
                      className="btn primary"
                      disabled={busy}
                      onClick={() => handleCommitFile(false)}
                    >
                      {t.commitImportBtn}
                    </button>
                    {stagedPreview.preview.warning_codes.includes(
                      "legacy_account_tag_reconfirmation_required"
                    ) && (
                      <button
                        type="button"
                        className="btn"
                        disabled={busy}
                        onClick={() => handleCommitFile(true)}
                      >
                        {t.legacyTagConfirmBtn}
                      </button>
                    )}
                  </div>
                </div>
              )}
            </>
          )}

          {tab === "demo" && (
            <>
              {renderDisclosure(EXPERIMENTAL_NOTICE_ZH, EXPERIMENTAL_NOTICE_EN, true)}
              <p className="m-0">{t.demoSectionDesc}</p>
              <div className="inline-row">
                <button
                  type="button"
                  className="btn primary"
                  disabled={busy || demoScopes.length > 0}
                  onClick={handleLoadDemo}
                >
                  {t.demoLoadBtn}
                </button>
                <button
                  type="button"
                  className="btn danger"
                  disabled={busy || demoScopes.length === 0}
                  onClick={handleClearDemo}
                >
                  {t.demoClearBtn}
                </button>
              </div>
              {demoScopes.length > 0 && (
                <div className="muted">
                  {t.loadedDemoScopesLabel(demoScopes.map((s) => s.display_name).join(" · "))}
                </div>
              )}
            </>
          )}
        </div>
      </div>
    </div>
  );
};
