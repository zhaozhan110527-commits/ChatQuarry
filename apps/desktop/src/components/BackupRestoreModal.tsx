import React, { useCallback, useEffect, useState } from "react";
import type {
  BackupReport,
  CommandError,
  RestoreReport,
  ScopeDeletionMarkerSummary,
  StagedRestorePreview,
} from "../api";
import { desktopApi, isTauriRuntime } from "../api";
import type { Locale, Messages } from "../i18n";

interface BackupRestoreModalProps {
  t: Messages;
  locale: Locale;
  onClose: () => void;
  onVaultRestored: () => Promise<void>;
  onToast: (msg: string) => void;
}

type ModalTab = "backup" | "restore" | "markers";

export const BackupRestoreModal: React.FC<BackupRestoreModalProps> = ({
  t,
  locale,
  onClose,
  onVaultRestored,
  onToast,
}) => {
  const tauri = isTauriRuntime();
  const [tab, setTab] = useState<ModalTab>("backup");

  // Backup state
  const [backupDest, setBackupDest] = useState<string>("");
  const [backupBusy, setBackupBusy] = useState<boolean>(false);
  const [backupError, setBackupError] = useState<CommandError | null>(null);
  const [backupReport, setBackupReport] = useState<BackupReport | null>(null);

  // Restore state
  const [restorePath, setRestorePath] = useState<string>("");
  const [restoreBusy, setRestoreBusy] = useState<boolean>(false);
  const [restoreError, setRestoreError] = useState<CommandError | null>(null);
  const [stagedRestore, setStagedRestore] = useState<StagedRestorePreview | null>(null);
  const [preserveMarkers, setPreserveMarkers] = useState<boolean>(true);
  const [restoreConfirmed, setRestoreConfirmed] = useState<boolean>(false);
  const [restoreReport, setRestoreReport] = useState<RestoreReport | null>(null);

  // Deletion markers state
  const [markers, setMarkers] = useState<ScopeDeletionMarkerSummary[]>([]);
  const [markersLoading, setMarkersLoading] = useState<boolean>(false);
  const [markersError, setMarkersError] = useState<CommandError | null>(null);
  const [pendingClearScopeId, setPendingClearScopeId] = useState<string | null>(null);

  const discardRestoreIfAny = useCallback(async (handleId: string | null) => {
    if (!handleId || !tauri) return;
    try {
      await desktopApi.discardRestoreHandle(handleId);
    } catch {
      // Best-effort cleanup of expired/staged handle
    }
  }, [tauri]);

  const loadMarkers = useCallback(async () => {
    if (!tauri) return;
    setMarkersLoading(true);
    setMarkersError(null);
    try {
      const list = await desktopApi.listDeletionMarkerSummary();
      setMarkers(list);
    } catch (err) {
      setMarkersError(err as CommandError);
    } finally {
      setMarkersLoading(false);
    }
  }, [tauri]);

  useEffect(() => {
    if (tab === "markers") {
      void loadMarkers();
    }
  }, [tab, loadMarkers]);

  const handleClose = () => {
    void discardRestoreIfAny(stagedRestore?.handle_id ?? null);
    onClose();
  };

  const handleCreateBackup = async () => {
    if (!tauri) return;
    setBackupBusy(true);
    setBackupError(null);
    setBackupReport(null);
    try {
      const rep = await desktopApi.createBackup(backupDest.trim());
      setBackupReport(rep);
    } catch (err) {
      setBackupError(err as CommandError);
    } finally {
      setBackupBusy(false);
    }
  };

  const handlePreviewRestore = async () => {
    if (!tauri) return;
    setRestoreBusy(true);
    setRestoreError(null);
    setRestoreReport(null);
    setRestoreConfirmed(false);
    await discardRestoreIfAny(stagedRestore?.handle_id ?? null);
    setStagedRestore(null);
    try {
      const staged = await desktopApi.previewRestoreBackup(restorePath.trim());
      setStagedRestore(staged);
      setPreserveMarkers(true);
    } catch (err) {
      setRestoreError(err as CommandError);
    } finally {
      setRestoreBusy(false);
    }
  };

  const handleCommitRestore = async () => {
    if (!tauri || !stagedRestore || !restoreConfirmed) return;
    setRestoreBusy(true);
    setRestoreError(null);
    try {
      const rep = await desktopApi.commitRestoreBackup({
        handle_id: stagedRestore.handle_id,
        preserve_current_deletion_markers: preserveMarkers,
        user_confirmed: true,
      });
      setStagedRestore(null);
      setRestoreConfirmed(false);
      setRestoreReport(rep);
      await onVaultRestored();
    } catch (err) {
      const ce = err as CommandError;
      setRestoreError(ce);
      if (ce.code === "source_file_changed" || ce.code === "handle_expired") {
        setStagedRestore(null);
        setRestoreConfirmed(false);
      }
    } finally {
      setRestoreBusy(false);
    }
  };

  const handleClearMarkers = async (scopeId: string) => {
    if (!tauri) return;
    setMarkersError(null);
    try {
      const removed = await desktopApi.clearDeletionMarkers(scopeId, true);
      setPendingClearScopeId(null);
      onToast(t.markersClearedToast(removed));
      await loadMarkers();
    } catch (err) {
      setMarkersError(err as CommandError);
    }
  };

  const activeMarkerScopes = markers.filter((m) => m.marker_count > 0);

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={t.backupModalTitle}
    >
      <div className="modal-card">
        <div className="modal-header">
          <h2>{t.backupModalTitle}</h2>
          <button type="button" className="btn small" onClick={handleClose}>
            {t.closeBtn}
          </button>
        </div>

        <div className="modal-tabs" role="tablist">
          <button
            type="button"
            role="tab"
            aria-selected={tab === "backup"}
            className={`tab-btn ${tab === "backup" ? "active" : ""}`}
            onClick={() => setTab("backup")}
          >
            {t.tabCreateBackup}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "restore"}
            className={`tab-btn ${tab === "restore" ? "active" : ""}`}
            onClick={() => setTab("restore")}
          >
            {t.tabRestoreBackup}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "markers"}
            className={`tab-btn ${tab === "markers" ? "active" : ""}`}
            onClick={() => setTab("markers")}
          >
            {t.tabDeletionMarkers}
          </button>
        </div>

        <div className="modal-body">
          {tab === "backup" && (
            <>
              <div className="banner warn" role="note">
                <strong>{t.plaintextBackupWarning}</strong>
                <span>{t.plaintextNotice}</span>
              </div>

              <div className="field">
                <label htmlFor="cq-backup-dest">{t.backupDestLabel}</label>
                <input
                  id="cq-backup-dest"
                  type="text"
                  placeholder={t.backupDestPlaceholder}
                  value={backupDest}
                  onChange={(e) => setBackupDest(e.target.value)}
                />
              </div>

              {backupError && (
                <div className="banner error" role="alert">
                  <strong>{backupError.code}</strong>
                  <span>{backupError.message}</span>
                </div>
              )}

              {backupReport && (
                <div className="banner ok" role="status">
                  <strong>{t.backupSuccessTitle}</strong>
                  <span>
                    {t.backupSuccessMeta(
                      backupReport.manifest.counts.conversations,
                      backupReport.manifest.counts.messages,
                      backupReport.package_size_bytes
                    )}
                  </span>
                  <div className="url-preview-box">{backupReport.backup_path}</div>
                  <span className="muted">SHA-256: {backupReport.package_sha256}</span>
                </div>
              )}

              <div className="modal-actions-end">
                <button
                  type="button"
                  className="btn primary"
                  disabled={backupBusy || !tauri || !backupDest.trim()}
                  onClick={() => void handleCreateBackup()}
                >
                  {backupBusy ? t.loadingLabel : t.backupCreateBtn}
                </button>
              </div>
            </>
          )}

          {tab === "restore" && (
            <>
              <div className="banner warn" role="note">
                <strong>{t.plaintextBackupWarning}</strong>
                <span>{t.restoreAutoBackupNote}</span>
              </div>

              <div className="field">
                <label htmlFor="cq-restore-path">{t.restorePathLabel}</label>
                <div className="inline-row">
                  <input
                    id="cq-restore-path"
                    type="text"
                    className="flex-1"
                    placeholder={t.restorePathPlaceholder}
                    value={restorePath}
                    onChange={(e) => {
                      setRestorePath(e.target.value);
                      if (stagedRestore) {
                        void discardRestoreIfAny(stagedRestore.handle_id);
                        setStagedRestore(null);
                        setRestoreConfirmed(false);
                      }
                    }}
                  />
                  <button
                    type="button"
                    className="btn"
                    disabled={restoreBusy || !tauri || !restorePath.trim()}
                    onClick={() => void handlePreviewRestore()}
                  >
                    {restoreBusy ? t.loadingLabel : t.restoreVerifyBtn}
                  </button>
                </div>
              </div>

              {restoreError && (
                <div className="banner error" role="alert">
                  <strong>{restoreError.code}</strong>
                  <span>
                    {restoreError.code === "source_file_changed"
                      ? t.sourceFileChangedNotice
                      : restoreError.message}
                  </span>
                </div>
              )}

              {stagedRestore && (
                <>
                  <div className="banner ok" role="status">
                    <strong>{t.restorePreviewTitle}</strong>
                    <span>
                      {stagedRestore.file_name} · Schema v
                      {stagedRestore.preview.manifest.schema_version}
                    </span>
                  </div>

                  <div className="summary-grid">
                    <div className="summary-cell">
                      <strong>{t.restoreSnapshotLabel}</strong>
                      <span>
                        {t.restoreCountsLine(
                          stagedRestore.preview.manifest.counts.conversations,
                          stagedRestore.preview.manifest.counts.messages,
                          stagedRestore.preview.manifest.counts.branches,
                          stagedRestore.preview.manifest.counts.favorites,
                          stagedRestore.preview.manifest.counts.deletion_markers
                        )}
                      </span>
                    </div>
                    <div className="summary-cell">
                      <strong>{t.restoreCurrentLabel}</strong>
                      <span>
                        {t.restoreCountsLine(
                          stagedRestore.preview.current_counts.conversations,
                          stagedRestore.preview.current_counts.messages,
                          stagedRestore.preview.current_counts.branches,
                          stagedRestore.preview.current_counts.favorites,
                          stagedRestore.preview.current_counts.deletion_markers
                        )}
                      </span>
                    </div>
                  </div>

                  <div className="banner warn" role="note">
                    <span>
                      {locale === "zh-CN"
                        ? stagedRestore.preview.plaintext_backup_warning_zh
                        : stagedRestore.preview.plaintext_backup_warning_en}
                    </span>
                  </div>

                  {stagedRestore.preview.may_resurrect_deleted_conversations && (
                    <div className="banner error" role="alert">
                      <span>{t.restoreResurrectWarn}</span>
                    </div>
                  )}

                  {stagedRestore.preview.identity_key_warning && (
                    <div className="banner warn" role="note">
                      <span>{t.restoreCrossVaultKeyWarn}</span>
                    </div>
                  )}

                  {stagedRestore.preview.fts_rebuild_will_run && (
                    <div className="banner warn" role="note">
                      <span>{t.restoreFtsRebuildNote}</span>
                    </div>
                  )}

                  {stagedRestore.preview.same_vault_id &&
                    stagedRestore.preview.preserved_scopes_to_carry_over > 0 && (
                      <div className="banner warn" role="note">
                        <span>
                          {t.restoreCarryOverScopesNote(
                            stagedRestore.preview.preserved_scopes_to_carry_over,
                            stagedRestore.preview.current_deletion_markers_count
                          )}
                        </span>
                      </div>
                    )}

                  {stagedRestore.preview.same_vault_id &&
                    stagedRestore.preview.unpreservable_deletion_markers_count > 0 && (
                      <div className="banner error" role="alert">
                        <span>
                          {t.restoreUnpreservableMarkersWarn(
                            stagedRestore.preview.unpreservable_deletion_markers_count
                          )}
                        </span>
                      </div>
                    )}

                  {stagedRestore.preview.same_vault_id &&
                    stagedRestore.preview.current_deletion_markers_count > 0 && (
                      <label className="check-row">
                        <input
                          type="checkbox"
                          checked={preserveMarkers}
                          onChange={(e) => setPreserveMarkers(e.target.checked)}
                        />
                        <span>{t.restorePreserveMarkersLabel}</span>
                      </label>
                    )}

                  <label className="check-row">
                    <input
                      type="checkbox"
                      checked={restoreConfirmed}
                      onChange={(e) => setRestoreConfirmed(e.target.checked)}
                    />
                    <span>{t.restoreConfirmCheckLabel}</span>
                  </label>

                  <div className="modal-actions-end">
                    <button
                      type="button"
                      className="btn danger"
                      disabled={
                        restoreBusy ||
                        !restoreConfirmed ||
                        (preserveMarkers &&
                          stagedRestore.preview.unpreservable_deletion_markers_count > 0)
                      }
                      onClick={() => void handleCommitRestore()}
                    >
                      {restoreBusy ? t.loadingLabel : t.restoreCommitBtn}
                    </button>
                  </div>
                </>
              )}

              {restoreReport && (
                <div className="banner ok" role="status">
                  <strong>{t.restoreSuccessTitle}</strong>
                  <span>
                    {t.restoreSuccessMeta(
                      restoreReport.counts.conversations,
                      restoreReport.counts.messages,
                      restoreReport.preserved_deletion_markers
                    )}
                  </span>
                  <span className="muted">{t.restorePreBackupLabel}:</span>
                  <div className="url-preview-box">
                    {restoreReport.pre_restore_backup_path}
                  </div>
                </div>
              )}
            </>
          )}

          {tab === "markers" && (
            <>
              <p className="m-0 muted">{t.markersDesc}</p>

              {markersLoading && <div className="muted">{t.loadingLabel}</div>}

              {markersError && (
                <div className="banner error" role="alert">
                  <strong>{markersError.code}</strong>
                  <span>{markersError.message}</span>
                </div>
              )}

              {!markersLoading && activeMarkerScopes.length === 0 && (
                <div className="banner ok" role="status">
                  <span>{t.markersEmpty}</span>
                </div>
              )}

              {activeMarkerScopes.map((item) => (
                <div key={item.scope_id} className="marker-row">
                  <div className="inline-row">
                    <strong>{item.display_name}</strong>
                    <span className="tag">{item.platform}</span>
                    <span className="tag warn">
                      {t.markersCountBadge(item.marker_count)}
                    </span>
                  </div>
                  {pendingClearScopeId === item.scope_id ? (
                    <div className="inline-row">
                      <span className="muted">
                        {t.markersClearConfirm(item.display_name, item.marker_count)}
                      </span>
                      <button
                        type="button"
                        className="btn small"
                        onClick={() => setPendingClearScopeId(null)}
                      >
                        {t.cancelBtn}
                      </button>
                      <button
                        type="button"
                        className="btn danger small"
                        onClick={() => void handleClearMarkers(item.scope_id)}
                      >
                        {t.markersClearBtn}
                      </button>
                    </div>
                  ) : (
                    <button
                      type="button"
                      className="btn small"
                      onClick={() => setPendingClearScopeId(item.scope_id)}
                    >
                      {t.markersClearBtn}
                    </button>
                  )}
                </div>
              ))}
            </>
          )}
        </div>
      </div>
    </div>
  );
};
