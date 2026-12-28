import { useCallback, useEffect, useRef, useState } from "react";
import type {
  AccountScopeView,
  BlockChunkResponse,
  BlockPageDirection,
  CommandError,
  ConversationSummary,
  DeleteConversationReport,
  MessageWindowResponse,
  SearchHit,
  SearchResponse,
  SearchSort,
  VaultHealth,
} from "./api";
import { desktopApi, isTauriRuntime } from "./api";
import { BackupRestoreModal } from "./components/BackupRestoreModal";
import { DeleteModal } from "./components/DeleteModal";
import { ExportModal } from "./components/ExportModal";
import { ImportModal } from "./components/ImportModal";
import { ReaderPane } from "./components/ReaderPane";
import { SearchSidebar } from "./components/SearchSidebar";
import { MESSAGES } from "./i18n";
import type { Locale } from "./i18n";
import { isSafeExternalHttpUrl } from "./utils/highlights";

export default function App() {
  const [locale, setLocale] = useState<Locale>("zh-CN");
  const t = MESSAGES[locale];
  const tauri = isTauriRuntime();

  const [health, setHealth] = useState<VaultHealth | null>(null);
  const [initError, setInitError] = useState<CommandError | null>(null);
  const [scopes, setScopes] = useState<AccountScopeView[]>([]);

  // Search & list controls
  const [queryText, setQueryText] = useState<string>("");
  const [selectedPlatform, setSelectedPlatform] = useState<string>("");
  const [selectedRole, setSelectedRole] = useState<string>("");
  const [favoritesOnly, setFavoritesOnly] = useState<boolean>(false);
  const [unknownTimeOnly, setUnknownTimeOnly] = useState<boolean>(false);
  const [sort, setSort] = useState<SearchSort>("relevance");
  const [searching, setSearching] = useState<boolean>(false);
  const [searchResponse, setSearchResponse] = useState<SearchResponse | null>(null);
  const [staleCursor, setStaleCursor] = useState<boolean>(false);
  const [recentConversations, setRecentConversations] = useState<ConversationSummary[]>([]);

  // Reader controls
  const [selectedConvId, setSelectedConvId] = useState<string | null>(null);
  const [windowData, setWindowData] = useState<MessageWindowResponse | null>(null);
  const [loadingWindow, setLoadingWindow] = useState<boolean>(false);
  const [inConvQuery, setInConvQuery] = useState<string>("");
  const [submittedInConvQuery, setSubmittedInConvQuery] = useState<string>("");
  const [inConvMatchIdx, setInConvMatchIdx] = useState<number>(0);

  // Modals & UX feedback
  const [importOpen, setImportOpen] = useState<boolean>(false);
  const [importInitialTab, setImportInitialTab] = useState<"manual" | "file" | "demo">("manual");
  const [exportOpen, setExportOpen] = useState<boolean>(false);
  const [deleteOpen, setDeleteOpen] = useState<boolean>(false);
  const [backupOpen, setBackupOpen] = useState<boolean>(false);
  const [droppedPath, setDroppedPath] = useState<string | null>(null);
  const [draggingOver, setDraggingOver] = useState<boolean>(false);
  const [pendingExternalUrl, setPendingExternalUrl] = useState<string | null>(null);
  const [toast, setToast] = useState<string | null>(null);

  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const inConvFindRef = useRef<HTMLInputElement | null>(null);
  const toastTimerRef = useRef<number | null>(null);

  const showToast = useCallback((msg: string) => {
    setToast(msg);
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = window.setTimeout(() => {
      setToast(null);
      toastTimerRef.current = null;
    }, 2400);
  }, []);

  const refreshMetadataAndList = useCallback(async () => {
    if (!tauri) return;
    try {
      const [h, sc, list] = await Promise.all([
        desktopApi.getVaultHealth(),
        desktopApi.listAccountScopes(),
        desktopApi.listConversations({
          platforms: selectedPlatform ? [selectedPlatform] : [],
          scope_ids: [],
          favorites_only: favoritesOnly,
          include_archived: false,
          limit: 100,
          offset: 0,
        }),
      ]);
      setHealth(h);
      setScopes(sc);
      setRecentConversations(list.conversations);
      setInitError(null);
    } catch (err) {
      setInitError(err as CommandError);
    }
  }, [tauri, selectedPlatform, favoritesOnly]);

  const executeSearch = useCallback(
    async (cursor: string | null, append: boolean) => {
      if (!tauri) return;
      const trimmed = queryText.trim();
      if (!trimmed) {
        setSearchResponse(null);
        setStaleCursor(false);
        return;
      }
      setSearching(true);
      setStaleCursor(false);
      try {
        const res = await desktopApi.searchArchive({
          query: trimmed,
          platforms: selectedPlatform ? [selectedPlatform] : [],
          scope_ids: [],
          roles: selectedRole ? [selectedRole] : [],
          favorites_only: favoritesOnly,
          include_archived: false,
          time_from_ms: null,
          time_to_ms: null,
          unknown_time_only: unknownTimeOnly,
          sort,
          limit: 30,
          cursor,
        });
        setSearchResponse((prev) =>
          append && prev
            ? {
                ...res,
                hits: [...prev.hits, ...res.hits],
              }
            : res
        );
      } catch (err) {
        const ce = err as CommandError;
        if (ce.code === "stale_search_cursor") {
          setStaleCursor(true);
        } else {
          showToast(`${ce.code}: ${ce.message}`);
        }
      } finally {
        setSearching(false);
      }
    },
    [
      tauri,
      queryText,
      selectedPlatform,
      selectedRole,
      favoritesOnly,
      unknownTimeOnly,
      sort,
      showToast,
    ]
  );

  const loadConversationWindow = useCallback(
    async (
      convId: string,
      anchorMsgId: string | null,
      highlightQuery: string | null,
      autoCenterFirstMatch = false
    ) => {
      if (!tauri) return;
      setSelectedConvId(convId);
      setLoadingWindow(true);
      const trimmedHl = highlightQuery && highlightQuery.trim() ? highlightQuery.trim() : null;
      try {
        let res = await desktopApi.getMessagesWindow({
          conv_id: convId,
          anchor_msg_id: anchorMsgId,
          before: 25,
          after: 25,
          highlight_query: trimmedHl,
        });
        if (
          autoCenterFirstMatch &&
          anchorMsgId === null &&
          res.in_conv_matched_msg_ids.length > 0
        ) {
          const firstMatch = res.in_conv_matched_msg_ids[0];
          const inWindow = res.messages.some((m) => m.id === firstMatch);
          if (!inWindow) {
            res = await desktopApi.getMessagesWindow({
              conv_id: convId,
              anchor_msg_id: firstMatch,
              before: 25,
              after: 25,
              highlight_query: trimmedHl,
            });
          }
        }
        setWindowData(res);
        setSubmittedInConvQuery(trimmedHl ?? "");
        const activeAnchor = anchorMsgId ?? (autoCenterFirstMatch ? res.in_conv_matched_msg_ids[0] ?? null : null);
        if (activeAnchor && res.in_conv_matched_msg_ids.length > 0) {
          const idx = res.in_conv_matched_msg_ids.indexOf(activeAnchor);
          setInConvMatchIdx(idx >= 0 ? idx : 0);
        } else {
          setInConvMatchIdx(0);
        }
      } catch (err) {
        const ce = err as CommandError;
        showToast(`${ce.code}: ${ce.message}`);
      } finally {
        setLoadingWindow(false);
      }
    },
    [tauri, showToast]
  );

  // Initial load & refresh on list-level filters
  useEffect(() => {
    void refreshMetadataAndList();
  }, [refreshMetadataAndList]);

  // Re-run active search when filter pills / sort change
  useEffect(() => {
    if (queryText.trim() && searchResponse !== null) {
      void executeSearch(null, false);
    }
    // Intentionally triggered only on filter/sort changes, not every keystroke
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedPlatform, selectedRole, favoritesOnly, unknownTimeOnly, sort]);

  // Global keyboard shortcuts: Cmd/Ctrl+K, Cmd/Ctrl+F, Cmd/Ctrl+O, Cmd/Ctrl+Shift+E, Esc
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (pendingExternalUrl) {
          e.preventDefault();
          setPendingExternalUrl(null);
        } else if (deleteOpen) {
          e.preventDefault();
          setDeleteOpen(false);
        } else if (exportOpen) {
          e.preventDefault();
          setExportOpen(false);
        } else if (backupOpen) {
          e.preventDefault();
          setBackupOpen(false);
        } else if (importOpen) {
          e.preventDefault();
          setImportOpen(false);
        }
        return;
      }

      const mod = e.metaKey || e.ctrlKey;
      if (!mod) return;

      const lower = e.key.toLowerCase();
      if (lower === "k") {
        e.preventDefault();
        searchInputRef.current?.focus();
        searchInputRef.current?.select();
      } else if (lower === "f" && selectedConvId) {
        e.preventDefault();
        inConvFindRef.current?.focus();
        inConvFindRef.current?.select();
      } else if (lower === "o") {
        e.preventDefault();
        setImportInitialTab("file");
        setImportOpen(true);
      } else if (lower === "e" && e.shiftKey && windowData) {
        e.preventDefault();
        setExportOpen(true);
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [pendingExternalUrl, importOpen, exportOpen, deleteOpen, backupOpen, selectedConvId, windowData]);

  // Tauri 2 native file drag-and-drop listener (strictly guarded to desktop runtime)
  useEffect(() => {
    if (!tauri) return;
    let active = true;
    let unlisten: (() => void) | null = null;

    void import("@tauri-apps/api/webview")
      .then(({ getCurrentWebview }) =>
        getCurrentWebview().onDragDropEvent((event) => {
          if (!active) return;
          if (event.payload.type === "enter" || event.payload.type === "over") {
            setDraggingOver(true);
          } else if (event.payload.type === "leave") {
            setDraggingOver(false);
          } else if (event.payload.type === "drop") {
            setDraggingOver(false);
            const firstPath = event.payload.paths[0];
            if (firstPath) {
              setDroppedPath(firstPath);
              setImportInitialTab("file");
              setImportOpen(true);
            }
          }
        })
      )
      .then((fn) => {
        if (active) {
          unlisten = fn;
        } else {
          fn();
        }
      })
      .catch(() => {
        // Ignore when drag-drop API is unavailable
      });

    return () => {
      active = false;
      if (unlisten) unlisten();
    };
  }, [tauri]);

  const handleDataChanged = useCallback(async () => {
    await refreshMetadataAndList();
    if (queryText.trim()) {
      await executeSearch(null, false);
    }
    if (selectedConvId) {
      try {
        const res = await desktopApi.getMessagesWindow({
          conv_id: selectedConvId,
          anchor_msg_id: null,
          before: 25,
          after: 25,
          highlight_query: inConvQuery.trim() || null,
        });
        setWindowData(res);
      } catch {
        // Conversation may have been removed (e.g., Clear Demo)
        setSelectedConvId(null);
        setWindowData(null);
      }
    }
  }, [refreshMetadataAndList, queryText, executeSearch, selectedConvId, inConvQuery]);

  const handleSelectHit = useCallback(
    (hit: SearchHit) => {
      const q = queryText.trim();
      setInConvQuery(q);
      void loadConversationWindow(hit.conv_id, hit.best_msg_id, q || null);
    },
    [queryText, loadConversationWindow]
  );

  const handleSelectConversation = useCallback(
    (conv: ConversationSummary) => {
      setInConvQuery("");
      void loadConversationWindow(conv.conv_id, null, null);
    },
    [loadConversationWindow]
  );

  const handleJumpInConvMatch = useCallback(
    (delta: number) => {
      if (!windowData || windowData.in_conv_matched_msg_ids.length === 0) return;
      const total = windowData.in_conv_matched_msg_ids.length;
      const nextIdx = (inConvMatchIdx + delta + total) % total;
      setInConvMatchIdx(nextIdx);
      const targetMsgId = windowData.in_conv_matched_msg_ids[nextIdx];
      void loadConversationWindow(
        windowData.conv_id,
        targetMsgId,
        inConvQuery.trim() || null
      );
    },
    [windowData, inConvMatchIdx, inConvQuery, loadConversationWindow]
  );

  const handleSubmitInConvFind = useCallback(() => {
    if (!selectedConvId) return;
    const q = inConvQuery.trim();
    if (
      q.length > 0 &&
      q === submittedInConvQuery &&
      windowData &&
      windowData.in_conv_matched_msg_ids.length > 0
    ) {
      handleJumpInConvMatch(1);
      return;
    }
    void loadConversationWindow(selectedConvId, null, q || null, true);
  }, [
    selectedConvId,
    inConvQuery,
    submittedInConvQuery,
    windowData,
    handleJumpInConvMatch,
    loadConversationWindow,
  ]);

  const handleToggleFavorite = useCallback(
    async (convId: string, next: boolean) => {
      if (!tauri) return;
      try {
        const updated = await desktopApi.setConversationFavorite(convId, next);
        setWindowData((prev) =>
          prev && prev.conv_id === convId ? { ...prev, favorite: updated } : prev
        );
        setRecentConversations((prev) =>
          prev.map((c) => (c.conv_id === convId ? { ...c, favorite: updated } : c))
        );
        setSearchResponse((prev) =>
          prev
            ? {
                ...prev,
                hits: prev.hits.map((h) =>
                  h.conv_id === convId ? { ...h, favorite: updated } : h
                ),
              }
            : prev
        );
      } catch (err) {
        const ce = err as CommandError;
        showToast(`${ce.code}: ${ce.message}`);
      }
    },
    [tauri, showToast]
  );

  const writeClipboard = useCallback(
    async (text: string) => {
      try {
        await navigator.clipboard.writeText(text);
        showToast(t.copiedToast);
      } catch {
        showToast(t.copyFailedToast);
      }
    },
    [showToast, t.copiedToast, t.copyFailedToast]
  );

  const handleCopyMessage = useCallback(
    async (msgId: string, format: "plain" | "markdown") => {
      if (!tauri) return;
      try {
        const fullText = await desktopApi.getMessageCopyText(msgId, format);
        await writeClipboard(fullText);
      } catch (err) {
        const ce = err as CommandError;
        showToast(`${ce.code}: ${ce.message}`);
      }
    },
    [tauri, writeClipboard, showToast]
  );

  const handleExpandChunk = useCallback(
    async (
      revId: string,
      ord: number,
      startChar: number,
      maxChars: number
    ): Promise<BlockChunkResponse | null> => {
      if (!tauri) return null;
      try {
        return await desktopApi.getBlockChunk(revId, ord, startChar, maxChars);
      } catch (err) {
        const ce = err as CommandError;
        showToast(`${ce.code}: ${ce.message}`);
        return null;
      }
    },
    [tauri, showToast]
  );

  const handlePageMessageBlocks = useCallback(
    async (
      convId: string,
      msgId: string,
      cursor: number,
      direction: BlockPageDirection
    ) => {
      if (!tauri) return;
      setLoadingWindow(true);
      try {
        const page = await desktopApi.getMessageBlocksPage({
          conv_id: convId,
          msg_id: msgId,
          cursor,
          direction,
          highlight_query: inConvQuery.trim() || null,
        });
        setWindowData((prev) => {
          if (!prev || prev.conv_id !== convId) return prev;
          return {
            ...prev,
            budget_truncated: prev.budget_truncated || page.budget_truncated,
            messages: prev.messages.map((m) =>
              m.id === msgId
                ? {
                    ...m,
                    total_blocks: page.total_blocks,
                    block_start_index: page.block_start_index,
                    block_end_index: page.block_end_index,
                    prev_block_cursor: page.prev_block_cursor,
                    next_block_cursor: page.next_block_cursor,
                    omitted_block_count: page.omitted_block_count,
                    match_count: page.match_count,
                    blocks: page.blocks,
                  }
                : m
            ),
          };
        });
      } catch (err) {
        const ce = err as CommandError;
        showToast(`${ce.code}: ${ce.message}`);
      } finally {
        setLoadingWindow(false);
      }
    },
    [tauri, inConvQuery, showToast]
  );

  const handleRebuildIndex = useCallback(async () => {
    if (!tauri) return;
    try {
      const docs = await desktopApi.rebuildSearchIndex();
      showToast(t.indexRebuiltToast(docs));
      await handleDataChanged();
    } catch (err) {
      const ce = err as CommandError;
      showToast(`${ce.code}: ${ce.message}`);
    }
  }, [tauri, showToast, t, handleDataChanged]);

  const handleRequestOpenUrl = useCallback((url: string) => {
    if (!isSafeExternalHttpUrl(url)) return;
    setPendingExternalUrl(url);
  }, []);

  const handleConfirmOpenUrl = useCallback(async () => {
    if (!pendingExternalUrl || !tauri) {
      setPendingExternalUrl(null);
      return;
    }
    const target = pendingExternalUrl;
    setPendingExternalUrl(null);
    try {
      await desktopApi.openExternalUrl(target, true);
    } catch (err) {
      const ce = err as CommandError;
      showToast(`${ce.code}: ${ce.message}`);
    }
  }, [pendingExternalUrl, tauri, showToast]);

  const handleConversationDeleted = useCallback(
    async (rep: DeleteConversationReport) => {
      setSelectedConvId(null);
      setWindowData(null);
      setInConvQuery("");
      setSubmittedInConvQuery("");
      showToast(
        rep.wal_cleanup_pending
          ? t.deleteWalPendingToast
          : t.deleteSuccessToast(rep.reimport_blocked)
      );
      await refreshMetadataAndList();
      if (queryText.trim()) {
        await executeSearch(null, false);
      }
    },
    [refreshMetadataAndList, queryText, executeSearch, showToast, t]
  );

  const handleVaultRestored = useCallback(async () => {
    setSelectedConvId(null);
    setWindowData(null);
    setInConvQuery("");
    setSubmittedInConvQuery("");
    setSearchResponse(null);
    setStaleCursor(false);
    await refreshMetadataAndList();
    if (queryText.trim()) {
      await executeSearch(null, false);
    }
  }, [refreshMetadataAndList, queryText, executeSearch]);

  const hasDemoLoaded = scopes.some((s) => s.is_demo);
  const readinessLine = health
    ? locale === "zh-CN"
      ? health.import_readiness.headline_zh
      : health.import_readiness.headline_en
    : t.experimentalNotice;

  return (
    <div className="app-root">
      <header className="topbar">
        <div className="topbar-left">
          <h1 className="brand-title">ChatQuarry</h1>
          <span className="brand-sub">{t.appSubtitle}</span>
          {health && (
            <span
              className={`tag ${health.identity_key_available ? "ok" : "warn"}`}
              title={`SQLite ${health.sqlite_version} · Schema v${health.schema_version}`}
            >
              {health.identity_key_available ? t.healthReady : t.healthKeyUnavailable}
            </span>
          )}
        </div>

        <div className="topbar-actions">
          <button
            type="button"
            className="btn small"
            onClick={() => setBackupOpen(true)}
          >
            {t.backupRestoreBtn}
          </button>
          <button
            type="button"
            className="btn small"
            onClick={() => {
              setImportInitialTab("demo");
              setDroppedPath(null);
              setImportOpen(true);
            }}
          >
            {hasDemoLoaded ? t.clearDemoBtn : t.demoBtn}
          </button>
          <button
            type="button"
            className="btn primary small"
            onClick={() => {
              setImportInitialTab("manual");
              setDroppedPath(null);
              setImportOpen(true);
            }}
          >
            {t.importBtn}
          </button>
          <button
            type="button"
            className="btn small"
            onClick={() => setLocale((prev) => (prev === "zh-CN" ? "en" : "zh-CN"))}
          >
            {t.langToggle}
          </button>
        </div>
      </header>

      <div className={`notice-strip ${initError ? "error" : ""}`} role="status">
        <span>{readinessLine}</span>
        <span>{t.plaintextNotice}</span>
      </div>

      {!tauri && (
        <div className="notice-strip" role="status">
          <span>{t.browserPreviewNotice}</span>
        </div>
      )}

      {tauri && health && health.fts.index_status !== "ready" && (
        <div className="notice-strip" role="status">
          <span>{t.indexRebuildNotice}</span>
          <button
            type="button"
            className="btn small"
            onClick={() => void handleRebuildIndex()}
          >
            {t.indexRebuildBtn}
          </button>
        </div>
      )}

      {initError && (
        <div className="notice-strip error" role="alert">
          <span>
            {initError.code}: {initError.message}
          </span>
        </div>
      )}

      <main className="workspace">
        <SearchSidebar
          t={t}
          locale={locale}
          searchInputRef={searchInputRef}
          queryText={queryText}
          onQueryTextChange={setQueryText}
          onSubmitSearch={() => void executeSearch(null, false)}
          onClearSearch={() => {
            setQueryText("");
            setSearchResponse(null);
            setStaleCursor(false);
          }}
          selectedPlatform={selectedPlatform}
          onSelectPlatform={setSelectedPlatform}
          selectedRole={selectedRole}
          onSelectRole={setSelectedRole}
          favoritesOnly={favoritesOnly}
          onToggleFavoritesOnly={() => setFavoritesOnly((prev) => !prev)}
          unknownTimeOnly={unknownTimeOnly}
          onToggleUnknownTimeOnly={() => setUnknownTimeOnly((prev) => !prev)}
          sort={sort}
          onChangeSort={setSort}
          searching={searching}
          searchResponse={searchResponse}
          staleCursor={staleCursor}
          recentConversations={recentConversations}
          selectedConvId={selectedConvId}
          onSelectHit={handleSelectHit}
          onSelectConversation={handleSelectConversation}
          onLoadMore={() => {
            if (searchResponse?.next_cursor) {
              void executeSearch(searchResponse.next_cursor, true);
            }
          }}
        />

        <ReaderPane
          t={t}
          locale={locale}
          windowData={windowData}
          loading={loadingWindow}
          inConvFindRef={inConvFindRef}
          inConvQuery={inConvQuery}
          onInConvQueryChange={setInConvQuery}
          onSubmitInConvFind={handleSubmitInConvFind}
          onJumpInConvMatch={handleJumpInConvMatch}
          onToggleFavorite={(cid, next) => void handleToggleFavorite(cid, next)}
          onOpenExport={() => setExportOpen(true)}
          onOpenDelete={() => setDeleteOpen(true)}
          onLoadAnchor={(cid, anchor) =>
            void loadConversationWindow(cid, anchor, inConvQuery.trim() || null)
          }
          onCopyMessage={(msgId, fmt) => void handleCopyMessage(msgId, fmt)}
          onCopyRawText={(raw) => void writeClipboard(raw)}
          onRequestOpenUrl={handleRequestOpenUrl}
          onExpandChunk={handleExpandChunk}
          onPageMessageBlocks={handlePageMessageBlocks}
        />
      </main>

      {draggingOver && (
        <div className="drop-overlay" role="status">
          {t.dropOverlayText}
        </div>
      )}

      {importOpen && (
        <ImportModal
          t={t}
          locale={locale}
          initialTab={importInitialTab}
          droppedPath={droppedPath}
          scopes={scopes}
          identityKeyAvailable={health?.identity_key_available ?? true}
          onClose={() => {
            setImportOpen(false);
            setDroppedPath(null);
          }}
          onDataChanged={handleDataChanged}
        />
      )}

      {exportOpen && windowData && (
        <ExportModal
          t={t}
          convId={windowData.conv_id}
          convTitle={windowData.title}
          onClose={() => setExportOpen(false)}
        />
      )}

      {deleteOpen && windowData && (
        <DeleteModal
          t={t}
          convId={windowData.conv_id}
          convTitle={windowData.title}
          onClose={() => setDeleteOpen(false)}
          onDeleted={handleConversationDeleted}
        />
      )}

      {backupOpen && (
        <BackupRestoreModal
          t={t}
          locale={locale}
          onClose={() => setBackupOpen(false)}
          onVaultRestored={handleVaultRestored}
          onToast={showToast}
        />
      )}

      {pendingExternalUrl && (
        <div
          className="modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label={t.externalLinkTitle}
        >
          <div className="modal-card compact">
            <div className="modal-header">
              <h2>{t.externalLinkTitle}</h2>
              <button
                type="button"
                className="btn small"
                onClick={() => setPendingExternalUrl(null)}
              >
                {t.closeBtn}
              </button>
            </div>
            <div className="modal-body">
              <p className="m-0">{t.externalLinkDesc}</p>
              <div className="url-preview-box">{pendingExternalUrl}</div>
              <div className="modal-actions-end">
                <button
                  type="button"
                  className="btn"
                  onClick={() => setPendingExternalUrl(null)}
                >
                  {t.cancelBtn}
                </button>
                <button
                  type="button"
                  className="btn primary"
                  onClick={() => void handleConfirmOpenUrl()}
                >
                  {t.externalLinkConfirm}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}

      {toast && (
        <div className="toast" role="status" aria-live="polite">
          {toast}
        </div>
      )}
    </div>
  );
}
