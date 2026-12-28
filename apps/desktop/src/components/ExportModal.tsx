import React, { useEffect, useState } from "react";
import type {
  CommandError,
  ExportBranchOptions,
  ExportFormat,
  ExportReport,
} from "../api";
import { desktopApi, isTauriRuntime } from "../api";
import type { Messages } from "../i18n";

interface ExportModalProps {
  t: Messages;
  convId: string;
  convTitle: string;
  onClose: () => void;
}

export const ExportModal: React.FC<ExportModalProps> = ({
  t,
  convId,
  convTitle,
  onClose,
}) => {
  const tauri = isTauriRuntime();
  const [format, setFormat] = useState<ExportFormat>("markdown");
  const [outputDir, setOutputDir] = useState<string>("");
  const [includeReasoning, setIncludeReasoning] = useState<boolean>(false);
  const [branchOptions, setBranchOptions] = useState<ExportBranchOptions | null>(null);
  const [selectedLeafId, setSelectedLeafId] = useState<string>("");
  const [busy, setBusy] = useState<boolean>(false);
  const [error, setError] = useState<CommandError | null>(null);
  const [report, setReport] = useState<ExportReport | null>(null);

  useEffect(() => {
    if (!tauri) return;
    let active = true;
    void desktopApi
      .listExportBranchOptions(convId)
      .then((opts) => {
        if (!active) return;
        setBranchOptions(opts);
        if (opts.active_node) {
          setSelectedLeafId(opts.active_node);
        } else if (opts.candidates.length === 1) {
          setSelectedLeafId(opts.candidates[0].leaf_msg_id);
        } else {
          setSelectedLeafId("");
        }
      })
      .catch((err: unknown) => {
        if (!active) return;
        setError(err as CommandError);
      });
    return () => {
      active = false;
    };
  }, [tauri, convId]);

  const needsBranchPick =
    branchOptions !== null &&
    branchOptions.requires_branch_selection &&
    selectedLeafId.trim().length === 0;

  const handleExport = async () => {
    if (!tauri || needsBranchPick) return;
    setBusy(true);
    setError(null);
    setReport(null);
    try {
      const rep = await desktopApi.exportConversationMarkdown({
        conv_id: convId,
        format,
        output_dir: outputDir.trim(),
        include_reasoning: includeReasoning,
        branch_leaf_msg_id: selectedLeafId.trim() ? selectedLeafId.trim() : null,
      });
      setReport(rep);
    } catch (err) {
      setError(err as CommandError);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={t.exportModalTitle}
    >
      <div className="modal-card compact">
        <div className="modal-header">
          <h2>{t.exportModalTitle}</h2>
          <button type="button" className="btn small" onClick={onClose}>
            {t.closeBtn}
          </button>
        </div>

        <div className="modal-body">
          <div className="muted">{convTitle}</div>

          <div className="banner warn" role="note">
            <span>{t.exportPlaintextNotice}</span>
            <span>{t.exportScopeHint}</span>
          </div>

          {branchOptions && branchOptions.requires_branch_selection && (
            <div className="banner error" role="alert">
              <span>{t.exportBranchRequiredWarn(branchOptions.candidates.length)}</span>
            </div>
          )}

          {branchOptions && branchOptions.candidates.length > 1 && (
            <div className="field">
              <label htmlFor="cq-export-branch">{t.exportBranchLabel}</label>
              <select
                id="cq-export-branch"
                value={selectedLeafId}
                onChange={(e) => setSelectedLeafId(e.target.value)}
              >
                {branchOptions.requires_branch_selection && (
                  <option value="">{t.exportBranchPlaceholder}</option>
                )}
                {branchOptions.candidates.map((cand, idx) => (
                  <option key={cand.leaf_msg_id} value={cand.leaf_msg_id}>
                    {t.exportBranchOptionLabel(
                      idx + 1,
                      cand.message_count,
                      cand.is_active,
                      cand.preview_text
                    )}
                  </option>
                ))}
              </select>
            </div>
          )}

          <div className="field">
            <label htmlFor="cq-export-format">{t.exportFormatLabel}</label>
            <select
              id="cq-export-format"
              value={format}
              onChange={(e) => setFormat(e.target.value as ExportFormat)}
            >
              <option value="markdown">{t.exportFormatMarkdown}</option>
              <option value="obsidian_markdown">{t.exportFormatObsidian}</option>
            </select>
          </div>

          <div className="field">
            <label htmlFor="cq-export-dir">{t.exportOutputDirLabel}</label>
            <input
              id="cq-export-dir"
              type="text"
              placeholder={t.exportOutputDirPlaceholder}
              value={outputDir}
              onChange={(e) => setOutputDir(e.target.value)}
            />
          </div>

          <label className="check-row">
            <input
              type="checkbox"
              checked={includeReasoning}
              onChange={(e) => setIncludeReasoning(e.target.checked)}
            />
            <span>{t.exportIncludeReasoningLabel}</span>
          </label>

          {error && (
            <div className="banner error" role="alert">
              <strong>{error.code}</strong>
              <span>{error.message}</span>
            </div>
          )}

          {report && (
            <div className="banner ok" role="status">
              <strong>{t.exportSuccessTitle}</strong>
              <span>
                {t.exportSuccessMeta(
                  report.message_count,
                  report.block_count,
                  report.bytes_written
                )}
              </span>
              <div className="url-preview-box">{report.output_path}</div>
              {report.omissions.length > 0 && (
                <span>
                  {t.exportOmissionsLabel}: {report.omissions.join(", ")}
                </span>
              )}
              {report.sanitization_notes.length > 0 && (
                <span>
                  {t.exportSanitizationLabel}: {report.sanitization_notes.join(", ")}
                </span>
              )}
            </div>
          )}

          <div className="modal-actions-end">
            <button type="button" className="btn" onClick={onClose}>
              {t.cancelBtn}
            </button>
            <button
              type="button"
              className="btn primary"
              disabled={busy || !tauri || !outputDir.trim() || needsBranchPick}
              onClick={() => void handleExport()}
            >
              {busy ? t.loadingLabel : t.exportSubmitBtn}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
