import React, { useEffect, useState } from "react";
import type {
  BlockChunkResponse,
  HighlightRange,
  RenderElement,
  RenderTextSpan,
  RenderedContentBlock,
} from "../api";
import type { Messages } from "../i18n";
import { isSafeExternalHttpUrl, sliceHighlightedSegments } from "../utils/highlights";

const CHUNK_EXPAND_CHARS = 16384;

interface SafeBlockRendererProps {
  block: RenderedContentBlock;
  queryKey: string;
  t: Messages;
  onCopyText: (text: string) => void;
  onRequestOpenUrl: (url: string) => void;
  onExpandChunk: (
    revId: string,
    ord: number,
    startChar: number,
    maxChars: number
  ) => Promise<BlockChunkResponse | null>;
}

function renderHighlightedText(
  text: string,
  highlights: readonly HighlightRange[],
  nodeId: string
): React.ReactNode {
  const segs = sliceHighlightedSegments(text, highlights, nodeId);
  return segs.map((seg, idx) =>
    seg.highlighted ? (
      <mark key={`${nodeId}-${idx}`}>{seg.text}</mark>
    ) : (
      <React.Fragment key={`${nodeId}-${idx}`}>{seg.text}</React.Fragment>
    )
  );
}

function renderInlineSpans(
  spans: readonly RenderTextSpan[],
  highlights: readonly HighlightRange[],
  onRequestOpenUrl: (url: string) => void
): React.ReactNode {
  return spans.map((span) => {
    const content = renderHighlightedText(span.text, highlights, span.node_id);

    if (span.href && isSafeExternalHttpUrl(span.href)) {
      const safeHref = span.href;
      return (
        <button
          key={span.node_id}
          type="button"
          className="inline-link"
          title={safeHref}
          onClick={() => onRequestOpenUrl(safeHref)}
        >
          {content}
        </button>
      );
    }

    switch (span.style) {
      case "strong":
        return <strong key={span.node_id}>{content}</strong>;
      case "emphasis":
        return <em key={span.node_id}>{content}</em>;
      case "code":
        return (
          <code key={span.node_id} className="inline-code">
            {content}
          </code>
        );
      default:
        return <React.Fragment key={span.node_id}>{content}</React.Fragment>;
    }
  });
}

