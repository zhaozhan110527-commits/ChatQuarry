import React, { useEffect, useRef } from "react";
import type { BlockChunkResponse, BlockPageDirection, MessageWindowResponse } from "../api";
import type { Locale, Messages } from "../i18n";
import { formatArchiveTime, isSafeExternalHttpUrl } from "../utils/highlights";
import { SafeBlockRenderer } from "./SafeBlockRenderer";

interface ReaderPaneProps {
  t: Messages;
  locale: Locale;
  windowData: MessageWindowResponse | null;
  loading: boolean;
  inConvFindRef: React.RefObject<HTMLInputElement | null>;
  inConvQuery: string;
  onInConvQueryChange: (q: string) => void;
  onSubmitInConvFind: () => void;
  onJumpInConvMatch: (delta: number) => void;
  onToggleFavorite: (convId: string, next: boolean) => void;
  onOpenExport: () => void;
  onOpenDelete: () => void;
  onLoadAnchor: (convId: string, anchorMsgId: string | null) => void;
  onCopyMessage: (msgId: string, format: "plain" | "markdown") => void;
  onCopyRawText: (text: string) => void;
  onRequestOpenUrl: (url: string) => void;
  onExpandChunk: (
    revId: string,
    ord: number,
    startChar: number,
    maxChars: number
  ) => Promise<BlockChunkResponse | null>;
  onPageMessageBlocks: (
    convId: string,
    msgId: string,
    cursor: number,
    direction: BlockPageDirection
  ) => Promise<void>;
}

function roleLabel(role: string, t: Messages): string {
  switch (role) {
    case "user":
      return t.roleUser;
    case "assistant":
      return t.roleAssistant;
    case "system":
      return t.roleSystem;
    default:
      return t.roleUnknown;
  }
}

function completenessLabel(c: string, t: Messages): string {
  switch (c) {
    case "full":
      return t.completenessFull;
    case "partial":
      return t.completenessPartial;
    default:
      return t.completenessUnknown;
  }
}

