import React, { useRef } from "react";
import type {
  ConversationSummary,
  HighlightRange,
  SearchHit,
  SearchResponse,
  SearchSort,
} from "../api";
import type { Locale, Messages } from "../i18n";
import { formatArchiveTime, sliceHighlightedSegments } from "../utils/highlights";

interface SearchSidebarProps {
  t: Messages;
  locale: Locale;
  searchInputRef: React.RefObject<HTMLInputElement | null>;
  queryText: string;
  onQueryTextChange: (val: string) => void;
  onSubmitSearch: () => void;
  onClearSearch: () => void;
  selectedPlatform: string;
  onSelectPlatform: (p: string) => void;
  selectedRole: string;
  onSelectRole: (r: string) => void;
  favoritesOnly: boolean;
  onToggleFavoritesOnly: () => void;
  unknownTimeOnly: boolean;
  onToggleUnknownTimeOnly: () => void;
  sort: SearchSort;
  onChangeSort: (s: SearchSort) => void;
  searching: boolean;
  searchResponse: SearchResponse | null;
  staleCursor: boolean;
  recentConversations: ConversationSummary[];
  selectedConvId: string | null;
  onSelectHit: (hit: SearchHit) => void;
  onSelectConversation: (conv: ConversationSummary) => void;
  onLoadMore: () => void;
}

function renderSnippet(text: string, ranges: readonly HighlightRange[]): React.ReactNode {
  const segs = sliceHighlightedSegments(text, ranges);
  return segs.map((seg, i) =>
    seg.highlighted ? (
      <mark key={i}>{seg.text}</mark>
    ) : (
      <React.Fragment key={i}>{seg.text}</React.Fragment>
    )
  );
}

const PLATFORMS = [
  { id: "", labelKey: "filterAll" as const },
  { id: "chatgpt", label: "ChatGPT" },
  { id: "deepseek", label: "DeepSeek" },
  { id: "claude", label: "Claude" },
  { id: "manual", labelKey: "platformManual" as const },
];

