import React, { useEffect, useState } from "react";
import type {
  CommandError,
  DeleteConversationPreview,
  DeleteConversationReport,
} from "../api";
import { desktopApi, isTauriRuntime } from "../api";
import type { Messages } from "../i18n";

interface DeleteModalProps {
  t: Messages;
  convId: string;
  convTitle: string;
  onClose: () => void;
  onDeleted: (report: DeleteConversationReport) => Promise<void>;
}

export const DeleteModal: React.FC<DeleteModalProps> = ({
  t,
  convId,
  convTitle,
  onClose,
  onDeleted,
}) => {
  const tauri = isTauriRuntime();
  const [preview, setPreview] = useState<DeleteConversationPreview | null>(null);
  const [loadingPreview, setLoadingPreview] = useState<boolean>(true);
  const [blockReimport, setBlockReimport] = useState<boolean>(true);
  const [confirmed, setConfirmed] = useState<boolean>(false);
  const [busy, setBusy] = useState<boolean>(false);
  const [error, setError] = useState<CommandError | null>(null);

  useEffect(() => {
    if (!tauri) {
      setLoadingPreview(false);
      return;
    }
    let active = true;
    setLoadingPreview(true);
    setError(null);
    void desktopApi
      .previewDeleteConversation(convId)
      .then((p) => {
        if (!active) return;
        setPreview(p);
        setBlockReimport(p.can_block_reimport);
      })
      .catch((err: unknown) => {
        if (!active) return;
        setError(err as CommandError);
      })
      .finally(() => {
        if (active) setLoadingPreview(false);
      });
    return () => {
      active = false;
    };
  }, [tauri, convId]);

  const handleConfirmDelete = async () => {
    if (!tauri || !confirmed) return;
    setBusy(true);
    setError(null);
    try {
      const rep = await desktopApi.deleteConversation({
        conv_id: convId,
        block_reimport: blockReimport,
        user_confirmed: true,
      });
      await onDeleted(rep);
      onClose();
    } catch (err) {
      setError(err as CommandError);
    } finally {
      setBusy(false);
    }
  };

  const keyBlocksMarker =
    preview !== null &&
    preview.has_reliable_source_id &&
    !preview.identity_key_available;

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={t.deleteModalTitle}
    >
      <div className="modal-card compact">
        <div className="modal-header">
          <h2>{t.deleteModalTitle}</h2>
          <button type="button" className="btn small" onClick={onClose}>
            {t.closeBtn}
          </button>
        </div>

        <div className="modal-body">
          <div className="muted">{preview?.title ?? convTitle}</div>

          {loadingPreview && <div className="muted">{t.loadingLabel}</div>}

          {preview && (
            <>
              <div className="banner error" role="note">
                <span>
                  {t.deleteImpactSummary(
                    preview.message_count,
                    preview.revision_count,
                    preview.block_count
                  )}
                </span>
              </div>

              <label className="check-row">
                <input
                  type="checkbox"
                  checked={blockReimport}
                  disabled={!preview.can_block_reimport}
                  onChange={(e) => setBlockReimport(e.target.checked)}
                />
                <span>{t.deleteBlockReimportLabel}</span>
              </label>

              {!preview.has_reliable_source_id && (
                <div className="banner warn" role="note">
                  <span>{t.deleteNoReliableIdWarn}</span>
                </div>
              )}

              {keyBlocksMarker && (
                <div className="banner warn" role="note">
                  <span>{t.deleteKeyUnavailableWarn}</span>
                </div>
              )}
            </>
          )}

          <div className="banner warn" role="note">
            <span>{t.deleteScopeLimitNote}</span>
          </div>

          <label className="check-row">
            <input
              type="checkbox"
              checked={confirmed}
              onChange={(e) => setConfirmed(e.target.checked)}
            />
            <span>{t.deleteConfirmCheckLabel}</span>
          </label>

          {error && (
            <div className="banner error" role="alert">
              <strong>{error.code}</strong>
              <span>{error.message}</span>
            </div>
          )}

          <div className="modal-actions-end">
            <button type="button" className="btn" onClick={onClose}>
              {t.cancelBtn}
            </button>
            <button
              type="button"
              className="btn danger"
              disabled={busy || loadingPreview || !tauri || !confirmed || !preview}
              onClick={() => void handleConfirmDelete()}
            >
              {busy ? t.loadingLabel : t.deleteConfirmBtn}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