export const ReaderPane: React.FC<ReaderPaneProps> = ({
  t,
  locale,
  windowData,
  loading,
  inConvFindRef,
  inConvQuery,
  onInConvQueryChange,
  onSubmitInConvFind,
  onJumpInConvMatch,
  onToggleFavorite,
  onOpenExport,
  onOpenDelete,
  onLoadAnchor,
  onCopyMessage,
  onCopyRawText,
  onRequestOpenUrl,
  onExpandChunk,
  onPageMessageBlocks,
}) => {
  const composingRef = useRef(false);
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!windowData || !scrollContainerRef.current) return;
    const anchorEl = scrollContainerRef.current.querySelector('[data-anchor="true"]');
    if (anchorEl && typeof anchorEl.scrollIntoView === "function") {
      anchorEl.scrollIntoView({ behavior: "smooth", block: "center" });
    }
  }, [windowData?.conv_id, windowData?.window_start_index, windowData?.messages]);

  if (!windowData) {
    return (
      <section className="reader-pane" aria-label="Conversation Reader">
        <div className="empty-state">{t.selectConversationPrompt}</div>
      </section>
    );
  }

  return (
    <section className="reader-pane" aria-label="Conversation Reader">
      <header className="reader-header">
        <div className="reader-header-top">
          <div>
            <h2 className="reader-title">{windowData.title}</h2>
            <div className="result-badges mt-6">
              <span className="tag">{windowData.platform}</span>
              {windowData.is_demo && <span className="tag demo">{t.demoBadge}</span>}
              <span
                className={`tag ${
                  windowData.completeness === "full" ? "ok" : "warn"
                }`}
              >
                {completenessLabel(windowData.completeness, t)}
              </span>
              <span className="tag">{t.metaMessages(windowData.total_visible_messages)}</span>
              {windowData.missing_attachment_count > 0 && (
                <span className="tag warn">
                  {t.metaMissingAttachments(windowData.missing_attachment_count)}
                </span>
              )}
              {windowData.has_unknown_blocks && (
                <span className="tag warn">{t.metaUnknownBlocks}</span>
              )}
              {windowData.has_other_branches && (
                <span className="tag">{t.metaOtherBranches}</span>
              )}
              <span>
                {formatArchiveTime(
                  windowData.updated_at ?? windowData.created_at,
                  windowData.time_precision,
                  windowData.source_date,
                  locale,
                  t.timeUnknown
                )}
              </span>
            </div>
          </div>

          <div className="inline-row">
            {windowData.source_url && isSafeExternalHttpUrl(windowData.source_url) && (
              <button
                type="button"
                className="btn small"
                onClick={() => onRequestOpenUrl(windowData.source_url as string)}
              >
                {t.openSourceUrlBtn}
              </button>
            )}
            <button
              type="button"
              className={`btn small ${windowData.favorite ? "primary" : ""}`}
              onClick={() => onToggleFavorite(windowData.conv_id, !windowData.favorite)}
            >
              {windowData.favorite ? `★ ${t.favoriteRemove}` : `☆ ${t.favoriteAdd}`}
            </button>
            <button
              type="button"
              className="btn small"
              onClick={onOpenExport}
            >
              {t.exportMdBtn}
            </button>
            <button
              type="button"
              className="btn danger small"
              onClick={onOpenDelete}
            >
              {t.deleteConvBtn}
            </button>
          </div>
        </div>

        <div className="reader-find-bar">
          <input
            ref={inConvFindRef}
            type="search"
            className="reader-find-input"
            aria-label={t.inConvFindPlaceholder}
            placeholder={t.inConvFindPlaceholder}
            value={inConvQuery}
            onChange={(e) => onInConvQueryChange(e.target.value)}
            onCompositionStart={() => {
              composingRef.current = true;
            }}
            onCompositionEnd={() => {
              composingRef.current = false;
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !composingRef.current && !e.nativeEvent.isComposing) {
                e.preventDefault();
                if (e.shiftKey) {
                  onJumpInConvMatch(-1);
                } else {
                  onSubmitInConvFind();
                }
              }
            }}
          />
          <button type="button" className="btn small" onClick={() => onJumpInConvMatch(-1)}>
            {t.prevMatch}
          </button>
          <button type="button" className="btn small" onClick={() => onJumpInConvMatch(1)}>
            {t.nextMatch}
          </button>
          {windowData.in_conv_matched_msg_ids.length > 0 && (
            <span className="muted">
              {t.hitCountLabel(windowData.in_conv_matched_msg_ids.length)}
            </span>
          )}
        </div>

        {windowData.viewing_inactive_branch && (
          <div className="banner warn">
            <span>{t.inactiveBranchBanner}</span>
            <div>
              <button
                type="button"
                className="btn small"
                onClick={() => onLoadAnchor(windowData.conv_id, null)}
              >
                {t.returnActiveBranch}
              </button>
            </div>
          </div>
        )}
      </header>

      <div className="reader-scroll" ref={scrollContainerRef}>
        {windowData.prev_anchor_msg_id && (
          <div className="center-row">
            <button
              type="button"
              className="btn small"
              disabled={loading}
              onClick={() => onLoadAnchor(windowData.conv_id, windowData.prev_anchor_msg_id)}
            >
              ↑ {t.loadEarlier}
            </button>
          </div>
        )}

        {windowData.messages.map((msg) => (
          <article
            key={msg.id}
            data-anchor={msg.is_anchor ? "true" : "false"}
            className={`message-card role-${msg.role} ${msg.is_anchor ? "anchor" : ""}`}
          >
            <div className="message-head">
              <div className="message-meta">
                <strong>{roleLabel(msg.role, t)}</strong>
                {msg.model && <span className="tag">{msg.model}</span>}
                {msg.active === false && (
                  <span className="tag warn">{t.inactiveBranchTag}</span>
                )}
                {msg.sibling_count > 1 && (
                  <span className="tag">{t.branchCountLabel(msg.sibling_count)}</span>
                )}
                {msg.revision_count > 1 && (
                  <span className="tag">{t.revisionCountLabel(msg.revision_count)}</span>
                )}
                <span>
                  {formatArchiveTime(
                    msg.created_at,
                    msg.time_precision,
                    msg.source_date,
                    locale,
                    t.timeUnknown
                  )}
                </span>
              </div>

              <div className="message-actions">
                <button
                  type="button"
                  className="btn small"
                  onClick={() => onCopyMessage(msg.id, "plain")}
                >
                  {t.copyPlain}
                </button>
                <button
                  type="button"
                  className="btn small"
                  onClick={() => onCopyMessage(msg.id, "markdown")}
                >
                  {t.copyMarkdown}
                </button>
              </div>
            </div>

            {(msg.omitted_block_count > 0 ||
              msg.prev_block_cursor !== null ||
              msg.next_block_cursor !== null) && (
              <div className="banner warn" role="note">
                <span>
                  {t.blockPageStatus(
                    msg.block_start_index + 1,
                    msg.block_end_index,
                    msg.total_blocks
                  )}
                </span>
                <div className="inline-row">
                  {msg.prev_block_cursor !== null && (
                    <button
                      type="button"
                      className="btn small"
                      disabled={loading}
                      onClick={() =>
                        void onPageMessageBlocks(
                          windowData.conv_id,
                          msg.id,
                          msg.prev_block_cursor as number,
                          "backward"
                        )
                      }
                    >
                      {t.loadPrevBlocksBtn}
                    </button>
                  )}
                  {msg.next_block_cursor !== null && (
                    <button
                      type="button"
                      className="btn small"
                      disabled={loading}
                      onClick={() =>
                        void onPageMessageBlocks(
                          windowData.conv_id,
                          msg.id,
                          msg.next_block_cursor as number,
                          "forward"
                        )
                      }
                    >
                      {t.loadNextBlocksBtn}
                    </button>
                  )}
                </div>
              </div>
            )}

            {msg.blocks.map((blk) => (
              <SafeBlockRenderer
                key={`${blk.rev_id}-${blk.ord}-${blk.preview_start_char}-${blk.preview_end_char}-${inConvQuery}`}
                block={blk}
                queryKey={inConvQuery}
                t={t}
                onCopyText={onCopyRawText}
                onRequestOpenUrl={onRequestOpenUrl}
                onExpandChunk={onExpandChunk}
              />
            ))}

            {(msg.prev_block_cursor !== null || msg.next_block_cursor !== null) && (
              <div className="inline-row center-row">
                {msg.prev_block_cursor !== null && (
                  <button
                    type="button"
                    className="btn small"
                    disabled={loading}
                    onClick={() =>
                      void onPageMessageBlocks(
                        windowData.conv_id,
                        msg.id,
                        msg.prev_block_cursor as number,
                        "backward"
                      )
                    }
                  >
                    {t.loadPrevBlocksBtn}
                  </button>
                )}
                {msg.next_block_cursor !== null && (
                  <button
                    type="button"
                    className="btn small"
                    disabled={loading}
                    onClick={() =>
                      void onPageMessageBlocks(
                        windowData.conv_id,
                        msg.id,
                        msg.next_block_cursor as number,
                        "forward"
                      )
                    }
                  >
                    {t.loadNextBlocksBtn}
                  </button>
                )}
              </div>
            )}
          </article>
        ))}

        {windowData.next_anchor_msg_id && (
          <div className="center-row">
            <button
              type="button"
              className="btn small"
              disabled={loading}
              onClick={() => onLoadAnchor(windowData.conv_id, windowData.next_anchor_msg_id)}
            >
              ↓ {t.loadLater}
            </button>
          </div>
        )}
      </div>
    </section>
  );
};