function renderElement(
  el: RenderElement,
  idx: number,
  highlights: readonly HighlightRange[],
  t: Messages,
  onCopyText: (text: string) => void,
  onRequestOpenUrl: (url: string) => void
): React.ReactNode {
  switch (el.type) {
    case "paragraph":
      return <p key={idx}>{renderInlineSpans(el.spans, highlights, onRequestOpenUrl)}</p>;
    case "heading": {
      const inner = renderInlineSpans(el.spans, highlights, onRequestOpenUrl);
      if (el.level <= 1) return <h1 key={idx}>{inner}</h1>;
      if (el.level === 2) return <h2 key={idx}>{inner}</h2>;
      if (el.level === 3) return <h3 key={idx}>{inner}</h3>;
      if (el.level === 4) return <h4 key={idx}>{inner}</h4>;
      if (el.level === 5) return <h5 key={idx}>{inner}</h5>;
      return <h6 key={idx}>{inner}</h6>;
    }
    case "code_block":
      return (
        <div key={el.node_id} className="code-block-wrap">
          <div className="code-block-bar">
            <span>{el.language || "text"}</span>
            <button
              type="button"
              className="btn small"
              onClick={() => onCopyText(el.code)}
            >
              {t.copyCode}
            </button>
          </div>
          <pre className="code-block-pre">
            <code>{renderHighlightedText(el.code, highlights, el.node_id)}</code>
          </pre>
        </div>
      );
    case "list":
      return el.ordered ? (
        <ol key={idx}>
          {el.items.map((item, i) => (
            <li key={i}>{renderInlineSpans(item, highlights, onRequestOpenUrl)}</li>
          ))}
        </ol>
      ) : (
        <ul key={idx}>
          {el.items.map((item, i) => (
            <li key={i}>{renderInlineSpans(item, highlights, onRequestOpenUrl)}</li>
          ))}
        </ul>
      );
    case "blockquote":
      return (
        <blockquote key={idx}>
          {renderInlineSpans(el.spans, highlights, onRequestOpenUrl)}
        </blockquote>
      );
    case "table":
      return (
        <div key={idx} className="md-table-wrap">
          <table className="md-table">
            <thead>
              <tr>
                {el.headers.map((cell, ci) => (
                  <th key={ci}>{renderInlineSpans(cell, highlights, onRequestOpenUrl)}</th>
                ))}
              </tr>
            </thead>
            <tbody>
              {el.rows.map((row, ri) => (
                <tr key={ri}>
                  {row.map((cell, ci) => (
                    <td key={ci}>{renderInlineSpans(cell, highlights, onRequestOpenUrl)}</td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      );
    case "remote_image_placeholder":
      return (
        <div key={el.node_id} className="remote-img-placeholder" role="note">
          <span>{t.remoteImageBlocked(el.alt, el.host_hint)}</span>
        </div>
      );
  }
}

export const SafeBlockRenderer: React.FC<SafeBlockRendererProps> = ({
  block,
  queryKey,
  t,
  onCopyText,
  onRequestOpenUrl,
  onExpandChunk,
}) => {
  const [prefixText, setPrefixText] = useState<string>("");
  const [suffixText, setSuffixText] = useState<string>("");
  const [loadedStart, setLoadedStart] = useState<number>(block.preview_start_char);
  const [loadedEnd, setLoadedEnd] = useState<number>(block.preview_end_char);
  const [loadingDir, setLoadingDir] = useState<"prev" | "next" | null>(null);

  // B3-03: Reset expansion state cleanly whenever block identity, preview window, or query changes.
  useEffect(() => {
    setPrefixText("");
    setSuffixText("");
    setLoadedStart(block.preview_start_char);
    setLoadedEnd(block.preview_end_char);
    setLoadingDir(null);
  }, [block.rev_id, block.ord, block.preview_start_char, block.preview_end_char, queryKey]);

  if (block.kind === "image_ref" || block.kind === "file_ref") {
    return (
      <div className="attachment-chip" role="note">
        <span className="tag warn">{t.missingAttachmentLabel}</span>
        <span>{block.title || block.kind}</span>
        {block.availability && <span className="muted">({block.availability})</span>}
      </div>
    );
  }

  if (block.kind === "unknown") {
    return (
      <div className="attachment-chip" role="note">
        <span className="tag warn">{t.unknownBlockLabel}</span>
      </div>
    );
  }

  const canExpandPrev = block.truncated && loadedStart > 0;
  const canExpandNext = block.truncated && loadedEnd < block.total_chars;

  const innerElements = (
    <div className="block-body">
      {block.title && block.kind === "artifact" && (
        <div className="muted">Artifact · {block.title}</div>
      )}
      {canExpandPrev && (
        <div>
          <button
            type="button"
            className="btn small"
            disabled={loadingDir !== null}
            onClick={async () => {
              const targetStart = Math.max(0, loadedStart - CHUNK_EXPAND_CHARS);
              const reqLen = loadedStart - targetStart;
              if (reqLen <= 0) return;
              setLoadingDir("prev");
              try {
                const chunk = await onExpandChunk(block.rev_id, block.ord, targetStart, reqLen);
                if (chunk !== null && chunk.end_char === loadedStart) {
                  setPrefixText((prev) => chunk.text + prev);
                  setLoadedStart(chunk.start_char);
                }
              } finally {
                setLoadingDir(null);
              }
            }}
          >
            ↑ {t.expandEarlierChunkBtn(loadedStart, block.total_chars)}
          </button>
        </div>
      )}
      {prefixText && <pre className="code-block-pre">{prefixText}</pre>}
      {block.elements.map((el, idx) =>
        renderElement(el, idx, block.highlights, t, onCopyText, onRequestOpenUrl)
      )}
      {suffixText && <pre className="code-block-pre">{suffixText}</pre>}
      {canExpandNext && (
        <div>
          <button
            type="button"
            className="btn small"
            disabled={loadingDir !== null}
            onClick={async () => {
              setLoadingDir("next");
              try {
                const chunk = await onExpandChunk(
                  block.rev_id,
                  block.ord,
                  loadedEnd,
                  CHUNK_EXPAND_CHARS
                );
                if (chunk !== null && chunk.start_char === loadedEnd) {
                  setSuffixText((prev) => prev + chunk.text);
                  setLoadedEnd(chunk.end_char);
                }
              } finally {
                setLoadingDir(null);
              }
            }}
          >
            ↓ {t.expandLaterChunkBtn(loadedEnd, block.total_chars)}
          </button>
        </div>
      )}
    </div>
  );

  if (block.visibility === "collapsed" || block.kind === "reasoning" || block.kind === "citation") {
    return (
      <details className="reasoning-details">
        <summary>
          {block.kind === "citation"
            ? `${block.kind.toUpperCase()} (${block.availability})`
            : t.reasoningToggle}
        </summary>
        <div className="mt-8">{innerElements}</div>
      </details>
    );
  }

  return innerElements;
};