export const SearchSidebar: React.FC<SearchSidebarProps> = ({
  t,
  locale,
  searchInputRef,
  queryText,
  onQueryTextChange,
  onSubmitSearch,
  onClearSearch,
  selectedPlatform,
  onSelectPlatform,
  selectedRole,
  onSelectRole,
  favoritesOnly,
  onToggleFavoritesOnly,
  unknownTimeOnly,
  onToggleUnknownTimeOnly,
  sort,
  onChangeSort,
  searching,
  searchResponse,
  staleCursor,
  recentConversations,
  selectedConvId,
  onSelectHit,
  onSelectConversation,
  onLoadMore,
}) => {
  const composingRef = useRef(false);
  const activeQuery = queryText.trim().length > 0 && searchResponse !== null;

  const handleListKeyDown = (e: React.KeyboardEvent) => {
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    if (activeQuery && searchResponse && searchResponse.hits.length > 0) {
      e.preventDefault();
      const idx = searchResponse.hits.findIndex((h) => h.conv_id === selectedConvId);
      const next =
        e.key === "ArrowDown"
          ? Math.min(searchResponse.hits.length - 1, idx + 1)
          : Math.max(0, idx <= 0 ? 0 : idx - 1);
      onSelectHit(searchResponse.hits[next]);
    } else if (!activeQuery && recentConversations.length > 0) {
      e.preventDefault();
      const idx = recentConversations.findIndex((c) => c.conv_id === selectedConvId);
      const next =
        e.key === "ArrowDown"
          ? Math.min(recentConversations.length - 1, idx + 1)
          : Math.max(0, idx <= 0 ? 0 : idx - 1);
      onSelectConversation(recentConversations[next]);
    }
  };

  return (
    <aside className="sidebar" aria-label="Archive Search" onKeyDown={handleListKeyDown}>
      <div className="search-controls">
        <div className="search-input-row">
          <input
            ref={searchInputRef}
            type="search"
            className="search-input"
            aria-label={t.searchSubmit}
            placeholder={t.searchPlaceholder}
            value={queryText}
            onChange={(e) => onQueryTextChange(e.target.value)}
            onCompositionStart={() => {
              composingRef.current = true;
            }}
            onCompositionEnd={() => {
              composingRef.current = false;
            }}
            onKeyDown={(e) => {
              // IME composition guard: never submit Enter while composing CJK characters!
              if (e.key === "Enter" && !composingRef.current && !e.nativeEvent.isComposing) {
                e.preventDefault();
                onSubmitSearch();
              }
            }}
          />
          <button
            type="button"
            className="btn primary"
            disabled={searching}
            onClick={onSubmitSearch}
          >
            {t.searchSubmit}
          </button>
          {queryText.length > 0 && (
            <button type="button" className="btn" onClick={onClearSearch}>
              {t.searchClear}
            </button>
          )}
        </div>

        <div className="filter-row" role="group" aria-label={t.filterPlatform}>
          {PLATFORMS.map((p) => (
            <button
              key={p.id || "all"}
              type="button"
              className={`pill ${selectedPlatform === p.id ? "active" : ""}`}
              onClick={() => onSelectPlatform(p.id)}
            >
              {p.label ?? t[p.labelKey]}
            </button>
          ))}
        </div>

        <div className="filter-row">
          <select
            className="compact-select"
            aria-label={t.filterRole}
            value={selectedRole}
            onChange={(e) => onSelectRole(e.target.value)}
          >
            <option value="">
              {t.filterRole}: {t.filterAll}
            </option>
            <option value="user">{t.roleUser}</option>
            <option value="assistant">{t.roleAssistant}</option>
          </select>

          <select
            className="compact-select"
            aria-label="Sort"
            value={sort}
            onChange={(e) => onChangeSort(e.target.value as SearchSort)}
          >
            <option value="relevance">{t.sortRelevance}</option>
            <option value="newest">{t.sortNewest}</option>
            <option value="oldest">{t.sortOldest}</option>
          </select>

          <button
            type="button"
            className={`pill ${favoritesOnly ? "active" : ""}`}
            onClick={onToggleFavoritesOnly}
          >
            ★ {t.filterFavoriteOnly}
          </button>

          <button
            type="button"
            className={`pill ${unknownTimeOnly ? "active" : ""}`}
            onClick={onToggleUnknownTimeOnly}
          >
            {t.filterUnknownTime}
          </button>
        </div>
      </div>

      <div className="sidebar-meta">
        {activeQuery && searchResponse ? (
          <span>
            {t.searchStats(
              searchResponse.total_conversations,
              searchResponse.elapsed_ms,
              searchResponse.scan_mode === "controlled_scan"
                ? t.scanModeControlled
                : t.scanModeFts
            )}
          </span>
        ) : (
          <span>
            {t.recentConversations} ({recentConversations.length})
          </span>
        )}
      </div>

      {activeQuery && searchResponse?.scan_truncated && (
        <div className="banner warn sidebar-banner">
          {t.scanTruncatedNotice}
        </div>
      )}

      {staleCursor && (
        <div className="banner warn sidebar-banner">
          <span>{t.staleCursorNotice}</span>
          <div>
            <button type="button" className="btn small" onClick={onSubmitSearch}>
              {t.refreshBtn}
            </button>
          </div>
        </div>
      )}

      <div className="result-list" role="listbox">
        {activeQuery && searchResponse ? (
          searchResponse.hits.length === 0 ? (
            <div className="empty-state">{t.noSearchResults}</div>
          ) : (
            <>
              {searchResponse.hits.map((hit) => (
                <button
                  key={hit.conv_id}
                  type="button"
                  role="option"
                  aria-selected={selectedConvId === hit.conv_id}
                  className={`result-card ${selectedConvId === hit.conv_id ? "selected" : ""}`}
                  onClick={() => onSelectHit(hit)}
                >
                  <div className="result-title">
                    {hit.favorite ? "★ " : ""}
                    {renderSnippet(hit.title, hit.title_highlights)}
                  </div>
                  <div className="result-snippet">
                    {renderSnippet(hit.snippet_text, hit.snippet_highlights)}
                  </div>
                  <div className="result-badges">
                    <span className="tag">{hit.platform}</span>
                    {hit.is_demo && <span className="tag demo">{t.demoBadge}</span>}
                    <span className="tag ok">{t.hitCountLabel(hit.hit_count)}</span>
                    {hit.best_branch_active === false && (
                      <span className="tag warn">{t.inactiveBranchTag}</span>
                    )}
                    <span>
                      {formatArchiveTime(
                        hit.updated_at ?? hit.created_at,
                        hit.time_precision,
                        hit.source_date,
                        locale,
                        t.timeUnknown
                      )}
                    </span>
                  </div>
                </button>
              ))}
              {searchResponse.next_cursor && (
                <button
                  type="button"
                  className="btn"
                  disabled={searching}
                  onClick={onLoadMore}
                >
                  {t.loadMore}
                </button>
              )}
            </>
          )
        ) : recentConversations.length === 0 ? (
          <div className="empty-state">{t.noConversationsYet}</div>
        ) : (
          recentConversations.map((conv) => (
            <button
              key={conv.conv_id}
              type="button"
              role="option"
              aria-selected={selectedConvId === conv.conv_id}
              className={`result-card ${selectedConvId === conv.conv_id ? "selected" : ""}`}
              onClick={() => onSelectConversation(conv)}
            >
              <div className="result-title">
                {conv.favorite ? "★ " : ""}
                {conv.title}
              </div>
              <div className="result-badges">
                <span className="tag">{conv.platform}</span>
                {conv.is_demo && <span className="tag demo">{t.demoBadge}</span>}
                <span>{t.metaMessages(conv.message_count)}</span>
                <span>
                  {formatArchiveTime(
                    conv.updated_at ?? conv.created_at,
                    conv.time_precision,
                    conv.source_date,
                    locale,
                    t.timeUnknown
                  )}
                </span>
              </div>
            </button>
          ))
        )}
      </div>
    </aside>
  );
};
