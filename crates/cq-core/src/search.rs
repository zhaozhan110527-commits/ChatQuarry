//! Full-text Chinese/English/code search engine, safe Markdown AST parser,
//! grapheme/UTF-16 exact highlight reverse-mapper, contentless FTS5 `secure-delete`
//! maintenance, anchored context window loader, and isolated demo archive manager
//! (FRAMEWORK_V2 §6 & §7, CONFIRM_V01 §2 & §3).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use chrono::Utc;
use rusqlite::{params, params_from_iter, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use crate::adapters::{self, CanonicalBlock};
use crate::domain::{
    AccountScopeView, BlockChunkResponse, BlockPageDirection, ConversationListRequest,
    ConversationListResponse, ConversationSummary, CopyFormat, CoreError, DemoClearResult,
    DemoLoadResult, ExperimentalDisclosure, FileImportOptions, HighlightRange, InlineStyle,
    MessageBlocksPageRequest, MessageBlocksPageResponse, MessageWindowRequest,
    MessageWindowResponse, RenderElement, RenderTextSpan, RenderedContentBlock, SearchHit,
    SearchQuery, SearchResponse, SearchScanMode, SearchSort, WindowMessage,
};
use crate::storage::Vault;
use crate::{CURRENT_INDEX_VERSION, CURRENT_NORMALIZATION_VERSION, CURRENT_TOKENIZER_VERSION};

const MAX_QUERY_SCALARS: usize = 512;
const MAX_COMPILED_TERMS: usize = 128;
const MAX_WINDOW_MESSAGES: usize = 101;
const MAX_WINDOW_RESPONSE_BYTES: usize = 1024 * 1024; // 1 MiB
const LARGE_BLOCK_PREVIEW_THRESHOLD_BYTES: usize = 128 * 1024; // 128 KiB
const LARGE_BLOCK_PREVIEW_CHARS: usize = 16_384;
const MAX_CONTROLLED_SCAN_DOCS: usize = 50_000;
const DEMO_META_KEY: &str = "demo_scope_ids";
/// Deletion markers retired from cleared demo scopes, as JSON
/// `[{"scope": "<old scope id>", "tag": "<hex>"}]`. Demo scope ids are
/// regenerated on every load, so markers must outlive the scope row itself;
/// the ingest guard re-checks them (with their original scope id, which is
/// part of the HMAC) when importing into a demo scope.
pub(crate) const DEMO_RETIRED_MARKERS_META_KEY: &str = "demo_retired_deletion_markers";

const DEMO_CHATGPT_JSON: &str = include_str!("../../../tests/fixtures/chatgpt/export_v1.json");
const DEMO_DEEPSEEK_JSON: &str = include_str!("../../../tests/fixtures/deepseek/export_v1.json");
const DEMO_CLAUDE_JSON: &str = include_str!("../../../tests/fixtures/claude/export_v1.json");

// ============================================================================
// 1. Grapheme Cluster Splitter & Exact UTF-16 Offset Mapping
// ============================================================================

fn is_cjk_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x323AF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

fn is_regional_indicator(ch: char) -> bool {
    matches!(ch as u32, 0x1F1E6..=0x1F1FF)
}

fn is_extending_mark(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0x1F3FB..=0x1F3FF
            | 0xE0100..=0xE01EF
    )
}

fn is_emoji_base(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x231A..=0x231B
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x2600..=0x27BF
            | 0x2934..=0x2935
            | 0x2B05..=0x2B07
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x1F000..=0x1FAFF
    )
}

/// Splits a string into grapheme clusters with exact raw UTF-16 half-open intervals.
///
/// Handles CRLF, Unicode combining marks (`e\u{0301}`), variation selectors,
/// Fitzpatrick skin-tone modifiers, ZWJ emoji sequences, and regional indicator flags.
fn split_graphemes_utf16(s: &str) -> Vec<(usize, usize, &str)> {
    let mut out = Vec::new();
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut i = 0usize;
    let mut utf16_pos = 0usize;

    while i < chars.len() {
        let start_byte = chars[i].0;
        let start_utf16 = utf16_pos;
        let first = chars[i].1;
        utf16_pos += first.len_utf16();
        i += 1;

        if first == '\r' && i < chars.len() && chars[i].1 == '\n' {
            utf16_pos += 1;
            i += 1;
        } else if is_regional_indicator(first)
            && i < chars.len()
            && is_regional_indicator(chars[i].1)
        {
            utf16_pos += chars[i].1.len_utf16();
            i += 1;
        } else {
            loop {
                while i < chars.len() && is_extending_mark(chars[i].1) {
                    utf16_pos += chars[i].1.len_utf16();
                    i += 1;
                }
                if i < chars.len() && chars[i].1 == '\u{200D}' {
                    utf16_pos += 1;
                    i += 1;
                    if i < chars.len() {
                        utf16_pos += chars[i].1.len_utf16();
                        i += 1;
                        continue;
                    }
                }
                break;
            }
        }

        let end_byte = if i < chars.len() { chars[i].0 } else { s.len() };
        out.push((start_utf16, utf16_pos, &s[start_byte..end_byte]));
    }

    out
}

fn normalize_cluster(cluster: &str) -> String {
    if cluster == "\r\n" || cluster == "\r" {
        return "\n".to_string();
    }
    let nfc: String = cluster.nfc().collect();
    nfc.to_lowercase()
}

fn normalize_text(s: &str) -> String {
    let unified = s.replace("\r\n", "\n").replace('\r', "\n");
    let nfc: String = unified.nfc().collect();
    nfc.to_lowercase()
}

/// One contiguous visual flow (e.g., one paragraph, one code block, one table cell).
/// Spans inside a segment flow continuously (so `**bold**` never breaks a visible word),
/// while distinct segments never bridge exact phrase matches across block boundaries.
struct VisibleSegment<'a> {
    spans: Vec<(&'a str, &'a str)>, // (node_id, raw_text)
}

struct MappedSegment<'a> {
    span_node_ids: Vec<&'a str>,
    norm_str: String,
    char_byte_offsets: Vec<usize>,
    /// Per normalized char: `(span_idx, raw_utf16_start, raw_utf16_end)`
    provenance: Vec<(usize, usize, usize)>,
}

impl<'a> MappedSegment<'a> {
    fn from_segment(seg: &VisibleSegment<'a>) -> Self {
        let mut span_node_ids = Vec::with_capacity(seg.spans.len());
        let mut norm_str = String::new();
        let mut char_byte_offsets = Vec::new();
        let mut provenance = Vec::new();

        for (span_idx, &(node_id, raw_text)) in seg.spans.iter().enumerate() {
            span_node_ids.push(node_id);
            for (u16_start, u16_end, cluster) in split_graphemes_utf16(raw_text) {
                let norm = normalize_cluster(cluster);
                for ch in norm.chars() {
                    char_byte_offsets.push(norm_str.len());
                    norm_str.push(ch);
                    provenance.push((span_idx, u16_start, u16_end));
                }
            }
        }

        Self {
            span_node_ids,
            norm_str,
            char_byte_offsets,
            provenance,
        }
    }

    fn find_highlights(&self, term: &CompiledTerm) -> Vec<HighlightRange> {
        let mut ranges = Vec::new();
        if term.norm_text.is_empty() || self.norm_str.is_empty() {
            return ranges;
        }
        let needle = term.norm_text.as_str();
        let needle_len = needle.len();
        let single_ascii_alnum = needle.len() == 1 && needle.as_bytes()[0].is_ascii_alphanumeric();

        let mut search_from = 0usize;
        while search_from < self.norm_str.len() {
            let Some(rel) = self.norm_str[search_from..].find(needle) else {
                break;
            };
            let byte_start = search_from + rel;
            let byte_end = byte_start + needle_len;

            let boundary_ok = if single_ascii_alnum {
                let prev_alnum = self.norm_str[..byte_start]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphanumeric());
                let next_alnum = self.norm_str[byte_end..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric());
                !prev_alnum && !next_alnum
            } else {
                true
            };

            if boundary_ok {
                if let (Ok(c_start), Ok(c_end)) = (
                    self.char_byte_offsets.binary_search(&byte_start),
                    if byte_end == self.norm_str.len() {
                        Ok(self.char_byte_offsets.len())
                    } else {
                        self.char_byte_offsets.binary_search(&byte_end)
                    },
                ) {
                    emit_provenance_ranges(
                        &self.span_node_ids,
                        &self.provenance[c_start..c_end],
                        &mut ranges,
                    );
                }
                search_from = byte_end;
            } else {
                // Advance one char to keep searching cleanly.
                let next_char_len = self.norm_str[byte_start..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
                search_from = byte_start + next_char_len;
            }
        }
        ranges
    }
}

fn emit_provenance_ranges(
    span_node_ids: &[&str],
    slice: &[(usize, usize, usize)],
    out: &mut Vec<HighlightRange>,
) {
    if slice.is_empty() {
        return;
    }
    let mut cur_span = slice[0].0;
    let mut cur_start = slice[0].1;
    let mut cur_end = slice[0].2;

    for &(span_idx, s, e) in &slice[1..] {
        if span_idx == cur_span && s <= cur_end {
            cur_end = cur_end.max(e);
        } else {
            out.push(HighlightRange {
                node_id: span_node_ids[cur_span].to_string(),
                start_utf16: cur_start,
                end_utf16: cur_end,
            });
            cur_span = span_idx;
            cur_start = s;
            cur_end = e;
        }
    }
    out.push(HighlightRange {
        node_id: span_node_ids[cur_span].to_string(),
        start_utf16: cur_start,
        end_utf16: cur_end,
    });
}

fn merge_highlight_ranges(mut ranges: Vec<HighlightRange>) -> Vec<HighlightRange> {
    if ranges.len() <= 1 {
        return ranges;
    }
    ranges.sort_by(|a, b| {
        a.node_id
            .cmp(&b.node_id)
            .then_with(|| a.start_utf16.cmp(&b.start_utf16))
            .then_with(|| a.end_utf16.cmp(&b.end_utf16))
    });
    let mut merged: Vec<HighlightRange> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = merged.last_mut() {
            if last.node_id == r.node_id && r.start_utf16 <= last.end_utf16 {
                last.end_utf16 = last.end_utf16.max(r.end_utf16);
                continue;
            }
        }
        merged.push(r);
    }
    merged
}

// ============================================================================
// 2. Safe Whitelisted Markdown Parser (Zero Raw HTML, Deterministic Node IDs)
// ============================================================================

struct NodeIdGen {
    block_ord: i64,
    next_seq: usize,
}

impl NodeIdGen {
    fn new(block_ord: i64) -> Self {
        Self {
            block_ord,
            next_seq: 0,
        }
    }

    fn next_id(&mut self) -> String {
        let id = format!("b{}:t{}", self.block_ord, self.next_seq);
        self.next_seq += 1;
        id
    }
}

/// Splits raw text into lines while keeping each line's exact ending (`\r\n`, `\n`, or `""`)
/// so UTF-16 highlight offsets stay exact even on CRLF inputs.
fn split_lines_preserving_endings(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            out.push(&raw[start..i + 2]);
            i += 2;
            start = i;
        } else if bytes[i] == b'\n' {
            out.push(&raw[start..i + 1]);
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        out.push(&raw[start..]);
    }
    out
}

fn strip_line_ending(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .or_else(|| line.strip_suffix('\r'))
        .unwrap_or(line)
}

/// Parses raw Markdown text into strictly whitelisted, XSS-proof `RenderElement`s.
///
/// Raw HTML (`<script>`, `<img onerror=...>`, `<svg>`, `<iframe>`, etc.) is NEVER parsed
/// as HTML and always emitted as literal plain text nodes.
pub fn parse_safe_markdown(block_ord: i64, raw: &str) -> Vec<RenderElement> {
    let mut id_gen = NodeIdGen::new(block_ord);
    let lines = split_lines_preserving_endings(raw);
    let mut elements = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let trimmed = strip_line_ending(lines[i]).trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // 1. Fenced code block (``` or ~~~)
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let fence_char = trimmed.as_bytes()[0] as char;
            let fence_len = trimmed.chars().take_while(|&c| c == fence_char).count();
            let lang_str = trimmed[fence_len..].trim();
            let language = (!lang_str.is_empty()).then(|| lang_str.to_string());
            i += 1;

            let mut code = String::new();
            while i < lines.len() {
                let inner_trim = strip_line_ending(lines[i]).trim();
                let is_close =
                    inner_trim.chars().all(|c| c == fence_char) && inner_trim.len() >= fence_len;
                if is_close {
                    i += 1;
                    break;
                }
                code.push_str(lines[i]);
                i += 1;
            }
            // Trim single trailing newline right before closing fence while keeping interior CRLF/LF.
            if code.ends_with("\r\n") {
                code.truncate(code.len() - 2);
            } else if code.ends_with('\n') {
                code.pop();
            }

            elements.push(RenderElement::CodeBlock {
                node_id: id_gen.next_id(),
                language,
                code,
            });
            continue;
        }

        // 2. Standalone remote image line `![alt](url)` -> static safe placeholder (zero network fetch!)
        if let Some((alt, host_hint)) = parse_standalone_image_line(trimmed) {
            elements.push(RenderElement::RemoteImagePlaceholder {
                node_id: id_gen.next_id(),
                alt,
                host_hint,
            });
            i += 1;
            continue;
        }

        // 3. Heading (`# `..`###### `)
        if let Some((level, rest)) = parse_heading_line(strip_line_ending(lines[i])) {
            let spans = parse_inline_spans(rest, &mut id_gen);
            elements.push(RenderElement::Heading { level, spans });
            i += 1;
            continue;
        }

        // 4. Markdown Table (header row + separator row `|---|---|`)
        if i + 1 < lines.len()
            && trimmed.contains('|')
            && is_table_separator(strip_line_ending(lines[i + 1]).trim())
        {
            let header_cells = split_table_cells(trimmed);
            let headers = header_cells
                .into_iter()
                .map(|c| parse_inline_spans(c, &mut id_gen))
                .collect();
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let row_trim = strip_line_ending(lines[i]).trim();
                if row_trim.is_empty() || !row_trim.contains('|') {
                    break;
                }
                let cells = split_table_cells(row_trim)
                    .into_iter()
                    .map(|c| parse_inline_spans(c, &mut id_gen))
                    .collect();
                rows.push(cells);
                i += 1;
            }
            elements.push(RenderElement::Table { headers, rows });
            continue;
        }

        // 5. Blockquote (`> `)
        if trimmed.starts_with('>') {
            let mut quote_text = String::new();
            while i < lines.len() {
                let line_clean = strip_line_ending(lines[i]);
                let t = line_clean.trim_start();
                if !t.starts_with('>') {
                    break;
                }
                let stripped = t
                    .strip_prefix("> ")
                    .or_else(|| t.strip_prefix('>'))
                    .unwrap_or(t);
                if !quote_text.is_empty() {
                    quote_text.push('\n');
                }
                quote_text.push_str(stripped);
                i += 1;
            }
            let spans = parse_inline_spans(&quote_text, &mut id_gen);
            elements.push(RenderElement::Blockquote { spans });
            continue;
        }

        // 6. Unordered or ordered list
        if let Some((ordered, _)) = parse_list_item_line(strip_line_ending(lines[i])) {
            let mut items = Vec::new();
            while i < lines.len() {
                let Some((item_ord, body)) = parse_list_item_line(strip_line_ending(lines[i]))
                else {
                    break;
                };
                if item_ord != ordered {
                    break;
                }
                items.push(parse_inline_spans(body, &mut id_gen));
                i += 1;
            }
            elements.push(RenderElement::List { ordered, items });
            continue;
        }

        // 7. Paragraph (collect contiguous lines until blank line or block starter)
        let mut para = String::new();
        while i < lines.len() {
            let cur_raw = lines[i];
            let cur_trim = strip_line_ending(cur_raw).trim();
            if cur_trim.is_empty() {
                break;
            }
            if !para.is_empty()
                && (cur_trim.starts_with("```")
                    || cur_trim.starts_with("~~~")
                    || cur_trim.starts_with('>')
                    || parse_heading_line(strip_line_ending(cur_raw)).is_some()
                    || parse_list_item_line(strip_line_ending(cur_raw)).is_some()
                    || parse_standalone_image_line(cur_trim).is_some()
                    || (i + 1 < lines.len()
                        && cur_trim.contains('|')
                        && is_table_separator(strip_line_ending(lines[i + 1]).trim())))
            {
                break;
            }
            para.push_str(cur_raw);
            i += 1;
        }
        // Strip final trailing line ending of paragraph while preserving interior CRLF/LF!
        if para.ends_with("\r\n") {
            para.truncate(para.len() - 2);
        } else if para.ends_with('\n') {
            para.pop();
        }
        let spans = parse_inline_spans(&para, &mut id_gen);
        elements.push(RenderElement::Paragraph { spans });
    }

    elements
}

fn parse_heading_line(line: &str) -> Option<(u8, &str)> {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = trimmed[hashes..].strip_prefix(' ')?;
    Some((hashes as u8, rest.trim_end()))
}

fn parse_list_item_line(line: &str) -> Option<(bool, &str)> {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
    {
        return Some((false, rest));
    }
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && digits <= 6 {
        if let Some(rest) = trimmed[digits..].strip_prefix(". ") {
            return Some((true, rest));
        }
    }
    None
}

fn is_table_separator(line: &str) -> bool {
    if !line.contains('|') || !line.contains('-') {
        return false;
    }
    let cells = split_table_cells(line);
    !cells.is_empty()
        && cells.iter().all(|c| {
            let t = c.trim();
            !t.is_empty() && t.bytes().all(|b| matches!(b, b'-' | b':')) && t.contains('-')
        })
}

fn split_table_cells(line: &str) -> Vec<&str> {
    let trimmed = line.trim();
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed)
        .strip_suffix('|')
        .unwrap_or(trimmed.strip_prefix('|').unwrap_or(trimmed));
    inner.split('|').map(str::trim).collect()
}

fn parse_standalone_image_line(trimmed: &str) -> Option<(String, Option<String>)> {
    let rest = trimmed.strip_prefix("![")?;
    let close_bracket = rest.find("](")?;
    let alt = &rest[..close_bracket];
    let after = &rest[close_bracket + 2..];
    let url = after.strip_suffix(')')?;
    if url.contains(')') {
        return None;
    }
    let host_hint = extract_url_host_hint(url);
    Some((alt.to_string(), host_hint))
}

fn extract_url_host_hint(url: &str) -> Option<String> {
    let clean = adapters::sanitize_source_url(Some(url))?;
    let after_scheme = clean
        .strip_prefix("https://")
        .or_else(|| clean.strip_prefix("http://"))?;
    let host = after_scheme.split(['/', '?', '#']).next()?;
    (!host.is_empty()).then(|| host.to_string())
}

/// Safe linear-time inline Markdown parser (`code`, `**bold**`, `*em*`, `[link](url)`, `![img](url)`).
fn parse_inline_spans(text: &str, id_gen: &mut NodeIdGen) -> Vec<RenderTextSpan> {
    let mut spans: Vec<RenderTextSpan> = Vec::new();
    let mut plain_buf = String::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;

    let flush_plain = |buf: &mut String, out: &mut Vec<RenderTextSpan>, gen: &mut NodeIdGen| {
        if !buf.is_empty() {
            out.push(RenderTextSpan {
                node_id: gen.next_id(),
                text: std::mem::take(buf),
                style: InlineStyle::Plain,
                href: None,
            });
        }
    };

    while i < bytes.len() {
        // 1. Inline code: `...`
        if bytes[i] == b'`' {
            if let Some(rel_end) = text[i + 1..].find('`') {
                if rel_end > 0 {
                    flush_plain(&mut plain_buf, &mut spans, id_gen);
                    spans.push(RenderTextSpan {
                        node_id: id_gen.next_id(),
                        text: text[i + 1..i + 1 + rel_end].to_string(),
                        style: InlineStyle::Code,
                        href: None,
                    });
                    i += rel_end + 2;
                    continue;
                }
            }
        }

        // 2. Bold: **...** or __...__
        if i + 1 < bytes.len()
            && ((bytes[i] == b'*' && bytes[i + 1] == b'*')
                || (bytes[i] == b'_' && bytes[i + 1] == b'_'))
        {
            let delim = &text[i..i + 2];
            if let Some(rel_end) = text[i + 2..].find(delim) {
                if rel_end > 0 && !text[i + 2..i + 2 + rel_end].contains('\n') {
                    flush_plain(&mut plain_buf, &mut spans, id_gen);
                    spans.push(RenderTextSpan {
                        node_id: id_gen.next_id(),
                        text: text[i + 2..i + 2 + rel_end].to_string(),
                        style: InlineStyle::Strong,
                        href: None,
                    });
                    i += rel_end + 4;
                    continue;
                }
            }
        }

        // 3. Emphasis: *...*
        if bytes[i] == b'*' {
            if let Some(rel_end) = text[i + 1..].find('*') {
                if rel_end > 0 && !text[i + 1..i + 1 + rel_end].contains('\n') {
                    flush_plain(&mut plain_buf, &mut spans, id_gen);
                    spans.push(RenderTextSpan {
                        node_id: id_gen.next_id(),
                        text: text[i + 1..i + 1 + rel_end].to_string(),
                        style: InlineStyle::Emphasis,
                        href: None,
                    });
                    i += rel_end + 2;
                    continue;
                }
            }
        }

        // 4. Inline image: ![alt](url) -> static placeholder text, NEVER remote fetch!
        if i + 1 < bytes.len() && bytes[i] == b'!' && bytes[i + 1] == b'[' {
            if let Some(rel_mid) = text[i + 2..].find("](") {
                let after_mid = i + 2 + rel_mid + 2;
                if let Some(rel_end) = text[after_mid..].find(')') {
                    let alt = &text[i + 2..i + 2 + rel_mid];
                    flush_plain(&mut plain_buf, &mut spans, id_gen);
                    let placeholder = if alt.is_empty() {
                        "[远程图片占位]".to_string()
                    } else {
                        format!("[远程图片占位: {alt}]")
                    };
                    spans.push(RenderTextSpan {
                        node_id: id_gen.next_id(),
                        text: placeholder,
                        style: InlineStyle::Plain,
                        href: None,
                    });
                    i = after_mid + rel_end + 1;
                    continue;
                }
            }
        }

        // 5. Link: [label](url) -> validated http/https href only; javascript:/data:/file: stripped!
        if bytes[i] == b'[' {
            if let Some(rel_mid) = text[i + 1..].find("](") {
                let after_mid = i + 1 + rel_mid + 2;
                if let Some(rel_end) = text[after_mid..].find(')') {
                    let label = &text[i + 1..i + 1 + rel_mid];
                    let raw_url = &text[after_mid..after_mid + rel_end];
                    if !label.is_empty() && !label.contains('\n') {
                        flush_plain(&mut plain_buf, &mut spans, id_gen);
                        spans.push(RenderTextSpan {
                            node_id: id_gen.next_id(),
                            text: label.to_string(),
                            style: InlineStyle::Plain,
                            href: adapters::sanitize_source_url(Some(raw_url)),
                        });
                        i = after_mid + rel_end + 1;
                        continue;
                    }
                }
            }
        }

        // Default: consume next UTF-8 character as plain literal text (neutralizes raw HTML!).
        let ch = text[i..].chars().next().expect("valid utf8 boundary");
        plain_buf.push(ch);
        i += ch.len_utf8();
    }

    flush_plain(&mut plain_buf, &mut spans, id_gen);
    if spans.is_empty() {
        spans.push(RenderTextSpan {
            node_id: id_gen.next_id(),
            text: String::new(),
            style: InlineStyle::Plain,
            href: None,
        });
    }
    spans
}

fn extract_visible_segments<'a>(elements: &'a [RenderElement]) -> Vec<VisibleSegment<'a>> {
    let mut segs = Vec::new();
    for el in elements {
        match el {
            RenderElement::Paragraph { spans }
            | RenderElement::Heading { spans, .. }
            | RenderElement::Blockquote { spans } => {
                segs.push(VisibleSegment {
                    spans: spans
                        .iter()
                        .map(|s| (s.node_id.as_str(), s.text.as_str()))
                        .collect(),
                });
            }
            RenderElement::CodeBlock { node_id, code, .. } => {
                segs.push(VisibleSegment {
                    spans: vec![(node_id.as_str(), code.as_str())],
                });
            }
            RenderElement::List { items, .. } => {
                for item in items {
                    segs.push(VisibleSegment {
                        spans: item
                            .iter()
                            .map(|s| (s.node_id.as_str(), s.text.as_str()))
                            .collect(),
                    });
                }
            }
            RenderElement::Table { headers, rows } => {
                for cell in headers {
                    segs.push(VisibleSegment {
                        spans: cell
                            .iter()
                            .map(|s| (s.node_id.as_str(), s.text.as_str()))
                            .collect(),
                    });
                }
                for row in rows {
                    for cell in row {
                        segs.push(VisibleSegment {
                            spans: cell
                                .iter()
                                .map(|s| (s.node_id.as_str(), s.text.as_str()))
                                .collect(),
                        });
                    }
                }
            }
            RenderElement::RemoteImagePlaceholder { node_id, alt, .. } => {
                if !alt.is_empty() {
                    segs.push(VisibleSegment {
                        spans: vec![(node_id.as_str(), alt.as_str())],
                    });
                }
            }
        }
    }
    segs
}

fn build_block_elements(
    ord: i64,
    kind: &str,
    language: Option<&str>,
    body: &str,
) -> Vec<RenderElement> {
    if kind == "code" {
        return vec![RenderElement::CodeBlock {
            node_id: format!("b{ord}:t0"),
            language: language.map(ToOwned::to_owned),
            code: body.to_string(),
        }];
    }
    if kind == "artifact" && language.is_some() {
        return vec![RenderElement::CodeBlock {
            node_id: format!("b{ord}:t0"),
            language: language.map(ToOwned::to_owned),
            code: body.to_string(),
        }];
    }
    parse_safe_markdown(ord, body)
}

// ============================================================================
// 3. Alphanumeric-Only FTS5 Tokenizer & Whitelisted Query Compiler
// ============================================================================

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn is_prose_delimiter(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '(' | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '"'
                | '\''
                | '`'
                | ','
                | ';'
                | '?'
                | '!'
                | '<'
                | '>'
                | '='
                | '|'
                | '。'
                | '，'
                | '、'
                | '：'
                | '；'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '？'
                | '！'
                | '—'
                | '…'
        )
}

fn is_code_symbol(ch: char) -> bool {
    matches!(
        ch,
        '+' | '#' | '_' | '.' | '/' | '\\' | ':' | '-' | '$' | '@'
    )
}

/// Splits camelCase / PascalCase / acronym ASCII identifiers into lowercase subwords.
fn split_camel_subwords(word: &str) -> Vec<String> {
    let chars: Vec<char> = word.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    for i in 1..chars.len() {
        let prev = chars[i - 1];
        let cur = chars[i];
        let next = chars.get(i + 1).copied();
        let split_here = (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
            || (prev.is_ascii_uppercase()
                && cur.is_ascii_uppercase()
                && next.is_some_and(|n| n.is_ascii_lowercase()));
        if split_here {
            let sub: String = chars[start..i].iter().collect();
            parts.push(sub.to_ascii_lowercase());
            start = i;
        }
    }
    if start < chars.len() {
        let sub: String = chars[start..].iter().collect();
        parts.push(sub.to_ascii_lowercase());
    }
    parts
}

fn emit_alnum_word_tokens(raw_word: &str, out: &mut Vec<String>, emit_subwords: bool) {
    let nfc: String = raw_word.nfc().collect();
    let lower = nfc.to_lowercase();
    if lower.is_empty() {
        return;
    }
    if lower.bytes().all(|b| b.is_ascii_alphanumeric()) {
        out.push(format!("w{lower}"));
        if emit_subwords {
            let subs = split_camel_subwords(&nfc);
            if subs.len() > 1 {
                for sub in subs {
                    if !sub.is_empty() && sub != lower {
                        out.push(format!("w{sub}"));
                    }
                }
            }
        }
    } else {
        out.push(format!("u{}", hex_encode(lower.as_bytes())));
    }
}

/// Tokenizes raw visible text segments into alphanumeric-only, class-prefixed FTS5 tokens.
///
/// Used identically for both FTS5 indexing and FTS5 `secure-delete` reconstruction.
pub fn tokenize_segments_for_fts(segments: &[&str]) -> String {
    let mut tokens: Vec<String> = Vec::new();
    for seg in segments {
        tokenize_one_text(seg, true, &mut tokens);
    }
    tokens.join(" ")
}

fn tokenize_one_text(raw: &str, emit_subwords: bool, out: &mut Vec<String>) {
    let unified = raw.replace("\r\n", "\n").replace('\r', "\n");
    let nfc: String = unified.nfc().collect();
    let chars: Vec<char> = nfc.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];

        // 1. Contiguous CJK run -> overlapping 2-char bigrams `cb<hex1>z<hex2>`
        if is_cjk_char(ch) {
            let start = i;
            while i < chars.len() && is_cjk_char(chars[i]) {
                i += 1;
            }
            let run = &chars[start..i];
            if run.len() >= 2 {
                for pair in run.windows(2) {
                    out.push(format!("cb{:x}z{:x}", pair[0] as u32, pair[1] as u32));
                }
            }
            continue;
        }

        // 2. Emoji cluster -> `em<hex>`
        if is_emoji_base(ch) || is_regional_indicator(ch) {
            let start = i;
            i += 1;
            if is_regional_indicator(ch) && i < chars.len() && is_regional_indicator(chars[i]) {
                i += 1;
            } else {
                loop {
                    while i < chars.len() && is_extending_mark(chars[i]) {
                        i += 1;
                    }
                    if i < chars.len() && chars[i] == '\u{200D}' {
                        i += 1;
                        if i < chars.len() {
                            i += 1;
                            continue;
                        }
                    }
                    break;
                }
            }
            let cluster: String = chars[start..i].iter().collect();
            out.push(format!("em{}", hex_encode(cluster.as_bytes())));
            continue;
        }

        // 3. Word / code / path / symbol-bearing run (`C++`, `C#`, `foo_bar`, `src/ingest.rs`, `parseJson`)
        if ch.is_alphanumeric() || is_code_symbol(ch) {
            let start = i;
            while i < chars.len()
                && !is_cjk_char(chars[i])
                && !is_prose_delimiter(chars[i])
                && !is_emoji_base(chars[i])
                && !is_regional_indicator(chars[i])
                && (chars[i].is_alphanumeric() || is_code_symbol(chars[i]))
            {
                i += 1;
            }
            let mut run: String = chars[start..i].iter().collect();
            // Strip trailing prose period/colon (`"Use SQLite."`, `"C++."`) while keeping `.gitignore` or `C++`.
            while (run.ends_with('.') || run.ends_with(':'))
                && run.len() > 1
                && !run.ends_with("::")
            {
                run.pop();
            }
            if run.is_empty() {
                continue;
            }

            let has_alnum = run.chars().any(char::is_alphanumeric);
            let has_sym = run.chars().any(|c| !c.is_alphanumeric());

            if !has_alnum {
                // Pure symbol token like `::` or `->` — handled by controlled scan if queried alone.
                continue;
            }

            if has_sym {
                let lower = run.to_lowercase();
                out.push(format!("sym{}", hex_encode(lower.as_bytes())));
                // Also index `c++` prefix inside `c++20` (alpha + symbol suffix before digits).
                if emit_subwords {
                    if let Some(trimmed_digits) = strip_trailing_digits_after_symbol(&lower) {
                        out.push(format!("sym{}", hex_encode(trimmed_digits.as_bytes())));
                    }
                    // Emit `sym` tokens for contiguous symbol-bearing subsequences so a
                    // sub-segment query hits: `search_archive` inside
                    // `cq_core::search_archive`, `ingest.rs` inside `src/ingest.rs`.
                    // Query-side tokenization emits only the whole-term `sym` token,
                    // so the index must contain every such subsequence. Bounded:
                    // runs with many parts only get the whole-run token above.
                    let mut parts: Vec<String> = Vec::new();
                    let mut part = String::new();
                    let mut part_is_alnum: Option<bool> = None;
                    for c in run.chars() {
                        let is_alnum = c.is_alphanumeric();
                        if part_is_alnum == Some(is_alnum) {
                            part.push(c);
                        } else {
                            if !part.is_empty() {
                                parts.push(std::mem::take(&mut part));
                            }
                            part.push(c);
                            part_is_alnum = Some(is_alnum);
                        }
                    }
                    if !part.is_empty() {
                        parts.push(part);
                    }
                    // Sliding window of at most 13 parts over the whole run,
                    // so deep paths (parts > 13) still index their filename
                    // tail (and any 13-part window), bounded O(n * 13).
                    // Subsequences may start/end on a symbol part
                    // (`::search_archive`, `search_archive::`) but must
                    // contain both an alnum and a symbol part.
                    for start in 0..parts.len() {
                        let mut sub = String::new();
                        let mut has_alnum = false;
                        let mut has_symbol = false;
                        for part in parts[start..].iter().take(13) {
                            sub.push_str(part);
                            if part.chars().next().is_some_and(char::is_alphanumeric) {
                                has_alnum = true;
                            } else {
                                has_symbol = true;
                            }
                            if has_alnum && has_symbol {
                                let sub_lower = sub.to_lowercase();
                                if sub_lower != lower {
                                    out.push(format!("sym{}", hex_encode(sub_lower.as_bytes())));
                                }
                            }
                        }
                    }
                    // Emit alphanumeric subwords across `_`, `.`, `/`, `:`, `-`, `+`, `#`
                    let mut cur = String::new();
                    for c in run.chars() {
                        if c.is_alphanumeric() {
                            cur.push(c);
                        } else if !cur.is_empty() {
                            emit_alnum_word_tokens(&cur, out, true);
                            cur.clear();
                        }
                    }
                    if !cur.is_empty() {
                        emit_alnum_word_tokens(&cur, out, true);
                    }
                }
            } else {
                emit_alnum_word_tokens(&run, out, emit_subwords);
            }
            continue;
        }

        i += 1;
    }
}

fn strip_trailing_digits_after_symbol(lower: &str) -> Option<&str> {
    let trimmed = lower.trim_end_matches(|c: char| c.is_ascii_digit());
    if trimmed.len() < lower.len()
        && trimmed.len() >= 2
        && trimmed.chars().any(char::is_alphanumeric)
        && trimmed.chars().last().is_some_and(is_code_symbol)
    {
        Some(trimmed)
    } else {
        None
    }
}

type SearchableBlockTuple = (i64, String, Option<String>, Option<String>);

#[derive(Debug, Clone)]
struct CompiledTerm {
    norm_text: String,
}

#[derive(Debug, Clone)]
struct CompiledQuery {
    full_norm: String,
    terms: Vec<CompiledTerm>,
    fts_match_expr: Option<String>,
}

fn compile_query(raw: &str) -> Result<CompiledQuery, CoreError> {
    if raw.chars().count() > MAX_QUERY_SCALARS {
        return Err(CoreError::QueryLimitExceeded(
            "query exceeds 512 Unicode scalar values",
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(CompiledQuery {
            full_norm: String::new(),
            terms: Vec::new(),
            fts_match_expr: None,
        });
    }

    let mut raw_terms: Vec<(String, bool)> = Vec::new();
    let chars: Vec<char> = trimmed.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        if chars[i] == '"' {
            i += 1;
            let start = i;
            while i < chars.len() && chars[i] != '"' {
                i += 1;
            }
            let phrase: String = chars[start..i].iter().collect();
            if i < chars.len() && chars[i] == '"' {
                i += 1;
            }
            let p_trim = phrase.trim();
            if !p_trim.is_empty() {
                raw_terms.push((p_trim.to_string(), true));
            }
        } else {
            let start = i;
            while i < chars.len() && !chars[i].is_whitespace() && chars[i] != '"' {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if !word.is_empty() {
                raw_terms.push((word, false));
            }
        }
    }

    if raw_terms.len() > MAX_COMPILED_TERMS {
        return Err(CoreError::QueryLimitExceeded(
            "query exceeds 128 compiled terms",
        ));
    }

    let mut compiled_terms = Vec::with_capacity(raw_terms.len());
    let mut all_fts_atoms: Vec<String> = Vec::new();
    let mut seen_atoms: HashSet<String> = HashSet::new();

    for (raw_term, _is_phrase) in raw_terms {
        let norm_text = normalize_text(&raw_term);
        let mut fts_tokens = Vec::new();
        tokenize_one_text(&raw_term, false, &mut fts_tokens);
        for tok in &fts_tokens {
            if seen_atoms.insert(tok.clone()) {
                all_fts_atoms.push(tok.clone());
            }
        }
        compiled_terms.push(CompiledTerm { norm_text });
    }

    if all_fts_atoms.len() > MAX_COMPILED_TERMS {
        return Err(CoreError::QueryLimitExceeded(
            "compiled FTS tokens exceed 128 limit",
        ));
    }

    let fts_match_expr = if all_fts_atoms.is_empty() {
        None
    } else {
        // Strictly whitelisted alphanumeric atoms joined by AND (zero raw FTS syntax injection!).
        Some(all_fts_atoms.join(" AND "))
    };

    Ok(CompiledQuery {
        full_norm: normalize_text(trimmed.trim_matches('"')),
        terms: compiled_terms,
        fts_match_expr,
    })
}

fn tokenize_blocks_for_fts(blocks: &[CanonicalBlock]) -> (bool, String) {
    let mut visible_strings: Vec<String> = Vec::new();
    let mut has_searchable_content = false;

    for (ord, block) in blocks.iter().enumerate() {
        if !block.searchable {
            continue;
        }
        let Some(ref body) = block.body else {
            continue;
        };
        if body.trim().is_empty() {
            continue;
        }
        has_searchable_content = true;
        let elements =
            build_block_elements(ord as i64, &block.kind, block.language.as_deref(), body);
        let segs = extract_visible_segments(&elements);
        for seg in segs {
            let joined: String = seg.spans.iter().map(|(_, t)| *t).collect();
            if !joined.is_empty() {
                visible_strings.push(joined);
            }
        }
    }

    if !has_searchable_content {
        return (false, String::new());
    }
    let refs: Vec<&str> = visible_strings.iter().map(String::as_str).collect();
    (true, tokenize_segments_for_fts(&refs))
}

fn tokenize_stored_blocks_for_fts(rows: &[SearchableBlockTuple]) -> (bool, String) {
    let mut visible_strings: Vec<String> = Vec::new();
    let mut has_searchable_content = false;

    for (ord, kind, lang, body_opt) in rows {
        let Some(ref body) = body_opt else {
            continue;
        };
        if body.trim().is_empty() {
            continue;
        }
        has_searchable_content = true;
        let elements = build_block_elements(*ord, kind, lang.as_deref(), body);
        let segs = extract_visible_segments(&elements);
        for seg in segs {
            let joined: String = seg.spans.iter().map(|(_, t)| *t).collect();
            if !joined.is_empty() {
                visible_strings.push(joined);
            }
        }
    }

    if !has_searchable_content {
        return (false, String::new());
    }
    let refs: Vec<&str> = visible_strings.iter().map(String::as_str).collect();
    (true, tokenize_segments_for_fts(&refs))
}

// ============================================================================
// 4. Transactional Traditional Contentless FTS5 + `secure-delete` Maintenance
// ============================================================================

pub(crate) fn index_conversation_title_tx(
    tx: &Transaction<'_>,
    conv_id: &str,
    title: &str,
) -> Result<(), CoreError> {
    if title.trim().is_empty() {
        return Ok(());
    }
    let tokens = tokenize_segments_for_fts(&[title]);
    tx.execute(
        "INSERT INTO search_docs(conv, rev) VALUES (?1, NULL)",
        params![conv_id],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "insert_title_search_doc"))?;
    let rowid = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO search_fts(rowid, tokens) VALUES (?1, ?2)",
        params![rowid, &tokens],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "insert_title_fts"))?;
    touch_index_metadata_tx(tx)
}

pub(crate) fn reindex_conversation_title_tx(
    tx: &Transaction<'_>,
    conv_id: &str,
    old_title: &str,
    new_title: &str,
) -> Result<(), CoreError> {
    // Only update if user has not set a custom local_title override.
    let local_title: Option<String> = tx
        .query_row(
            "SELECT local_title FROM conversation_user_state WHERE conv = ?1",
            params![conv_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| CoreError::from_sqlite(&e, "check_local_title_for_fts"))?
        .flatten();
    if local_title.is_some() {
        return Ok(());
    }

    let existing_rowid: Option<i64> = tx
        .query_row(
            "SELECT rowid FROM search_docs WHERE conv = ?1 AND rev IS NULL",
            params![conv_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| CoreError::from_sqlite(&e, "lookup_title_search_doc"))?;

    if let Some(rowid) = existing_rowid {
        let old_tokens = tokenize_segments_for_fts(&[old_title]);
        tx.execute(
            "INSERT INTO search_fts(search_fts, rowid, tokens) VALUES('delete', ?1, ?2)",
            params![rowid, &old_tokens],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "fts_delete_old_title"))?;
        tx.execute("DELETE FROM search_docs WHERE rowid = ?1", params![rowid])
            .map_err(|e| CoreError::from_sqlite(&e, "delete_old_title_search_doc"))?;
        // SQLite 3.46 FTS5 content='' + secure-delete requires segment compaction after delete
        // so `integrity-check` and `PRAGMA integrity_check` remain cleanly valid.
        tx.execute("INSERT INTO search_fts(search_fts) VALUES('optimize')", [])
            .map_err(|e| CoreError::from_sqlite(&e, "fts_optimize_after_title_delete"))?;
    }

    index_conversation_title_tx(tx, conv_id, new_title)
}

pub(crate) fn index_revision_tx(
    tx: &Transaction<'_>,
    conv_id: &str,
    rev_id: &str,
    blocks: &[CanonicalBlock],
) -> Result<(), CoreError> {
    let (has_content, tokens) = tokenize_blocks_for_fts(blocks);
    if !has_content {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO search_docs(conv, rev) VALUES (?1, ?2)",
        params![conv_id, rev_id],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "insert_rev_search_doc"))?;
    let rowid = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO search_fts(rowid, tokens) VALUES (?1, ?2)",
        params![rowid, &tokens],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "insert_rev_fts"))?;
    touch_index_metadata_tx(tx)
}

pub(crate) fn delete_revision_from_fts_tx(
    tx: &Transaction<'_>,
    rev_id: &str,
) -> Result<(), CoreError> {
    if delete_revision_from_fts_inner_tx(tx, rev_id)? {
        tx.execute("INSERT INTO search_fts(search_fts) VALUES('optimize')", [])
            .map_err(|e| CoreError::from_sqlite(&e, "fts_optimize_after_rev_delete"))?;
    }
    Ok(())
}

fn delete_revision_from_fts_inner_tx(
    tx: &Transaction<'_>,
    rev_id: &str,
) -> Result<bool, CoreError> {
    let existing_rowid: Option<i64> = tx
        .query_row(
            "SELECT rowid FROM search_docs WHERE rev = ?1",
            params![rev_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| CoreError::from_sqlite(&e, "lookup_rev_search_doc"))?;

    let Some(rowid) = existing_rowid else {
        return Ok(false);
    };

    let old_blocks = load_searchable_blocks_tx(tx, rev_id)?;
    let (_, old_tokens) = tokenize_stored_blocks_for_fts(&old_blocks);
    tx.execute(
        "INSERT INTO search_fts(search_fts, rowid, tokens) VALUES('delete', ?1, ?2)",
        params![rowid, &old_tokens],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "fts_delete_old_rev"))?;
    tx.execute("DELETE FROM search_docs WHERE rowid = ?1", params![rowid])
        .map_err(|e| CoreError::from_sqlite(&e, "delete_old_rev_search_doc"))?;
    touch_index_metadata_tx(tx)?;
    Ok(true)
}

pub(crate) fn delete_conversation_from_fts_tx(
    tx: &Transaction<'_>,
    conv_id: &str,
) -> Result<(), CoreError> {
    let mut deleted_any = false;

    // 1. Delete title doc from FTS5 with exact reconstructed title tokens.
    let title_doc: Option<(i64, String)> = tx
        .query_row(
            "SELECT sd.rowid, COALESCE(us.local_title, c.title)
             FROM search_docs sd
             JOIN conversations c ON c.id = sd.conv
             LEFT JOIN conversation_user_state us ON us.conv = c.id
             WHERE sd.conv = ?1 AND sd.rev IS NULL",
            params![conv_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| CoreError::from_sqlite(&e, "lookup_conv_title_fts_delete"))?;

    if let Some((rowid, effective_title)) = title_doc {
        let old_tokens = tokenize_segments_for_fts(&[effective_title.as_str()]);
        tx.execute(
            "INSERT INTO search_fts(search_fts, rowid, tokens) VALUES('delete', ?1, ?2)",
            params![rowid, &old_tokens],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "fts_delete_conv_title"))?;
        tx.execute("DELETE FROM search_docs WHERE rowid = ?1", params![rowid])
            .map_err(|e| CoreError::from_sqlite(&e, "delete_conv_title_doc"))?;
        deleted_any = true;
    }

    // 2. Delete all revision docs belonging to this conversation from FTS5.
    let rev_ids: Vec<String> = {
        let mut stmt = tx
            .prepare("SELECT rev FROM search_docs WHERE conv = ?1 AND rev IS NOT NULL")
            .map_err(|e| CoreError::from_sqlite(&e, "prepare_conv_rev_fts_delete"))?;
        let rows = stmt
            .query_map(params![conv_id], |r| r.get::<_, String>(0))
            .map_err(|e| CoreError::from_sqlite(&e, "query_conv_rev_fts_delete"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::from_sqlite(&e, "collect_conv_rev_fts_delete"))?
    };

    for rev_id in rev_ids {
        if delete_revision_from_fts_inner_tx(tx, &rev_id)? {
            deleted_any = true;
        }
    }

    if deleted_any {
        // Compact FTS5 inverted index segments once per conversation delete so SQLite 3.46
        // contentless secure-delete drops empty term nodes and keeps `integrity-check` clean.
        tx.execute("INSERT INTO search_fts(search_fts) VALUES('optimize')", [])
            .map_err(|e| CoreError::from_sqlite(&e, "fts_optimize_after_conv_delete"))?;
    }

    Ok(())
}

fn load_searchable_blocks_tx(
    tx: &Transaction<'_>,
    rev_id: &str,
) -> Result<Vec<SearchableBlockTuple>, CoreError> {
    let mut stmt = tx
        .prepare(
            "SELECT ord, kind, language, body
             FROM content_blocks
             WHERE rev = ?1 AND searchable = 1
             ORDER BY ord ASC",
        )
        .map_err(|e| CoreError::from_sqlite(&e, "prepare_load_searchable_blocks"))?;
    let rows = stmt
        .query_map(params![rev_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .map_err(|e| CoreError::from_sqlite(&e, "query_load_searchable_blocks"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| CoreError::from_sqlite(&e, "collect_load_searchable_blocks"))
}

fn load_searchable_blocks_conn(
    conn: &rusqlite::Connection,
    rev_id: &str,
) -> Result<Vec<SearchableBlockTuple>, CoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT ord, kind, language, body
             FROM content_blocks
             WHERE rev = ?1 AND searchable = 1
             ORDER BY ord ASC",
        )
        .map_err(|e| CoreError::from_sqlite(&e, "prepare_load_searchable_blocks_conn"))?;
    let rows = stmt
        .query_map(params![rev_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .map_err(|e| CoreError::from_sqlite(&e, "query_load_searchable_blocks_conn"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| CoreError::from_sqlite(&e, "collect_load_searchable_blocks_conn"))
}

pub(crate) fn touch_index_metadata_tx(tx: &Transaction<'_>) -> Result<(), CoreError> {
    tx.execute(
        "UPDATE index_metadata SET last_indexed_at = ?1 WHERE id = 1",
        params![Utc::now().timestamp_millis()],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "touch_index_metadata"))?;
    Ok(())
}

/// Rebuilds the entire contentless FTS5 index cleanly on any open writable connection
/// (shared by live `Vault::rebuild_search_index` and isolated restore staging).
pub(crate) fn rebuild_search_index_on_conn(
    conn: &mut rusqlite::Connection,
) -> Result<usize, CoreError> {
    rebuild_search_index_on_conn_inner(conn, None)
}

fn rebuild_search_index_on_conn_inner(
    conn: &mut rusqlite::Connection,
    fail_after_docs: Option<usize>,
) -> Result<usize, CoreError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| CoreError::from_sqlite(&e, "begin_rebuild_fts_tx"))?;

    tx.execute(
        "INSERT INTO search_fts(search_fts, rank) VALUES('secure-delete', 1)",
        [],
    )
    .map_err(|_| CoreError::Fts5Unavailable("fts5 secure-delete unsupported"))?;
    tx.execute(
        "INSERT INTO search_fts(search_fts) VALUES('delete-all')",
        [],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "fts_delete_all"))?;
    tx.execute("DELETE FROM search_docs", [])
        .map_err(|e| CoreError::from_sqlite(&e, "clear_search_docs"))?;

    let convs: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT c.id, COALESCE(us.local_title, c.title)
                 FROM conversations c
                 LEFT JOIN conversation_user_state us ON us.conv = c.id
                 WHERE us.deleted_at IS NULL
                 ORDER BY c.id ASC",
            )
            .map_err(|e| CoreError::from_sqlite(&e, "prepare_rebuild_titles"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| CoreError::from_sqlite(&e, "query_rebuild_titles"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::from_sqlite(&e, "collect_rebuild_titles"))?
    };

    let mut indexed_docs = 0usize;
    for (conv_id, title) in &convs {
        if !title.trim().is_empty() {
            if fail_after_docs.is_some_and(|limit| indexed_docs >= limit) {
                return Err(CoreError::Io {
                    kind: std::io::ErrorKind::Interrupted,
                    context: "simulated_rebuild_interrupt",
                });
            }
            index_conversation_title_tx(&tx, conv_id, title)?;
            indexed_docs += 1;
        }
    }

    let revs: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT m.conv, r.id
                 FROM message_revisions r
                 JOIN messages m ON m.id = r.msg
                 JOIN conversations c ON c.id = m.conv
                 LEFT JOIN conversation_user_state us ON us.conv = c.id
                 WHERE r.state = 'current'
                   AND m.structural = 0
                   AND us.deleted_at IS NULL
                 ORDER BY m.conv ASC, r.id ASC",
            )
            .map_err(|e| CoreError::from_sqlite(&e, "prepare_rebuild_revs"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| CoreError::from_sqlite(&e, "query_rebuild_revs"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::from_sqlite(&e, "collect_rebuild_revs"))?
    };

    for (conv_id, rev_id) in revs {
        let stored = load_searchable_blocks_tx(&tx, &rev_id)?;
        let (has_content, tokens) = tokenize_stored_blocks_for_fts(&stored);
        if has_content {
            if fail_after_docs.is_some_and(|limit| indexed_docs >= limit) {
                return Err(CoreError::Io {
                    kind: std::io::ErrorKind::Interrupted,
                    context: "simulated_rebuild_interrupt",
                });
            }
            tx.execute(
                "INSERT INTO search_docs(conv, rev) VALUES (?1, ?2)",
                params![&conv_id, &rev_id],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "rebuild_insert_rev_doc"))?;
            let rowid = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO search_fts(rowid, tokens) VALUES (?1, ?2)",
                params![rowid, &tokens],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "rebuild_insert_rev_fts"))?;
            indexed_docs += 1;
        }
    }

    tx.execute(
        "INSERT INTO search_fts(search_fts) VALUES('integrity-check')",
        [],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "fts_integrity_check"))?;

    tx.execute(
        "UPDATE index_metadata
         SET index_version = ?1, tokenizer_version = ?2, normalization_version = ?3,
             last_indexed_at = ?4, status = 'ready'
         WHERE id = 1",
        params![
            CURRENT_INDEX_VERSION,
            CURRENT_TOKENIZER_VERSION,
            CURRENT_NORMALIZATION_VERSION,
            Utc::now().timestamp_millis()
        ],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "update_rebuilt_index_meta"))?;

    tx.commit()
        .map_err(|e| CoreError::from_sqlite(&e, "commit_rebuild_fts_tx"))?;

    Ok(indexed_docs)
}

// ============================================================================
// 5. Demo Scope Tracking & Search Generation Fingerprinting
// ============================================================================

pub(crate) fn load_demo_scope_ids(
    conn: &rusqlite::Connection,
) -> Result<HashSet<String>, CoreError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM vault_meta WHERE key = ?1",
            params![DEMO_META_KEY],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| CoreError::from_sqlite(&e, "read_demo_scope_ids"))?;
    let Some(json_str) = raw else {
        return Ok(HashSet::new());
    };
    let ids: Vec<String> = serde_json::from_str(&json_str)
        .map_err(|_| CoreError::InvalidInput("corrupt demo_scope_ids metadata"))?;
    Ok(ids.into_iter().collect())
}

/// Retired demo deletion markers grouped by original scope id:
/// (scope, platform, tags). Platform is `None` only for legacy entries
/// written before platform tracking; those are never subset-cleared.
pub(crate) type RetiredDemoMarkers = Vec<(String, Option<String>, HashSet<Vec<u8>>)>;

/// Loads retired demo deletion markers grouped by their original scope id.
pub(crate) fn load_demo_retired_markers(
    conn: &rusqlite::Connection,
) -> Result<RetiredDemoMarkers, CoreError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM vault_meta WHERE key = ?1",
            params![DEMO_RETIRED_MARKERS_META_KEY],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| CoreError::from_sqlite(&e, "read_demo_retired_markers"))?;
    let Some(json_str) = raw else {
        return Ok(Vec::new());
    };
    let entries: Vec<serde_json::Value> = serde_json::from_str(&json_str)
        .map_err(|_| CoreError::InvalidInput("corrupt demo retired deletion markers"))?;
    let mut grouped: RetiredDemoMarkers = Vec::new();
    for entry in entries {
        let (Some(scope), Some(tag_hex)) = (
            entry.get("scope").and_then(|v| v.as_str()),
            entry.get("tag").and_then(|v| v.as_str()),
        ) else {
            return Err(CoreError::InvalidInput(
                "corrupt demo retired deletion marker entry",
            ));
        };
        let platform = match entry.get("platform") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => Some(
                v.as_str()
                    .ok_or(CoreError::InvalidInput(
                        "corrupt demo retired deletion marker platform",
                    ))?
                    .to_string(),
            ),
        };
        let tag = hex_decode(tag_hex).ok_or(CoreError::InvalidInput(
            "corrupt demo retired deletion marker tag",
        ))?;
        if let Some((_, _, tags)) = grouped
            .iter_mut()
            .find(|(sc, pf, _)| sc == scope && *pf == platform)
        {
            tags.insert(tag);
        } else {
            grouped.push((scope.to_string(), platform, HashSet::from([tag])));
        }
    }
    Ok(grouped)
}

/// Persists retired demo markers (deletes the meta key when empty).
pub(crate) fn save_demo_retired_markers_tx(
    tx: &Transaction<'_>,
    retired: &RetiredDemoMarkers,
) -> Result<(), CoreError> {
    if retired.iter().all(|(_, _, t)| t.is_empty()) {
        tx.execute(
            "DELETE FROM vault_meta WHERE key = ?1",
            params![DEMO_RETIRED_MARKERS_META_KEY],
        )
        .map_err(|e| CoreError::from_sqlite(&e, "delete_demo_retired_markers"))?;
        return Ok(());
    }
    let entries: Vec<serde_json::Value> = retired
        .iter()
        .flat_map(|(scope, platform, set)| {
            set.iter().map(move |tag| {
                serde_json::json!({"scope": scope, "platform": platform, "tag": hex_encode(tag)})
            })
        })
        .collect();
    let val = serde_json::to_string(&entries)
        .map_err(|_| CoreError::InvalidInput("cannot serialize demo retired markers"))?;
    tx.execute(
        "INSERT INTO vault_meta(key, value) VALUES(?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![DEMO_RETIRED_MARKERS_META_KEY, &val],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "save_demo_retired_markers"))?;
    Ok(())
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

fn save_demo_scope_ids_tx(tx: &Transaction<'_>, ids: &HashSet<String>) -> Result<(), CoreError> {
    let mut sorted: Vec<&String> = ids.iter().collect();
    sorted.sort();
    let val = serde_json::to_string(&sorted)
        .map_err(|_| CoreError::InvalidInput("cannot serialize demo scope ids"))?;
    tx.execute(
        "INSERT INTO vault_meta(key, value) VALUES(?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![DEMO_META_KEY, &val],
    )
    .map_err(|e| CoreError::from_sqlite(&e, "save_demo_scope_ids"))?;
    Ok(())
}

fn compute_index_generation(conn: &rusqlite::Connection) -> Result<String, CoreError> {
    let (idx_ver, tok_ver, last_idx): (u32, String, Option<i64>) = conn
        .query_row(
            "SELECT index_version, tokenizer_version, last_indexed_at FROM index_metadata WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|e| CoreError::from_sqlite(&e, "gen_index_meta"))?;
    let max_doc_rowid: i64 = conn
        .query_row("SELECT COALESCE(MAX(rowid), 0) FROM search_docs", [], |r| {
            r.get(0)
        })
        .map_err(|e| CoreError::from_sqlite(&e, "gen_max_doc"))?;
    let doc_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM search_docs", [], |r| r.get(0))
        .map_err(|e| CoreError::from_sqlite(&e, "gen_doc_count"))?;
    let max_user_change: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(changed_at), 0) FROM conversation_user_state",
            [],
            |r| r.get(0),
        )
        .map_err(|e| CoreError::from_sqlite(&e, "gen_user_state"))?;
    let conv_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))
        .map_err(|e| CoreError::from_sqlite(&e, "gen_conv_count"))?;

    Ok(format!(
        "{idx_ver}:{tok_ver}:{}:{max_doc_rowid}:{doc_count}:{max_user_change}:{conv_count}",
        last_idx.unwrap_or(0)
    ))
}

fn compute_query_fingerprint(q: &SearchQuery) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"cq-qfp-v1\0");
    hasher.update(q.query.as_bytes());
    hasher.update(b"\0");
    for p in &q.platforms {
        hasher.update(p.as_bytes());
        hasher.update(b",");
    }
    hasher.update(b"\0");
    for s in &q.scope_ids {
        hasher.update(s.as_bytes());
        hasher.update(b",");
    }
    hasher.update(b"\0");
    for r in &q.roles {
        hasher.update(r.as_bytes());
        hasher.update(b",");
    }
    hasher.update([
        u8::from(q.favorites_only),
        u8::from(q.include_archived),
        u8::from(q.unknown_time_only),
        match q.sort {
            SearchSort::Relevance => 0,
            SearchSort::Newest => 1,
            SearchSort::Oldest => 2,
        },
    ]);
    hasher.update(q.time_from_ms.unwrap_or(i64::MIN).to_le_bytes());
    hasher.update(q.time_to_ms.unwrap_or(i64::MAX).to_le_bytes());
    hex_encode(&hasher.finalize()[..12])
}

fn encode_cursor(qfp: &str, gen: &str, offset: usize) -> String {
    format!("v1|{qfp}|{gen}|{offset}")
}

fn decode_cursor(cursor: &str, expected_qfp: &str, expected_gen: &str) -> Result<usize, CoreError> {
    let parts: Vec<&str> = cursor.split('|').collect();
    if parts.len() != 4 || parts[0] != "v1" {
        return Err(CoreError::InvalidInput("malformed search cursor"));
    }
    if parts[1] != expected_qfp || parts[2] != expected_gen {
        return Err(CoreError::StaleSearchCursor);
    }
    parts[3]
        .parse::<usize>()
        .map_err(|_| CoreError::InvalidInput("invalid search cursor offset"))
}

// ============================================================================
// 6. Document Verification, Highlighting, Snippet Generation & Ranking
// ============================================================================

struct VerifiedDocMatch {
    rank_tier: u8,
    snippet_text: String,
    snippet_highlights: Vec<HighlightRange>,
}

fn verify_title_match(title: &str, compiled: &CompiledQuery) -> Option<Vec<HighlightRange>> {
    let seg = VisibleSegment {
        spans: vec![("title", title)],
    };
    let mapped = MappedSegment::from_segment(&seg);
    let mut ranges = Vec::new();
    for term in &compiled.terms {
        let hits = mapped.find_highlights(term);
        if hits.is_empty() {
            return None;
        }
        ranges.extend(hits);
    }
    Some(merge_highlight_ranges(ranges))
}

fn highlight_title_terms(title: &str, compiled: &CompiledQuery) -> Vec<HighlightRange> {
    let seg = VisibleSegment {
        spans: vec![("title", title)],
    };
    let mapped = MappedSegment::from_segment(&seg);
    let mut ranges = Vec::new();
    for term in &compiled.terms {
        ranges.extend(mapped.find_highlights(term));
    }
    merge_highlight_ranges(ranges)
}

fn verify_blocks_match(
    blocks: &[SearchableBlockTuple],
    compiled: &CompiledQuery,
) -> Option<VerifiedDocMatch> {
    let parsed_blocks: Vec<Vec<RenderElement>> = blocks
        .iter()
        .filter_map(|(ord, kind, lang, body_opt)| {
            let body = body_opt.as_deref()?;
            if body.trim().is_empty() {
                return None;
            }
            Some(build_block_elements(*ord, kind, lang.as_deref(), body))
        })
        .collect();

    let mut mapped_segments: Vec<MappedSegment<'_>> = Vec::new();
    let mut raw_visible_segments: Vec<String> = Vec::new();
    for elements in &parsed_blocks {
        for seg in extract_visible_segments(elements) {
            let visible_text: String = seg.spans.iter().map(|(_, t)| *t).collect();
            raw_visible_segments.push(visible_text);
            mapped_segments.push(MappedSegment::from_segment(&seg));
        }
    }

    if mapped_segments.is_empty() {
        return None;
    }

    // Every compiled term must match in at least one visible segment of this message (same-message AND).
    let mut first_hit_seg_idx: Option<usize> = None;
    for term in &compiled.terms {
        let mut matched_seg = None;
        for (seg_idx, mseg) in mapped_segments.iter().enumerate() {
            if !mseg.find_highlights(term).is_empty() {
                matched_seg = Some(seg_idx);
                break;
            }
        }
        let seg_idx = matched_seg?;
        if first_hit_seg_idx.is_none() {
            first_hit_seg_idx = Some(seg_idx);
        }
    }

    // Check if full query appears contiguously within a single visible segment -> Tier 1 (else Tier 2).
    let full_term = CompiledTerm {
        norm_text: compiled.full_norm.clone(),
    };
    let mut exact_seg_idx = None;
    for (seg_idx, mseg) in mapped_segments.iter().enumerate() {
        if !mseg.find_highlights(&full_term).is_empty() {
            exact_seg_idx = Some(seg_idx);
            break;
        }
    }

    let rank_tier = if exact_seg_idx.is_some() { 1 } else { 2 };
    let snippet_seg_idx = exact_seg_idx.or(first_hit_seg_idx).unwrap_or(0);
    let raw_seg = &raw_visible_segments[snippet_seg_idx];
    let (snippet_text, snippet_highlights) = build_highlighted_snippet(raw_seg, compiled);

    Some(VerifiedDocMatch {
        rank_tier,
        snippet_text,
        snippet_highlights,
    })
}

fn build_highlighted_snippet(
    raw_seg: &str,
    compiled: &CompiledQuery,
) -> (String, Vec<HighlightRange>) {
    // Collapse newlines to spaces for single-paragraph search card snippet while computing exact UTF-16 offsets.
    let cleaned = raw_seg.replace("\r\n", " ").replace(['\r', '\n'], " ");
    let total_chars = cleaned.chars().count();
    let max_snippet_chars = 160usize;

    let full_seg = VisibleSegment {
        spans: vec![("snippet", cleaned.as_str())],
    };
    let full_mapped = MappedSegment::from_segment(&full_seg);
    let mut first_match_u16 = None;
    for term in &compiled.terms {
        if let Some(h) = full_mapped.find_highlights(term).first() {
            first_match_u16 =
                Some(first_match_u16.map_or(h.start_utf16, |prev: usize| prev.min(h.start_utf16)));
        }
    }

    let snippet = if total_chars <= max_snippet_chars {
        cleaned
    } else {
        // Approximate char position of first match and center a safe char-boundary window.
        let chars: Vec<(usize, char)> = cleaned.char_indices().collect();
        let mut match_char_idx = 0usize;
        if let Some(target_u16) = first_match_u16 {
            let mut u16_acc = 0usize;
            for (ci, &(_, ch)) in chars.iter().enumerate() {
                if u16_acc >= target_u16 {
                    match_char_idx = ci;
                    break;
                }
                u16_acc += ch.len_utf16();
            }
        }
        let win_start = match_char_idx.saturating_sub(40);
        let win_end = (win_start + max_snippet_chars).min(chars.len());
        let byte_start = chars[win_start].0;
        let byte_end = if win_end < chars.len() {
            chars[win_end].0
        } else {
            cleaned.len()
        };
        let mut out = String::new();
        if win_start > 0 {
            out.push('…');
        }
        out.push_str(&cleaned[byte_start..byte_end]);
        if win_end < chars.len() {
            out.push('…');
        }
        out
    };

    let snip_seg = VisibleSegment {
        spans: vec![("snippet", snippet.as_str())],
    };
    let snip_mapped = MappedSegment::from_segment(&snip_seg);
    let mut ranges = Vec::new();
    for term in &compiled.terms {
        ranges.extend(snip_mapped.find_highlights(term));
    }
    (snippet, merge_highlight_ranges(ranges))
}

// ============================================================================
// 7. Vault Public Search, Reader Window, Copy, Favorite & Demo Methods
// ============================================================================

struct CandidateDocRow {
    conv_id: String,
    scope_id: String,
    platform: String,
    effective_title: String,
    completeness: String,
    conv_created_at: Option<i64>,
    conv_updated_at: Option<i64>,
    time_precision: String,
    source_date: Option<String>,
    favorite: bool,
    archived: bool,
    rev_id: Option<String>,
    msg_id: Option<String>,
    msg_role: Option<String>,
    msg_active: Option<bool>,
    bm25_score: f64,
}

struct AggregatedConv {
    hit: SearchHit,
    best_bm25: f64,
}

impl Vault {
    /// Returns whether a scope belongs to the isolated synthetic demo archive.
    pub fn is_demo_scope(&self, scope_id: &str) -> Result<bool, CoreError> {
        let ids = load_demo_scope_ids(self.conn())?;
        Ok(ids.contains(scope_id))
    }

    /// Lists all account scopes enriched with demo flag and conversation counts.
    pub fn list_account_scope_views(&self) -> Result<Vec<AccountScopeView>, CoreError> {
        let demo_ids = load_demo_scope_ids(self.conn())?;
        let mut stmt = self
            .conn()
            .prepare(
                "SELECT s.id, s.platform, s.display_name, s.account_tag IS NOT NULL,
                        s.created_at, s.updated_at,
                        (SELECT COUNT(*) FROM conversations c
                         LEFT JOIN conversation_user_state us ON us.conv = c.id
                         WHERE c.scope = s.id AND us.deleted_at IS NULL)
                 FROM account_scopes s
                 ORDER BY s.created_at ASC, s.id ASC",
            )
            .map_err(|e| CoreError::from_sqlite(&e, "prepare_list_scope_views"))?;
        let rows = stmt
            .query_map([], |row| {
                let id: String = row.get(0)?;
                let is_demo = demo_ids.contains(&id);
                Ok(AccountScopeView {
                    id,
                    platform: row.get(1)?,
                    display_name: row.get(2)?,
                    has_account_tag: row.get(3)?,
                    is_demo,
                    conversation_count: row.get::<_, i64>(6)? as usize,
                    created_at: row.get(4)?,
                    updated_at: row.get(5)?,
                })
            })
            .map_err(|e| CoreError::from_sqlite(&e, "query_list_scope_views"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::from_sqlite(&e, "collect_list_scope_views"))
    }

    /// Returns whether the vault's search index requires a full transactional rebuild (B3-01).
    pub fn needs_index_rebuild(&self) -> Result<bool, CoreError> {
        let status: Option<String> = self
            .conn()
            .query_row("SELECT status FROM index_metadata WHERE id = 1", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "read_needs_index_rebuild"))?;
        Ok(status.as_deref() != Some("ready"))
    }

    /// Rebuilds the entire contentless FTS5 index cleanly from persisted canonical tables.
    ///
    /// Runs inside a single `IMMEDIATE` transaction and marks `status = 'ready'` ONLY after
    /// `integrity-check` succeeds and commits (B3-01).
    pub fn rebuild_search_index(&mut self) -> Result<usize, CoreError> {
        self.rebuild_search_index_inner(None)
    }

    /// Deterministic test helper simulating a mid-rebuild failure to verify transactional rollback
    /// and retry recovery without leaving partial index state (B3-01).
    #[doc(hidden)]
    pub fn rebuild_search_index_interrupt_for_test(
        &mut self,
        fail_after_docs: usize,
    ) -> Result<usize, CoreError> {
        self.rebuild_search_index_inner(Some(fail_after_docs))
    }

    fn rebuild_search_index_inner(
        &mut self,
        fail_after_docs: Option<usize>,
    ) -> Result<usize, CoreError> {
        rebuild_search_index_on_conn_inner(self.conn_mut(), fail_after_docs)
    }

    /// Executes a cross-platform search with exact Rust verification, multi-tier ranking,
    /// conversation aggregation, UTF-16 highlights, and snapshot-bound cursor pagination.
    pub fn search(&self, q: &SearchQuery) -> Result<SearchResponse, CoreError> {
        let started = Instant::now();
        let compiled = compile_query(&q.query)?;
        let generation = compute_index_generation(self.conn())?;
        let qfp = compute_query_fingerprint(q);
        let limit = q.limit.clamp(1, 100);

        let page_offset = if let Some(ref cursor) = q.cursor {
            decode_cursor(cursor, &qfp, &generation)?
        } else {
            0
        };

        if compiled.terms.is_empty() {
            return Ok(SearchResponse {
                hits: Vec::new(),
                total_conversations: 0,
                next_cursor: None,
                scan_mode: SearchScanMode::EmptyQuery,
                scan_truncated: false,
                scanned_docs: 0,
                elapsed_ms: started.elapsed().as_millis() as u64,
                index_generation: generation,
            });
        }

        let demo_ids = load_demo_scope_ids(self.conn())?;
        let index_ready = self
            .conn()
            .query_row("SELECT status FROM index_metadata WHERE id = 1", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "read_index_status_for_search"))?
            .as_deref()
            == Some("ready");
        let effective_fts = if index_ready {
            compiled.fts_match_expr.as_deref()
        } else {
            None
        };
        let (scan_mode, candidates, scan_truncated) =
            self.fetch_filtered_candidates(q, effective_fts)?;
        let scanned_docs = candidates.len();

        let mut by_conv: HashMap<String, AggregatedConv> = HashMap::new();

        for cand in candidates {
            let is_demo = demo_ids.contains(&cand.scope_id);

            if let Some(ref rev_id) = cand.rev_id {
                let blocks = load_searchable_blocks_conn(self.conn(), rev_id)?;
                let Some(verified) = verify_blocks_match(&blocks, &compiled) else {
                    continue;
                };
                let title_highlights = highlight_title_terms(&cand.effective_title, &compiled);
                let new_hit = SearchHit {
                    conv_id: cand.conv_id.clone(),
                    scope_id: cand.scope_id,
                    platform: cand.platform,
                    is_demo,
                    title: cand.effective_title,
                    title_highlights,
                    best_msg_id: cand.msg_id,
                    best_role: cand.msg_role,
                    best_branch_active: cand.msg_active,
                    snippet_text: verified.snippet_text,
                    snippet_highlights: verified.snippet_highlights,
                    hit_count: 1,
                    rank_tier: verified.rank_tier,
                    completeness: cand.completeness,
                    updated_at: cand.conv_updated_at,
                    created_at: cand.conv_created_at,
                    time_precision: cand.time_precision,
                    source_date: cand.source_date,
                    favorite: cand.favorite,
                    archived: cand.archived,
                };
                merge_conv_hit(&mut by_conv, new_hit, cand.bm25_score);
            } else {
                // Title document: skip when role filter is active (FRAMEWORK_V2 §6).
                if !q.roles.is_empty() {
                    continue;
                }
                let Some(title_highlights) = verify_title_match(&cand.effective_title, &compiled)
                else {
                    continue;
                };
                let snippet_highlights = title_highlights
                    .iter()
                    .map(|h| HighlightRange {
                        node_id: "snippet".to_string(),
                        start_utf16: h.start_utf16,
                        end_utf16: h.end_utf16,
                    })
                    .collect();
                let new_hit = SearchHit {
                    conv_id: cand.conv_id.clone(),
                    scope_id: cand.scope_id,
                    platform: cand.platform,
                    is_demo,
                    title: cand.effective_title.clone(),
                    title_highlights,
                    best_msg_id: None,
                    best_role: None,
                    best_branch_active: None,
                    snippet_text: cand.effective_title,
                    snippet_highlights,
                    hit_count: 1,
                    rank_tier: 0,
                    completeness: cand.completeness,
                    updated_at: cand.conv_updated_at,
                    created_at: cand.conv_created_at,
                    time_precision: cand.time_precision,
                    source_date: cand.source_date,
                    favorite: cand.favorite,
                    archived: cand.archived,
                };
                merge_conv_hit(&mut by_conv, new_hit, cand.bm25_score);
            }
        }

        let mut aggregated: Vec<AggregatedConv> = by_conv.into_values().collect();
        aggregated.sort_by(|a, b| compare_aggregated(a, b, q.sort));

        let total_conversations = aggregated.len();
        let end_idx = (page_offset + limit).min(total_conversations);
        let page_hits = if page_offset < total_conversations {
            aggregated[page_offset..end_idx]
                .iter()
                .map(|a| a.hit.clone())
                .collect()
        } else {
            Vec::new()
        };

        let next_cursor = if end_idx < total_conversations {
            Some(encode_cursor(&qfp, &generation, end_idx))
        } else {
            None
        };

        Ok(SearchResponse {
            hits: page_hits,
            total_conversations,
            next_cursor,
            scan_mode,
            scan_truncated,
            scanned_docs,
            elapsed_ms: started.elapsed().as_millis() as u64,
            index_generation: generation,
        })
    }

    fn fetch_filtered_candidates(
        &self,
        q: &SearchQuery,
        fts_match_expr: Option<&str>,
    ) -> Result<(SearchScanMode, Vec<CandidateDocRow>, bool), CoreError> {
        let mut sql = String::new();
        let mut bound: Vec<rusqlite::types::Value> = Vec::new();
        let scan_mode = if fts_match_expr.is_some() {
            SearchScanMode::FtsIndex
        } else {
            SearchScanMode::ControlledScan
        };

        if let Some(match_expr) = fts_match_expr {
            sql.push_str(
                "SELECT sd.conv, c.scope, s.platform, COALESCE(us.local_title, c.title),
                        c.completeness, c.created_at, c.updated_at, c.time_precision, c.source_date,
                        COALESCE(us.favorite, 0), COALESCE(us.archived, 0),
                        sd.rev, m.id, m.role, m.active, bm25(search_fts)
                 FROM search_fts
                 JOIN search_docs sd ON sd.rowid = search_fts.rowid
                 JOIN conversations c ON c.id = sd.conv
                 JOIN account_scopes s ON s.id = c.scope
                 LEFT JOIN conversation_user_state us ON us.conv = c.id
                 LEFT JOIN message_revisions r ON r.id = sd.rev
                 LEFT JOIN messages m ON m.id = r.msg
                 WHERE search_fts MATCH ?1
                   AND us.deleted_at IS NULL",
            );
            bound.push(rusqlite::types::Value::Text(match_expr.to_string()));
        } else {
            // Canonical scan: independent of search_docs/search_fts so both single-char fallback
            // and `rebuild_required` vaults return 100% ground-truth matches.
            sql.push_str(
                "SELECT doc.conv, c.scope, s.platform, COALESCE(us.local_title, c.title),
                        c.completeness, c.created_at, c.updated_at, c.time_precision, c.source_date,
                        COALESCE(us.favorite, 0), COALESCE(us.archived, 0),
                        doc.rev, m.id, m.role, m.active, 0.0
                 FROM (
                     SELECT c2.id AS conv, NULL AS rev, c2.rowid AS sort_key
                     FROM conversations c2
                     UNION ALL
                     SELECT m2.conv AS conv, r2.id AS rev, r2.rowid AS sort_key
                     FROM message_revisions r2
                     JOIN messages m2 ON m2.id = r2.msg
                     WHERE r2.state = 'current' AND m2.structural = 0
                 ) doc
                 JOIN conversations c ON c.id = doc.conv
                 JOIN account_scopes s ON s.id = c.scope
                 LEFT JOIN conversation_user_state us ON us.conv = c.id
                 LEFT JOIN message_revisions r ON r.id = doc.rev
                 LEFT JOIN messages m ON m.id = r.msg
                 WHERE us.deleted_at IS NULL",
            );
        }

        let rev_col = if fts_match_expr.is_some() {
            "sd.rev"
        } else {
            "doc.rev"
        };

        // Apply filters BEFORE any truncation (FRAMEWORK_V2 §6).
        if !q.platforms.is_empty() {
            let placeholders = append_in_clause(&mut bound, &q.platforms);
            sql.push_str(&format!(" AND LOWER(s.platform) IN ({placeholders})"));
        }
        if !q.scope_ids.is_empty() {
            let placeholders = append_exact_in_clause(&mut bound, &q.scope_ids);
            sql.push_str(&format!(" AND c.scope IN ({placeholders})"));
        }
        if !q.roles.is_empty() {
            let placeholders = append_in_clause(&mut bound, &q.roles);
            sql.push_str(&format!(
                " AND {rev_col} IS NOT NULL AND LOWER(m.role) IN ({placeholders})"
            ));
        }
        if q.favorites_only {
            sql.push_str(" AND COALESCE(us.favorite, 0) = 1");
        }
        if !q.include_archived {
            sql.push_str(" AND COALESCE(us.archived, 0) = 0");
        }
        if q.unknown_time_only {
            sql.push_str(" AND COALESCE(m.created_at, c.updated_at, c.created_at) IS NULL");
        } else {
            if let Some(from_ms) = q.time_from_ms {
                bound.push(rusqlite::types::Value::Integer(from_ms));
                let idx = bound.len();
                sql.push_str(&format!(
                    " AND COALESCE(m.created_at, c.updated_at, c.created_at) >= ?{idx}"
                ));
            }
            if let Some(to_ms) = q.time_to_ms {
                bound.push(rusqlite::types::Value::Integer(to_ms));
                let idx = bound.len();
                sql.push_str(&format!(
                    " AND COALESCE(m.created_at, c.updated_at, c.created_at) <= ?{idx}"
                ));
            }
        }

        // Ensure revision docs only include non-structural current revisions.
        sql.push_str(&format!(
            " AND ({rev_col} IS NULL OR (r.state = 'current' AND m.structural = 0))"
        ));

        if scan_mode == SearchScanMode::ControlledScan {
            bound.push(rusqlite::types::Value::Integer(
                (MAX_CONTROLLED_SCAN_DOCS + 1) as i64,
            ));
            let idx = bound.len();
            sql.push_str(&format!(
                " ORDER BY COALESCE(m.created_at, c.updated_at, c.created_at, 0) DESC, doc.sort_key DESC LIMIT ?{idx}"
            ));
        }

        let mut stmt = self
            .conn()
            .prepare(&sql)
            .map_err(|e| CoreError::from_sqlite(&e, "prepare_search_candidates"))?;
        let rows = stmt
            .query_map(params_from_iter(bound.iter()), |row| {
                let active_opt: Option<i64> = row.get(14)?;
                Ok(CandidateDocRow {
                    conv_id: row.get(0)?,
                    scope_id: row.get(1)?,
                    platform: row.get(2)?,
                    effective_title: row.get(3)?,
                    completeness: row.get(4)?,
                    conv_created_at: row.get(5)?,
                    conv_updated_at: row.get(6)?,
                    time_precision: row.get(7)?,
                    source_date: row.get(8)?,
                    favorite: row.get::<_, i64>(9)? == 1,
                    archived: row.get::<_, i64>(10)? == 1,
                    rev_id: row.get(11)?,
                    msg_id: row.get(12)?,
                    msg_role: row.get(13)?,
                    msg_active: active_opt.map(|v| v == 1),
                    bm25_score: row.get(15)?,
                })
            })
            .map_err(|e| CoreError::from_sqlite(&e, "query_search_candidates"))?;

        let mut out: Vec<CandidateDocRow> = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::from_sqlite(&e, "collect_search_candidates"))?;

        let truncated =
            scan_mode == SearchScanMode::ControlledScan && out.len() > MAX_CONTROLLED_SCAN_DOCS;
        if truncated {
            out.truncate(MAX_CONTROLLED_SCAN_DOCS);
        }

        Ok((scan_mode, out, truncated))
    }

    /// Lists archived conversations for browsing when the search box is empty.
    pub fn list_conversations(
        &self,
        req: &ConversationListRequest,
    ) -> Result<ConversationListResponse, CoreError> {
        let demo_ids = load_demo_scope_ids(self.conn())?;
        let mut where_clause = String::from("WHERE us.deleted_at IS NULL");
        let mut bound: Vec<rusqlite::types::Value> = Vec::new();

        if !req.platforms.is_empty() {
            let ph = append_in_clause(&mut bound, &req.platforms);
            where_clause.push_str(&format!(" AND LOWER(s.platform) IN ({ph})"));
        }
        if !req.scope_ids.is_empty() {
            let ph = append_exact_in_clause(&mut bound, &req.scope_ids);
            where_clause.push_str(&format!(" AND c.scope IN ({ph})"));
        }
        if req.favorites_only {
            where_clause.push_str(" AND COALESCE(us.favorite, 0) = 1");
        }
        if !req.include_archived {
            where_clause.push_str(" AND COALESCE(us.archived, 0) = 0");
        }

        let count_sql = format!(
            "SELECT COUNT(*)
             FROM conversations c
             JOIN account_scopes s ON s.id = c.scope
             LEFT JOIN conversation_user_state us ON us.conv = c.id
             {where_clause}"
        );
        let total_count: usize = self
            .conn()
            .query_row(&count_sql, params_from_iter(bound.iter()), |r| {
                r.get::<_, i64>(0)
            })
            .map_err(|e| CoreError::from_sqlite(&e, "count_conversations"))?
            as usize;

        let limit = req.limit.unwrap_or(50).clamp(1, 200) as i64;
        let offset = req.offset.unwrap_or(0) as i64;
        bound.push(rusqlite::types::Value::Integer(limit));
        let limit_idx = bound.len();
        bound.push(rusqlite::types::Value::Integer(offset));
        let offset_idx = bound.len();

        let list_sql = format!(
            "SELECT c.id, c.scope, s.platform, COALESCE(us.local_title, c.title),
                    c.completeness, c.updated_at, c.created_at, c.time_precision, c.source_date,
                    COALESCE(us.favorite, 0), COALESCE(us.archived, 0),
                    (SELECT COUNT(*) FROM messages m WHERE m.conv = c.id AND m.structural = 0)
             FROM conversations c
             JOIN account_scopes s ON s.id = c.scope
             LEFT JOIN conversation_user_state us ON us.conv = c.id
             {where_clause}
             ORDER BY COALESCE(c.updated_at, c.created_at, c.last_seen_at) DESC, c.id ASC
             LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );

        let mut stmt = self
            .conn()
            .prepare(&list_sql)
            .map_err(|e| CoreError::from_sqlite(&e, "prepare_list_conversations"))?;
        let rows = stmt
            .query_map(params_from_iter(bound.iter()), |r| {
                let scope_id: String = r.get(1)?;
                let is_demo = demo_ids.contains(&scope_id);
                Ok(ConversationSummary {
                    conv_id: r.get(0)?,
                    scope_id,
                    platform: r.get(2)?,
                    is_demo,
                    title: r.get(3)?,
                    completeness: r.get(4)?,
                    updated_at: r.get(5)?,
                    created_at: r.get(6)?,
                    time_precision: r.get(7)?,
                    source_date: r.get(8)?,
                    favorite: r.get::<_, i64>(9)? == 1,
                    archived: r.get::<_, i64>(10)? == 1,
                    message_count: r.get::<_, i64>(11)? as usize,
                })
            })
            .map_err(|e| CoreError::from_sqlite(&e, "query_list_conversations"))?;

        let conversations = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::from_sqlite(&e, "collect_list_conversations"))?;

        Ok(ConversationListResponse {
            conversations,
            total_count,
        })
    }

    /// Toggles local favorite flag on a conversation without mutating source data.
    pub fn set_conversation_favorite(
        &mut self,
        conv_id: &str,
        favorite: bool,
    ) -> Result<bool, CoreError> {
        let exists: i64 = self
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM conversations WHERE id = ?1",
                params![conv_id],
                |r| r.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "check_conv_exists_fav"))?;
        if exists == 0 {
            return Err(CoreError::NotFound("conversation"));
        }
        let now = Utc::now().timestamp_millis();
        self.conn()
            .execute(
                "INSERT INTO conversation_user_state(conv, favorite, archived, local_title, deleted_at, changed_at)
                 VALUES(?1, ?2, 0, NULL, NULL, ?3)
                 ON CONFLICT(conv) DO UPDATE SET favorite = excluded.favorite, changed_at = excluded.changed_at",
                params![conv_id, i64::from(favorite), now],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "set_conv_favorite"))?;
        Ok(favorite)
    }

    /// Loads an anchored context window (`<= 101` messages, `<= 1 MiB`) with safe parsed Markdown,
    /// UTF-16 highlights, inactive-branch read-only paths, and >128 KiB block preview truncation
    /// (FRAMEWORK_V2 §6).
    pub fn get_messages_window(
        &self,
        req: &MessageWindowRequest,
    ) -> Result<MessageWindowResponse, CoreError> {
        let demo_ids = load_demo_scope_ids(self.conn())?;

        let conv_row = self
            .conn()
            .query_row(
                "SELECT c.id, c.scope, s.platform, COALESCE(us.local_title, c.title),
                        c.source_url, c.completeness, COALESCE(us.favorite, 0), COALESCE(us.archived, 0),
                        c.created_at, c.updated_at, c.time_precision, c.source_date,
                        c.last_seen_at, c.active_node
                 FROM conversations c
                 JOIN account_scopes s ON s.id = c.scope
                 LEFT JOIN conversation_user_state us ON us.conv = c.id
                 WHERE c.id = ?1 AND us.deleted_at IS NULL",
                params![&req.conv_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, i64>(6)? == 1,
                        r.get::<_, i64>(7)? == 1,
                        r.get::<_, Option<i64>>(8)?,
                        r.get::<_, Option<i64>>(9)?,
                        r.get::<_, String>(10)?,
                        r.get::<_, Option<String>>(11)?,
                        r.get::<_, i64>(12)?,
                        r.get::<_, Option<String>>(13)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "load_window_conv"))?
            .ok_or(CoreError::NotFound("conversation"))?;

        let (
            conv_id,
            scope_id,
            platform,
            title,
            source_url,
            completeness,
            favorite,
            archived,
            created_at,
            updated_at,
            time_precision,
            source_date,
            last_seen_at,
            active_node,
        ) = conv_row;
        let is_demo = demo_ids.contains(&scope_id);

        // Load all message graph headers in this conversation (compact metadata, no bodies yet).
        let all_msgs: Vec<WindowGraphNode> = {
            let mut stmt = self
                .conn()
                .prepare(
                    "SELECT id, parent_id, role, structural, active,
                            model, created_at, time_precision, source_date
                     FROM messages
                     WHERE conv = ?1
                     ORDER BY position ASC, COALESCE(created_at, 0) ASC, id ASC",
                )
                .map_err(|e| CoreError::from_sqlite(&e, "prepare_window_msgs"))?;
            let rows = stmt
                .query_map(params![&conv_id], |r| {
                    let active_i: Option<i64> = r.get(4)?;
                    Ok(WindowGraphNode {
                        id: r.get(0)?,
                        parent_id: r.get(1)?,
                        role: r.get(2)?,
                        structural: r.get::<_, i64>(3)? == 1,
                        active: active_i.map(|v| v == 1),
                        model: r.get(5)?,
                        created_at: r.get(6)?,
                        time_precision: r.get(7)?,
                        source_date: r.get(8)?,
                    })
                })
                .map_err(|e| CoreError::from_sqlite(&e, "query_window_msgs"))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::from_sqlite(&e, "collect_window_msgs"))?
        };

        let mut msg_by_id: HashMap<&str, usize> = HashMap::with_capacity(all_msgs.len());
        let mut children_of: HashMap<Option<&str>, Vec<usize>> = HashMap::new();
        for (idx, m) in all_msgs.iter().enumerate() {
            msg_by_id.insert(m.id.as_str(), idx);
            children_of
                .entry(m.parent_id.as_deref())
                .or_default()
                .push(idx);
        }

        let total_visible_messages = all_msgs.iter().filter(|m| !m.structural).count();
        let has_other_branches = children_of.values().any(|v| v.len() > 1);
        let active_path_unknown = active_node.is_none();

        // Build display path (active branch by default; temporary read-only branch if anchor is inactive).
        let mut viewing_inactive_branch = false;
        let path_indices: Vec<usize> = if let Some(ref anchor_id) = req.anchor_msg_id {
            let Some(&anchor_idx) = msg_by_id.get(anchor_id.as_str()) else {
                return Err(CoreError::NotFound("anchor_message"));
            };
            if all_msgs[anchor_idx].active == Some(false) {
                viewing_inactive_branch = true;
                build_path_through_node(&all_msgs, &msg_by_id, &children_of, anchor_idx)
            } else if let Some(ref leaf) = active_node {
                if let Some(&leaf_idx) = msg_by_id.get(leaf.as_str()) {
                    let active_p = build_path_to_leaf(&all_msgs, &msg_by_id, leaf_idx);
                    if active_p.contains(&anchor_idx) {
                        active_p
                    } else {
                        viewing_inactive_branch = true;
                        build_path_through_node(&all_msgs, &msg_by_id, &children_of, anchor_idx)
                    }
                } else {
                    build_path_through_node(&all_msgs, &msg_by_id, &children_of, anchor_idx)
                }
            } else {
                build_path_through_node(&all_msgs, &msg_by_id, &children_of, anchor_idx)
            }
        } else if let Some(ref leaf) = active_node {
            if let Some(&leaf_idx) = msg_by_id.get(leaf.as_str()) {
                build_path_to_leaf(&all_msgs, &msg_by_id, leaf_idx)
            } else {
                (0..all_msgs.len()).collect()
            }
        } else {
            (0..all_msgs.len()).collect()
        };

        // Filter out pure structural placeholder nodes from reader display while retaining tree order.
        let visible_path: Vec<usize> = path_indices
            .into_iter()
            .filter(|&idx| !all_msgs[idx].structural)
            .collect();
        let total_path_messages = visible_path.len();

        // Compile optional highlight query (in-conversation search + hit jump).
        let compiled_hl = match req.highlight_query.as_deref() {
            Some(q) if !q.trim().is_empty() => Some(compile_query(q)?),
            _ => None,
        };

        // Determine window bounds around anchor (capped at 101 messages total).
        let before = req.before.min(MAX_WINDOW_MESSAGES - 1);
        let after = req.after.min(MAX_WINDOW_MESSAGES - 1);
        let anchor_pos = req
            .anchor_msg_id
            .as_deref()
            .and_then(|aid| visible_path.iter().position(|&idx| all_msgs[idx].id == aid))
            .unwrap_or(0);

        let mut win_start = anchor_pos.saturating_sub(before);
        let mut win_end = (anchor_pos + after + 1).min(total_path_messages);
        if win_end - win_start > MAX_WINDOW_MESSAGES {
            // Trim symmetrically while keeping anchor centered.
            let half = MAX_WINDOW_MESSAGES / 2;
            win_start = anchor_pos.saturating_sub(half);
            win_end = (win_start + MAX_WINDOW_MESSAGES).min(total_path_messages);
        }

        // Compute conversation-wide integrity counters (missing attachments, unknown blocks).
        let (missing_attachment_count, has_unknown_blocks) =
            self.load_conv_integrity_stats(&conv_id)?;

        // If highlighting/in-conv search active, compute matched message IDs along visible path.
        let mut in_conv_matched_msg_ids = Vec::new();
        if let Some(ref compiled) = compiled_hl {
            for &m_idx in &visible_path {
                let msg_id = &all_msgs[m_idx].id;
                if let Some(rev_id) = self.load_current_rev_id(msg_id)? {
                    let sblocks = load_searchable_blocks_conn(self.conn(), &rev_id)?;
                    if verify_blocks_match(&sblocks, compiled).is_some() {
                        in_conv_matched_msg_ids.push(msg_id.clone());
                    }
                }
            }
        }

        // Build rendered messages for window, enforcing 1 MiB total serialized budget prioritizing anchor!
        let mut rendered_msgs: Vec<WindowMessage> = Vec::with_capacity(win_end - win_start);
        let mut stage_a_capped_msg_ids: HashSet<String> = HashSet::new();
        for (path_pos, &m_idx) in visible_path[win_start..win_end].iter().enumerate() {
            let abs_pos = win_start + path_pos;
            let meta = &all_msgs[m_idx];
            let sibling_count = children_of
                .get(&meta.parent_id.as_deref())
                .map_or(1, Vec::len);
            let rev_count = self.load_revision_count(&meta.id)?;
            let rev_id = self.load_current_rev_id(&meta.id)?;

            let mut msg_missing_att = 0usize;
            let mut msg_has_unknown = false;
            let mut match_count = 0usize;
            let mut total_blocks = 0usize;
            let mut blocks_out = Vec::new();
            let mut est_blocks_bytes = 0usize;
            let mut capped_early = false;

            if let Some(ref rid) = rev_id {
                let raw_blocks = self.load_all_blocks_for_rev(rid)?;
                total_blocks = raw_blocks.len();
                for blk in raw_blocks {
                    if blk.availability == "missing"
                        && matches!(blk.kind.as_str(), "image_ref" | "file_ref")
                    {
                        msg_missing_att += 1;
                    }
                    if blk.kind == "unknown" {
                        msg_has_unknown = true;
                    }
                    if capped_early {
                        continue;
                    }
                    let rendered = render_content_block(rid, blk, compiled_hl.as_ref());
                    est_blocks_bytes =
                        est_blocks_bytes.saturating_add(serialized_json_len(&rendered) + 1);
                    match_count += rendered.highlights.len();
                    blocks_out.push(rendered);
                    if est_blocks_bytes > MAX_WINDOW_RESPONSE_BYTES {
                        capped_early = true;
                        stage_a_capped_msg_ids.insert(meta.id.clone());
                    }
                }
            }

            let block_end_index = blocks_out.len();
            let omitted_block_count = total_blocks.saturating_sub(block_end_index);
            let next_block_cursor = (block_end_index < total_blocks).then_some(block_end_index);

            rendered_msgs.push(WindowMessage {
                id: meta.id.clone(),
                parent_id: meta.parent_id.clone(),
                path_index: abs_pos,
                role: meta.role.clone(),
                structural: meta.structural,
                active: meta.active,
                model: meta.model.clone(),
                created_at: meta.created_at,
                time_precision: meta.time_precision.clone(),
                source_date: meta.source_date.clone(),
                revision_id: rev_id,
                revision_count: rev_count,
                sibling_count,
                missing_attachment_count: msg_missing_att,
                has_unknown_blocks: msg_has_unknown,
                total_blocks,
                block_start_index: 0,
                block_end_index,
                prev_block_cursor: None,
                next_block_cursor,
                omitted_block_count,
                blocks: blocks_out,
                is_anchor: req.anchor_msg_id.as_deref() == Some(meta.id.as_str()),
                match_count,
            });
        }

        let prev_anchor_msg_id = if win_start > 0 {
            Some(all_msgs[visible_path[win_start - 1]].id.clone())
        } else {
            None
        };
        let next_anchor_msg_id = if win_end < total_path_messages {
            Some(all_msgs[visible_path[win_end]].id.clone())
        } else {
            None
        };

        let mut response = MessageWindowResponse {
            conv_id,
            scope_id,
            platform,
            is_demo,
            title,
            source_url,
            completeness,
            favorite,
            archived,
            created_at,
            updated_at,
            time_precision,
            source_date,
            last_seen_at,
            total_visible_messages,
            total_path_messages,
            missing_attachment_count,
            has_unknown_blocks,
            has_other_branches,
            active_path_unknown,
            viewing_inactive_branch,
            window_start_index: win_start,
            window_end_index: win_end,
            prev_anchor_msg_id,
            next_anchor_msg_id,
            budget_truncated: false,
            in_conv_matched_msg_ids,
            messages: rendered_msgs,
        };

        // B3-04: Enforce <= 1 MiB over the COMPLETE serialized MessageWindowResponse.
        // Phase 1: Drop farthest non-anchor messages in O(N) while re-locating anchor on EVERY step!
        let mut total_bytes = serialized_json_len(&response);
        let any_capped_surviving = response
            .messages
            .iter()
            .any(|m| stage_a_capped_msg_ids.contains(&m.id));
        if (total_bytes > MAX_WINDOW_RESPONSE_BYTES || any_capped_surviving)
            && response.messages.len() > 1
        {
            let mut msg_sizes: Vec<usize> = response
                .messages
                .iter()
                .map(|m| serialized_json_len(m) + 1)
                .collect();
            let mut est_total = total_bytes;

            while est_total > MAX_WINDOW_RESPONSE_BYTES && response.messages.len() > 1 {
                response.budget_truncated = true;
                let anchor_local_idx = response
                    .messages
                    .iter()
                    .position(|m| m.is_anchor)
                    .unwrap_or(0);
                let dist_front = anchor_local_idx;
                let dist_back = response.messages.len().saturating_sub(1 + anchor_local_idx);
                let removed_bytes =
                    if dist_back >= dist_front && response.messages.len() - 1 > anchor_local_idx {
                        response.messages.pop();
                        response.window_end_index = response.window_end_index.saturating_sub(1);
                        msg_sizes.pop().unwrap_or(0)
                    } else if anchor_local_idx > 0 {
                        response.messages.remove(0);
                        response.window_start_index += 1;
                        msg_sizes.remove(0)
                    } else {
                        response.messages.pop();
                        response.window_end_index = response.window_end_index.saturating_sub(1);
                        msg_sizes.pop().unwrap_or(0)
                    };
                est_total = est_total.saturating_sub(removed_bytes);
            }

            response.prev_anchor_msg_id = if response.window_start_index > 0 {
                Some(
                    all_msgs[visible_path[response.window_start_index - 1]]
                        .id
                        .clone(),
                )
            } else {
                None
            };
            response.next_anchor_msg_id = if response.window_end_index < total_path_messages {
                Some(all_msgs[visible_path[response.window_end_index]].id.clone())
            } else {
                None
            };

            // Exact verification pass in case prev/next anchor IDs added a few bytes.
            total_bytes = serialized_json_len(&response);
            while total_bytes > MAX_WINDOW_RESPONSE_BYTES && response.messages.len() > 1 {
                response.budget_truncated = true;
                let anchor_local_idx = response
                    .messages
                    .iter()
                    .position(|m| m.is_anchor)
                    .unwrap_or(0);
                let dist_front = anchor_local_idx;
                let dist_back = response.messages.len().saturating_sub(1 + anchor_local_idx);
                if dist_back >= dist_front && response.messages.len() - 1 > anchor_local_idx {
                    response.messages.pop();
                    response.window_end_index = response.window_end_index.saturating_sub(1);
                } else if anchor_local_idx > 0 {
                    response.messages.remove(0);
                    response.window_start_index += 1;
                } else {
                    response.messages.pop();
                    response.window_end_index = response.window_end_index.saturating_sub(1);
                }
                response.prev_anchor_msg_id = if response.window_start_index > 0 {
                    Some(
                        all_msgs[visible_path[response.window_start_index - 1]]
                            .id
                            .clone(),
                    )
                } else {
                    None
                };
                response.next_anchor_msg_id = if response.window_end_index < total_path_messages {
                    Some(all_msgs[visible_path[response.window_end_index]].id.clone())
                } else {
                    None
                };
                total_bytes = serialized_json_len(&response);
            }
        }

        // Phase 2: Byte-budgeted block pagination for the surviving anchor message so multi-block
        // messages (e.g. 180+ blocks), dense single blocks, or large metadata NEVER exceed 1 MiB.
        let surviving_capped = response
            .messages
            .first()
            .is_some_and(|m| stage_a_capped_msg_ids.contains(&m.id));
        if total_bytes > MAX_WINDOW_RESPONSE_BYTES || surviving_capped {
            response.budget_truncated = true;
            self.paginate_single_message_response_to_budget(&mut response, compiled_hl.as_ref())?;
        }

        // Hard final serialization invariant: NEVER return > 1 MiB under any circumstances (B3-04).
        if serialized_json_len(&response) > MAX_WINDOW_RESPONSE_BYTES {
            return Err(CoreError::SecurityLimitExceeded(
                "window response exceeds 1 MiB budget even at minimal page size",
            ));
        }

        Ok(response)
    }

    /// Fetches a budget-bounded page of rendered blocks for a single message using explicit
    /// forward (`next_block_cursor`) or backward (`prev_block_cursor`) cursors (B3-04).
    ///
    /// Guarantees complete serialized JSON <= 1 MiB, zero overlap, zero gaps, and exact highlights.
    pub fn get_message_blocks_page(
        &self,
        req: &MessageBlocksPageRequest,
    ) -> Result<MessageBlocksPageResponse, CoreError> {
        let belongs: Option<String> = self
            .conn()
            .query_row(
                "SELECT m.conv
                 FROM messages m
                 JOIN conversations c ON c.id = m.conv
                 LEFT JOIN conversation_user_state us ON us.conv = c.id
                 WHERE m.id = ?1 AND m.conv = ?2 AND m.structural = 0 AND us.deleted_at IS NULL",
                params![&req.msg_id, &req.conv_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "verify_msg_blocks_page_owner"))?;
        if belongs.is_none() {
            return Err(CoreError::NotFound("message"));
        }

        let compiled_hl = match req.highlight_query.as_deref() {
            Some(q) if !q.trim().is_empty() => Some(compile_query(q)?),
            _ => None,
        };

        let rev_id = self.load_current_rev_id(&req.msg_id)?;
        let raw_blocks = match rev_id {
            Some(ref rid) => self.load_all_blocks_for_rev(rid)?,
            None => Vec::new(),
        };
        let total_blocks = raw_blocks.len();

        let mut response = MessageBlocksPageResponse {
            conv_id: req.conv_id.clone(),
            msg_id: req.msg_id.clone(),
            revision_id: rev_id.clone(),
            total_blocks,
            block_start_index: 0,
            block_end_index: 0,
            prev_block_cursor: Some(total_blocks),
            next_block_cursor: Some(total_blocks),
            omitted_block_count: total_blocks,
            budget_truncated: true,
            match_count: usize::MAX / 2,
            blocks: Vec::new(),
        };

        let shell_bytes = serialized_json_len(&response) + 128;
        let available_for_blocks = MAX_WINDOW_RESPONSE_BYTES.saturating_sub(shell_bytes);
        if available_for_blocks < 64 {
            return Err(CoreError::SecurityLimitExceeded(
                "blocks page metadata exceeds 1 MiB budget",
            ));
        }

        if let Some(ref rid) = rev_id {
            let page = assemble_blocks_page_within_budget(
                rid,
                &raw_blocks,
                compiled_hl.as_ref(),
                Some(req.cursor),
                req.direction,
                available_for_blocks,
            )?;
            let omitted = total_blocks.saturating_sub(page.blocks.len());
            let any_trunc = omitted > 0 || page.blocks.iter().any(|b| b.truncated);
            let match_count = page.blocks.iter().map(|b| b.highlights.len()).sum();

            response.block_start_index = page.block_start_index;
            response.block_end_index = page.block_end_index;
            response.prev_block_cursor = page.prev_block_cursor;
            response.next_block_cursor = page.next_block_cursor;
            response.omitted_block_count = omitted;
            response.budget_truncated = any_trunc;
            response.match_count = match_count;
            response.blocks = page.blocks;

            // Exact final verification loop (shrink/trim if tight edge exceeded 1 MiB).
            while serialized_json_len(&response) > MAX_WINDOW_RESPONSE_BYTES {
                response.budget_truncated = true;
                if response.blocks.len() > 1 {
                    match req.direction {
                        BlockPageDirection::Forward => {
                            response.blocks.pop();
                            response.block_end_index = response.block_end_index.saturating_sub(1);
                        }
                        BlockPageDirection::Backward => {
                            response.blocks.remove(0);
                            response.block_start_index += 1;
                        }
                    }
                    response.prev_block_cursor =
                        (response.block_start_index > 0).then_some(response.block_start_index);
                    response.next_block_cursor = (response.block_end_index < total_blocks)
                        .then_some(response.block_end_index);
                    response.omitted_block_count =
                        total_blocks.saturating_sub(response.blocks.len());
                    response.match_count = response.blocks.iter().map(|b| b.highlights.len()).sum();
                } else {
                    break;
                }
            }
        } else {
            response.prev_block_cursor = None;
            response.next_block_cursor = None;
            response.omitted_block_count = 0;
            response.budget_truncated = false;
            response.match_count = 0;
        }

        if serialized_json_len(&response) > MAX_WINDOW_RESPONSE_BYTES {
            return Err(CoreError::SecurityLimitExceeded(
                "blocks page response exceeds 1 MiB budget even at minimal page size",
            ));
        }

        Ok(response)
    }

    fn paginate_single_message_response_to_budget(
        &self,
        response: &mut MessageWindowResponse,
        compiled_hl: Option<&CompiledQuery>,
    ) -> Result<(), CoreError> {
        // 1. Cap oversized matched-ID arrays first while keeping the anchor message ID if matched.
        if serialized_json_len(response) > MAX_WINDOW_RESPONSE_BYTES
            && response.in_conv_matched_msg_ids.len() > 64
        {
            let anchor_id = response
                .messages
                .iter()
                .find(|m| m.is_anchor)
                .or_else(|| response.messages.first())
                .map(|m| m.id.clone());
            let mut kept: Vec<String> = response
                .in_conv_matched_msg_ids
                .iter()
                .take(63)
                .cloned()
                .collect();
            if let Some(aid) = anchor_id {
                if response.in_conv_matched_msg_ids.contains(&aid) && !kept.contains(&aid) {
                    kept.push(aid);
                }
            }
            response.in_conv_matched_msg_ids = kept;
        }

        if response.messages.is_empty() {
            return Ok(());
        }

        let Some(rev_id) = response.messages[0].revision_id.clone() else {
            return Ok(());
        };
        let raw_blocks = self.load_all_blocks_for_rev(&rev_id)?;
        let total_blocks = raw_blocks.len();

        // Measure exact worst-case shell overhead of the complete MessageWindowResponse with empty blocks.
        response.budget_truncated = true;
        response.messages[0].blocks.clear();
        response.messages[0].total_blocks = total_blocks;
        response.messages[0].block_start_index = total_blocks;
        response.messages[0].block_end_index = total_blocks;
        response.messages[0].prev_block_cursor = Some(total_blocks);
        response.messages[0].next_block_cursor = Some(total_blocks);
        response.messages[0].omitted_block_count = total_blocks;
        response.messages[0].match_count = usize::MAX / 2;

        let shell_bytes = serialized_json_len(response) + 128;
        let available_for_blocks = MAX_WINDOW_RESPONSE_BYTES.saturating_sub(shell_bytes);
        if available_for_blocks < 64 {
            return Err(CoreError::SecurityLimitExceeded(
                "window response metadata exceeds 1 MiB budget",
            ));
        }

        let page = assemble_blocks_page_within_budget(
            &rev_id,
            &raw_blocks,
            compiled_hl,
            None,
            BlockPageDirection::Forward,
            available_for_blocks,
        )?;

        let focus_ord = page.focus_block_ord;
        let msg = &mut response.messages[0];
        msg.total_blocks = total_blocks;
        msg.block_start_index = page.block_start_index;
        msg.block_end_index = page.block_end_index;
        msg.prev_block_cursor = page.prev_block_cursor;
        msg.next_block_cursor = page.next_block_cursor;
        msg.omitted_block_count = total_blocks.saturating_sub(page.blocks.len());
        msg.match_count = page.blocks.iter().map(|b| b.highlights.len()).sum();
        msg.blocks = page.blocks;

        // Exact safety verification pass in case the real JSON differs by a few bytes from budget.
        while serialized_json_len(response) > MAX_WINDOW_RESPONSE_BYTES {
            let msg = &mut response.messages[0];
            if msg.blocks.len() > 1 {
                let focus_pos = focus_ord
                    .and_then(|ford| msg.blocks.iter().position(|b| b.ord == ford))
                    .unwrap_or(0);
                let dist_front = focus_pos;
                let dist_back = msg.blocks.len().saturating_sub(1 + focus_pos);
                if dist_back >= dist_front && msg.blocks.len() - 1 > focus_pos {
                    msg.blocks.pop();
                    msg.block_end_index = msg.block_end_index.saturating_sub(1);
                } else if focus_pos > 0 {
                    msg.blocks.remove(0);
                    msg.block_start_index += 1;
                } else {
                    msg.blocks.pop();
                    msg.block_end_index = msg.block_end_index.saturating_sub(1);
                }
                msg.prev_block_cursor =
                    (msg.block_start_index > 0).then_some(msg.block_start_index);
                msg.next_block_cursor =
                    (msg.block_end_index < total_blocks).then_some(msg.block_end_index);
                msg.omitted_block_count = total_blocks.saturating_sub(msg.blocks.len());
                msg.match_count = msg.blocks.iter().map(|b| b.highlights.len()).sum();
            } else {
                break;
            }
        }

        Ok(())
    }

    /// Expands a >128 KiB content block along exact Unicode character boundaries (FRAMEWORK_V2 §6).
    pub fn get_block_chunk(
        &self,
        rev_id: &str,
        ord: i64,
        start_char: usize,
        max_chars: usize,
    ) -> Result<BlockChunkResponse, CoreError> {
        let body: Option<String> = self
            .conn()
            .query_row(
                "SELECT body FROM content_blocks WHERE rev = ?1 AND ord = ?2",
                params![rev_id, ord],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "load_block_chunk"))?
            .ok_or(CoreError::NotFound("content_block"))?;

        let text_full = body.unwrap_or_default();
        let chars: Vec<(usize, char)> = text_full.char_indices().collect();
        let total_chars = chars.len();
        let bounded_max = max_chars.clamp(1, 65_536);
        let safe_start = start_char.min(total_chars);
        let safe_end = (safe_start + bounded_max).min(total_chars);

        let slice = if safe_start >= total_chars {
            String::new()
        } else {
            let b_start = chars[safe_start].0;
            let b_end = if safe_end < total_chars {
                chars[safe_end].0
            } else {
                text_full.len()
            };
            text_full[b_start..b_end].to_string()
        };

        Ok(BlockChunkResponse {
            rev_id: rev_id.to_string(),
            ord,
            start_char: safe_start,
            end_char: safe_end,
            total_chars,
            has_prev: safe_start > 0,
            has_more: safe_end < total_chars,
            text: slice,
        })
    }

    /// Returns the COMPLETE persisted text of a message for clipboard copying (never truncated preview!).
    pub fn get_message_copy_text(
        &self,
        msg_id: &str,
        format: CopyFormat,
    ) -> Result<String, CoreError> {
        let rev_id = self
            .load_current_rev_id(msg_id)?
            .ok_or(CoreError::NotFound("message_current_revision"))?;
        let blocks = self.load_all_blocks_for_rev(&rev_id)?;
        let mut parts = Vec::new();

        for blk in blocks {
            if blk.visibility == "collapsed" && blk.kind == "reasoning" {
                continue;
            }
            let Some(ref body) = blk.body else {
                continue;
            };
            if body.is_empty() {
                continue;
            }
            match format {
                CopyFormat::Markdown => {
                    if matches!(blk.kind.as_str(), "code" | "artifact") {
                        let lang = blk.language.as_deref().unwrap_or("");
                        parts.push(format!("```{lang}\n{body}\n```"));
                    } else if matches!(blk.kind.as_str(), "image_ref" | "file_ref") {
                        parts.push(format!("[附件引用: {body}]"));
                    } else {
                        parts.push(body.clone());
                    }
                }
                CopyFormat::Plain => {
                    if blk.kind == "code" || blk.kind == "artifact" {
                        parts.push(body.clone());
                    } else if matches!(blk.kind.as_str(), "image_ref" | "file_ref") {
                        parts.push(format!("[附件引用: {body}]"));
                    } else {
                        let elements = parse_safe_markdown(blk.ord, body);
                        let segs = extract_visible_segments(&elements);
                        let plain = segs
                            .into_iter()
                            .map(|s| s.spans.into_iter().map(|(_, t)| t).collect::<String>())
                            .collect::<Vec<_>>()
                            .join("\n");
                        parts.push(plain);
                    }
                }
            }
        }

        Ok(parts.join("\n\n"))
    }

    /// Loads the isolated 3-platform synthetic demo archive (`is_demo = true`), cleanly separated
    /// from personal scopes so it can be wiped in one click (CONFIRM_V01 §2, §3, §5).
    pub fn load_demo_archive(&mut self) -> Result<DemoLoadResult, CoreError> {
        let existing_demo = load_demo_scope_ids(self.conn())?;
        if !existing_demo.is_empty() {
            let mut sorted: Vec<String> = existing_demo.into_iter().collect();
            sorted.sort();
            return Ok(DemoLoadResult {
                already_loaded: true,
                disclosure: ExperimentalDisclosure::synthetic_only(true),
                demo_scope_ids: sorted,
                reports: Vec::new(),
            });
        }

        let demo_defs = [
            ("chatgpt", "演示 · ChatGPT（合成样本）", DEMO_CHATGPT_JSON),
            (
                "deepseek",
                "演示 · DeepSeek（合成样本）",
                DEMO_DEEPSEEK_JSON,
            ),
            ("claude", "演示 · Claude（合成样本）", DEMO_CLAUDE_JSON),
        ];

        let mut demo_scope_ids = HashSet::new();
        let mut ordered_ids = Vec::new();
        let mut reports = Vec::new();

        for (platform, label, json_payload) in demo_defs {
            let scope = self.create_account_scope(platform, label, None)?;
            demo_scope_ids.insert(scope.id.clone());
            ordered_ids.push(scope.id.clone());

            // Register demo scope BEFORE ingesting so `is_demo` isolation is durable immediately.
            {
                let tx = self
                    .conn_mut()
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|e| CoreError::from_sqlite(&e, "begin_register_demo_scope"))?;
                save_demo_scope_ids_tx(&tx, &demo_scope_ids)?;
                tx.commit()
                    .map_err(|e| CoreError::from_sqlite(&e, "commit_register_demo_scope"))?;
            }

            let mut opts = FileImportOptions::for_scope(&scope.id);
            opts.explicit_platform = Some(platform.to_string());
            opts.is_demo = true;
            let report = self.ingest_json_bytes_demo(json_payload.as_bytes(), &opts)?;
            reports.push(report);
        }

        Ok(DemoLoadResult {
            already_loaded: false,
            disclosure: ExperimentalDisclosure::synthetic_only(true),
            demo_scope_ids: ordered_ids,
            reports,
        })
    }

    /// Removes ONLY isolated demo scopes, conversations, messages, and FTS5 entries in a single
    /// atomic transaction; personal scopes and data remain 100% untouched.
    pub fn clear_demo_archive(&mut self) -> Result<DemoClearResult, CoreError> {
        let demo_ids = load_demo_scope_ids(self.conn())?;
        if demo_ids.is_empty() {
            return Ok(DemoClearResult {
                removed_scopes: 0,
                removed_conversations: 0,
                removed_messages: 0,
            });
        }

        let tx = self
            .conn_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::from_sqlite(&e, "begin_clear_demo_tx"))?;

        let mut removed_convs = 0usize;
        let mut removed_msgs = 0usize;

        for scope_id in &demo_ids {
            let conv_ids: Vec<String> = {
                let mut stmt = tx
                    .prepare("SELECT id FROM conversations WHERE scope = ?1")
                    .map_err(|e| CoreError::from_sqlite(&e, "prepare_demo_convs"))?;
                let rows = stmt
                    .query_map(params![scope_id], |r| r.get::<_, String>(0))
                    .map_err(|e| CoreError::from_sqlite(&e, "query_demo_convs"))?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(|e| CoreError::from_sqlite(&e, "collect_demo_convs"))?
            };

            for conv_id in &conv_ids {
                let msg_cnt: i64 = tx
                    .query_row(
                        "SELECT COUNT(*) FROM messages WHERE conv = ?1 AND structural = 0",
                        params![conv_id],
                        |r| r.get(0),
                    )
                    .map_err(|e| CoreError::from_sqlite(&e, "count_demo_msgs"))?;
                removed_msgs += msg_cnt as usize;

                // Secure-delete all FTS5 postings BEFORE deleting conversation rows!
                delete_conversation_from_fts_tx(&tx, conv_id)?;

                tx.execute("DELETE FROM conversations WHERE id = ?1", params![conv_id])
                    .map_err(|e| CoreError::from_sqlite(&e, "delete_demo_conv"))?;
                removed_convs += 1;
            }

            tx.execute(
                "DELETE FROM import_items WHERE run IN (SELECT id FROM import_runs WHERE scope = ?1)",
                params![scope_id],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "delete_demo_import_items"))?;
            tx.execute(
                "DELETE FROM import_runs WHERE scope = ?1",
                params![scope_id],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "delete_demo_import_runs"))?;
            // Retire deletion markers into vault_meta BEFORE deleting them:
            // a later demo reload creates fresh scope ids, and without this
            // a conversation the user deleted from the demo would resurrect.
            {
                let mut stmt = tx
                    .prepare("SELECT tag FROM deletion_markers WHERE scope = ?1")
                    .map_err(|e| CoreError::from_sqlite(&e, "prepare_demo_markers"))?;
                let tags: Vec<Vec<u8>> = stmt
                    .query_map(params![scope_id], |r| r.get::<_, Vec<u8>>(0))
                    .map_err(|e| CoreError::from_sqlite(&e, "query_demo_markers"))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| CoreError::from_sqlite(&e, "collect_demo_markers"))?;
                drop(stmt);
                if !tags.is_empty() {
                    let platform: Option<String> = tx
                        .query_row(
                            "SELECT platform FROM account_scopes WHERE id = ?1",
                            params![scope_id],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(|e| CoreError::from_sqlite(&e, "read_demo_scope_platform"))?;
                    let mut retired = load_demo_retired_markers(&tx)?;
                    for tag in tags {
                        if let Some((_, _, set)) = retired
                            .iter_mut()
                            .find(|(sc, pf, _)| sc == scope_id && *pf == platform)
                        {
                            set.insert(tag);
                        } else {
                            retired.push((
                                scope_id.clone(),
                                platform.clone(),
                                HashSet::from([tag]),
                            ));
                        }
                    }
                    save_demo_retired_markers_tx(&tx, &retired)?;
                }
            }
            tx.execute(
                "DELETE FROM deletion_markers WHERE scope = ?1",
                params![scope_id],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "delete_demo_markers"))?;
            tx.execute(
                "DELETE FROM account_scopes WHERE id = ?1",
                params![scope_id],
            )
            .map_err(|e| CoreError::from_sqlite(&e, "delete_demo_scope"))?;
        }

        let empty = HashSet::new();
        save_demo_scope_ids_tx(&tx, &empty)?;
        touch_index_metadata_tx(&tx)?;

        tx.commit()
            .map_err(|e| CoreError::from_sqlite(&e, "commit_clear_demo_tx"))?;

        Ok(DemoClearResult {
            removed_scopes: demo_ids.len(),
            removed_conversations: removed_convs,
            removed_messages: removed_msgs,
        })
    }

    fn load_current_rev_id(&self, msg_id: &str) -> Result<Option<String>, CoreError> {
        self.conn()
            .query_row(
                "SELECT id FROM message_revisions WHERE msg = ?1 AND state = 'current'",
                params![msg_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "load_current_rev_id"))
    }

    fn load_revision_count(&self, msg_id: &str) -> Result<usize, CoreError> {
        let cnt: i64 = self
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM message_revisions WHERE msg = ?1",
                params![msg_id],
                |r| r.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "load_rev_count"))?;
        Ok(cnt as usize)
    }

    fn load_conv_integrity_stats(&self, conv_id: &str) -> Result<(usize, bool), CoreError> {
        let missing_att: i64 = self
            .conn()
            .query_row(
                "SELECT COUNT(*)
                 FROM content_blocks cb
                 JOIN message_revisions r ON r.id = cb.rev AND r.state = 'current'
                 JOIN messages m ON m.id = r.msg
                 WHERE m.conv = ?1
                   AND cb.availability = 'missing'
                   AND cb.kind IN ('image_ref', 'file_ref')",
                params![conv_id],
                |r| r.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "conv_missing_att_count"))?;
        let unknown_cnt: i64 = self
            .conn()
            .query_row(
                "SELECT COUNT(*)
                 FROM content_blocks cb
                 JOIN message_revisions r ON r.id = cb.rev AND r.state = 'current'
                 JOIN messages m ON m.id = r.msg
                 WHERE m.conv = ?1 AND cb.kind = 'unknown'",
                params![conv_id],
                |r| r.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "conv_unknown_block_count"))?;
        Ok((missing_att as usize, unknown_cnt > 0))
    }

    fn load_all_blocks_for_rev(&self, rev_id: &str) -> Result<Vec<StoredBlockRow>, CoreError> {
        let mut stmt = self
            .conn()
            .prepare(
                "SELECT ord, kind, body, language, visibility, searchable, availability, metadata_json
                 FROM content_blocks
                 WHERE rev = ?1
                 ORDER BY ord ASC",
            )
            .map_err(|e| CoreError::from_sqlite(&e, "prepare_all_blocks_for_rev"))?;
        let rows = stmt
            .query_map(params![rev_id], |r| {
                Ok(StoredBlockRow {
                    ord: r.get(0)?,
                    kind: r.get(1)?,
                    body: r.get(2)?,
                    language: r.get(3)?,
                    visibility: r.get(4)?,
                    searchable: r.get::<_, i64>(5)? == 1,
                    availability: r.get(6)?,
                    metadata_json: r.get(7)?,
                })
            })
            .map_err(|e| CoreError::from_sqlite(&e, "query_all_blocks_for_rev"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::from_sqlite(&e, "collect_all_blocks_for_rev"))
    }
}

struct StoredBlockRow {
    ord: i64,
    kind: String,
    body: Option<String>,
    language: Option<String>,
    visibility: String,
    searchable: bool,
    availability: String,
    metadata_json: String,
}

fn render_content_block(
    rev_id: &str,
    blk: StoredBlockRow,
    compiled_hl: Option<&CompiledQuery>,
) -> RenderedContentBlock {
    render_content_block_with_budget(rev_id, &blk, compiled_hl, None)
}

fn render_content_block_with_budget(
    rev_id: &str,
    blk: &StoredBlockRow,
    compiled_hl: Option<&CompiledQuery>,
    override_max_chars: Option<usize>,
) -> RenderedContentBlock {
    let title = serde_json::from_str::<serde_json::Value>(&blk.metadata_json)
        .ok()
        .and_then(|v| {
            v.get("title")
                .or_else(|| v.get("original_name"))
                .and_then(|s| s.as_str())
                .map(ToOwned::to_owned)
        });

    let Some(ref body_full) = blk.body else {
        return RenderedContentBlock {
            rev_id: rev_id.to_string(),
            ord: blk.ord,
            kind: blk.kind.clone(),
            language: blk.language.clone(),
            visibility: blk.visibility.clone(),
            availability: blk.availability.clone(),
            searchable: blk.searchable,
            title,
            truncated: false,
            total_chars: 0,
            preview_start_char: 0,
            preview_end_char: 0,
            has_prev_chunk: false,
            has_next_chunk: false,
            elements: Vec::new(),
            highlights: Vec::new(),
        };
    };

    let total_chars = body_full.chars().count();
    let active_hl = if blk.searchable { compiled_hl } else { None };
    let effective_limit = match override_max_chars {
        Some(limit) if limit < total_chars => Some(limit),
        _ if body_full.len() > LARGE_BLOCK_PREVIEW_THRESHOLD_BYTES => {
            Some(LARGE_BLOCK_PREVIEW_CHARS)
        }
        _ => None,
    };

    let (body_slice, truncated, preview_start_char, preview_end_char) =
        if let Some(max_chars) = effective_limit {
            let (slice, start_c, end_c) = slice_large_block_preview(
                &blk.kind,
                blk.language.as_deref(),
                body_full,
                active_hl,
                max_chars,
            );
            let is_trunc = start_c > 0 || end_c < total_chars;
            (slice, is_trunc, start_c, end_c)
        } else {
            (body_full.clone(), false, 0, total_chars)
        };

    let elements = build_block_elements(blk.ord, &blk.kind, blk.language.as_deref(), &body_slice);
    let mut highlights = Vec::new();
    if let Some(compiled) = active_hl {
        for seg in extract_visible_segments(&elements) {
            let mapped = MappedSegment::from_segment(&seg);
            for term in &compiled.terms {
                highlights.extend(mapped.find_highlights(term));
            }
        }
        highlights = merge_highlight_ranges(highlights);
    }

    RenderedContentBlock {
        rev_id: rev_id.to_string(),
        ord: blk.ord,
        kind: blk.kind.clone(),
        language: blk.language.clone(),
        visibility: blk.visibility.clone(),
        availability: blk.availability.clone(),
        searchable: blk.searchable,
        title,
        truncated,
        total_chars,
        preview_start_char,
        preview_end_char,
        has_prev_chunk: preview_start_char > 0,
        has_next_chunk: preview_end_char < total_chars,
        elements,
        highlights,
    }
}

/// Raw-offset-aware span emitted when mapping visible Markdown text back to exact source bytes (B3-03).
struct RawVisibleSpan {
    visible_text: String,
    text_byte_start: usize,
    syntax_byte_start: usize,
    syntax_byte_end: usize,
    is_wrapped: bool,
    is_synthetic: bool,
}

/// Builds an O(len) lookup table mapping UTF-16 code-unit offsets to UTF-8 byte offsets.
fn build_utf16_to_utf8_table(s: &str) -> Vec<usize> {
    let mut table = Vec::with_capacity(s.len() + 1);
    for (byte_idx, ch) in s.char_indices() {
        for _ in 0..ch.len_utf16() {
            table.push(byte_idx);
        }
    }
    table.push(s.len());
    table
}

/// Extracts inline spans with exact raw byte ranges mirroring `parse_inline_spans` (B3-03).
fn parse_inline_spans_with_raw_offsets(text: &str, base_byte: usize) -> Vec<RawVisibleSpan> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut plain_start: Option<usize> = None;

    let flush_plain =
        |p_start: &mut Option<usize>, end_i: usize, dest: &mut Vec<RawVisibleSpan>| {
            if let Some(s) = p_start.take() {
                if end_i > s {
                    dest.push(RawVisibleSpan {
                        visible_text: text[s..end_i].to_string(),
                        text_byte_start: base_byte + s,
                        syntax_byte_start: base_byte + s,
                        syntax_byte_end: base_byte + end_i,
                        is_wrapped: false,
                        is_synthetic: false,
                    });
                }
            }
        };

    while i < bytes.len() {
        // 1. Inline code: `...`
        if bytes[i] == b'`' {
            if let Some(rel_end) = text[i + 1..].find('`') {
                if rel_end > 0 {
                    flush_plain(&mut plain_start, i, &mut out);
                    out.push(RawVisibleSpan {
                        visible_text: text[i + 1..i + 1 + rel_end].to_string(),
                        text_byte_start: base_byte + i + 1,
                        syntax_byte_start: base_byte + i,
                        syntax_byte_end: base_byte + i + rel_end + 2,
                        is_wrapped: true,
                        is_synthetic: false,
                    });
                    i += rel_end + 2;
                    continue;
                }
            }
        }

        // 2. Bold: **...** or __...__
        if i + 1 < bytes.len()
            && ((bytes[i] == b'*' && bytes[i + 1] == b'*')
                || (bytes[i] == b'_' && bytes[i + 1] == b'_'))
        {
            let delim = &text[i..i + 2];
            if let Some(rel_end) = text[i + 2..].find(delim) {
                if rel_end > 0 && !text[i + 2..i + 2 + rel_end].contains('\n') {
                    flush_plain(&mut plain_start, i, &mut out);
                    out.push(RawVisibleSpan {
                        visible_text: text[i + 2..i + 2 + rel_end].to_string(),
                        text_byte_start: base_byte + i + 2,
                        syntax_byte_start: base_byte + i,
                        syntax_byte_end: base_byte + i + rel_end + 4,
                        is_wrapped: true,
                        is_synthetic: false,
                    });
                    i += rel_end + 4;
                    continue;
                }
            }
        }

        // 3. Emphasis: *...*
        if bytes[i] == b'*' {
            if let Some(rel_end) = text[i + 1..].find('*') {
                if rel_end > 0 && !text[i + 1..i + 1 + rel_end].contains('\n') {
                    flush_plain(&mut plain_start, i, &mut out);
                    out.push(RawVisibleSpan {
                        visible_text: text[i + 1..i + 1 + rel_end].to_string(),
                        text_byte_start: base_byte + i + 1,
                        syntax_byte_start: base_byte + i,
                        syntax_byte_end: base_byte + i + rel_end + 2,
                        is_wrapped: true,
                        is_synthetic: false,
                    });
                    i += rel_end + 2;
                    continue;
                }
            }
        }

        // 4. Inline image: ![alt](url)
        if i + 1 < bytes.len() && bytes[i] == b'!' && bytes[i + 1] == b'[' {
            if let Some(rel_mid) = text[i + 2..].find("](") {
                let after_mid = i + 2 + rel_mid + 2;
                if let Some(rel_end) = text[after_mid..].find(')') {
                    let alt = &text[i + 2..i + 2 + rel_mid];
                    flush_plain(&mut plain_start, i, &mut out);
                    let placeholder = if alt.is_empty() {
                        "[远程图片占位]".to_string()
                    } else {
                        format!("[远程图片占位: {alt}]")
                    };
                    out.push(RawVisibleSpan {
                        visible_text: placeholder,
                        text_byte_start: base_byte + i,
                        syntax_byte_start: base_byte + i,
                        syntax_byte_end: base_byte + after_mid + rel_end + 1,
                        is_wrapped: true,
                        is_synthetic: true,
                    });
                    i = after_mid + rel_end + 1;
                    continue;
                }
            }
        }

        // 5. Link: [label](url)
        if bytes[i] == b'[' {
            if let Some(rel_mid) = text[i + 1..].find("](") {
                let after_mid = i + 1 + rel_mid + 2;
                if let Some(rel_end) = text[after_mid..].find(')') {
                    let label = &text[i + 1..i + 1 + rel_mid];
                    if !label.is_empty() && !label.contains('\n') {
                        flush_plain(&mut plain_start, i, &mut out);
                        out.push(RawVisibleSpan {
                            visible_text: label.to_string(),
                            text_byte_start: base_byte + i + 1,
                            syntax_byte_start: base_byte + i,
                            syntax_byte_end: base_byte + after_mid + rel_end + 1,
                            is_wrapped: true,
                            is_synthetic: false,
                        });
                        i = after_mid + rel_end + 1;
                        continue;
                    }
                }
            }
        }

        if plain_start.is_none() {
            plain_start = Some(i);
        }
        let ch = text[i..].chars().next().expect("valid utf8 boundary");
        i += ch.len_utf8();
    }

    flush_plain(&mut plain_start, bytes.len(), &mut out);
    out
}

fn slice_offset_in(parent: &str, child: &str) -> usize {
    child.as_ptr() as usize - parent.as_ptr() as usize
}

/// Extracts all visible text segments of a block paired with exact raw byte offsets in `full`.
fn extract_raw_mapped_segments(kind: &str, full: &str) -> Vec<Vec<RawVisibleSpan>> {
    if matches!(
        kind,
        "code" | "artifact" | "image_ref" | "file_ref" | "unknown"
    ) {
        return vec![vec![RawVisibleSpan {
            visible_text: full.to_string(),
            text_byte_start: 0,
            syntax_byte_start: 0,
            syntax_byte_end: full.len(),
            is_wrapped: false,
            is_synthetic: false,
        }]];
    }

    let lines = split_lines_preserving_endings(full);
    let mut segments: Vec<Vec<RawVisibleSpan>> = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let line_no_end = strip_line_ending(lines[i]);
        let trimmed = line_no_end.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // 1. Fenced code block
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let fence_char = trimmed.as_bytes()[0] as char;
            let fence_len = trimmed.chars().take_while(|&c| c == fence_char).count();
            i += 1;
            let code_start = if i < lines.len() {
                slice_offset_in(full, lines[i])
            } else {
                full.len()
            };
            let mut code_end = code_start;
            while i < lines.len() {
                let inner_trim = strip_line_ending(lines[i]).trim();
                let is_close =
                    inner_trim.chars().all(|c| c == fence_char) && inner_trim.len() >= fence_len;
                if is_close {
                    i += 1;
                    break;
                }
                code_end = slice_offset_in(full, lines[i]) + lines[i].len();
                i += 1;
            }
            let raw_code = &full[code_start..code_end];
            let trimmed_code = raw_code
                .strip_suffix("\r\n")
                .or_else(|| raw_code.strip_suffix('\n'))
                .unwrap_or(raw_code);
            if !trimmed_code.is_empty() {
                segments.push(vec![RawVisibleSpan {
                    visible_text: trimmed_code.to_string(),
                    text_byte_start: code_start,
                    syntax_byte_start: code_start,
                    syntax_byte_end: code_start + trimmed_code.len(),
                    is_wrapped: false,
                    is_synthetic: false,
                }]);
            }
            continue;
        }

        // 2. Standalone image placeholder
        if let Some((alt, _)) = parse_standalone_image_line(trimmed) {
            let line_start = slice_offset_in(full, lines[i]);
            segments.push(vec![RawVisibleSpan {
                visible_text: alt,
                text_byte_start: line_start,
                syntax_byte_start: line_start,
                syntax_byte_end: line_start + lines[i].len(),
                is_wrapped: true,
                is_synthetic: true,
            }]);
            i += 1;
            continue;
        }

        // 3. Heading
        if let Some((_, rest)) = parse_heading_line(line_no_end) {
            let base = slice_offset_in(full, rest);
            segments.push(parse_inline_spans_with_raw_offsets(rest, base));
            i += 1;
            continue;
        }

        // 4. Table
        if i + 1 < lines.len()
            && trimmed.contains('|')
            && is_table_separator(strip_line_ending(lines[i + 1]).trim())
        {
            for cell in split_table_cells(trimmed) {
                let base = slice_offset_in(full, cell);
                segments.push(parse_inline_spans_with_raw_offsets(cell, base));
            }
            i += 2;
            while i < lines.len() {
                let row_trim = strip_line_ending(lines[i]).trim();
                if row_trim.is_empty() || !row_trim.contains('|') {
                    break;
                }
                for cell in split_table_cells(row_trim) {
                    let base = slice_offset_in(full, cell);
                    segments.push(parse_inline_spans_with_raw_offsets(cell, base));
                }
                i += 1;
            }
            continue;
        }

        // 5. Blockquote
        if trimmed.starts_with('>') {
            let mut q_spans = Vec::new();
            while i < lines.len() {
                let lc = strip_line_ending(lines[i]);
                let t = lc.trim_start();
                if !t.starts_with('>') {
                    break;
                }
                let stripped = t
                    .strip_prefix("> ")
                    .or_else(|| t.strip_prefix('>'))
                    .unwrap_or(t);
                if !q_spans.is_empty() {
                    let sep_b = slice_offset_in(full, lines[i]);
                    q_spans.push(RawVisibleSpan {
                        visible_text: "\n".to_string(),
                        text_byte_start: sep_b,
                        syntax_byte_start: sep_b,
                        syntax_byte_end: sep_b,
                        is_wrapped: false,
                        is_synthetic: true,
                    });
                }
                let base = slice_offset_in(full, stripped);
                q_spans.extend(parse_inline_spans_with_raw_offsets(stripped, base));
                i += 1;
            }
            if !q_spans.is_empty() {
                segments.push(q_spans);
            }
            continue;
        }

        // 6. List
        if let Some((ordered, _)) = parse_list_item_line(line_no_end) {
            while i < lines.len() {
                let Some((item_ord, body)) = parse_list_item_line(strip_line_ending(lines[i]))
                else {
                    break;
                };
                if item_ord != ordered {
                    break;
                }
                let base = slice_offset_in(full, body);
                segments.push(parse_inline_spans_with_raw_offsets(body, base));
                i += 1;
            }
            continue;
        }

        // 7. Paragraph (contiguous subslice of `full`, zero reallocation!)
        let para_start = slice_offset_in(full, lines[i]);
        let mut para_end = para_start;
        while i < lines.len() {
            let cur_raw = lines[i];
            let cur_trim = strip_line_ending(cur_raw).trim();
            if cur_trim.is_empty() {
                break;
            }
            if para_end > para_start
                && (cur_trim.starts_with("```")
                    || cur_trim.starts_with("~~~")
                    || cur_trim.starts_with('>')
                    || parse_heading_line(strip_line_ending(cur_raw)).is_some()
                    || parse_list_item_line(strip_line_ending(cur_raw)).is_some()
                    || parse_standalone_image_line(cur_trim).is_some()
                    || (i + 1 < lines.len()
                        && cur_trim.contains('|')
                        && is_table_separator(strip_line_ending(lines[i + 1]).trim())))
            {
                break;
            }
            para_end = slice_offset_in(full, cur_raw) + cur_raw.len();
            i += 1;
        }
        let para_raw = &full[para_start..para_end];
        let para_clean = para_raw
            .strip_suffix("\r\n")
            .or_else(|| para_raw.strip_suffix('\n'))
            .unwrap_or(para_raw);
        if !para_clean.is_empty() {
            segments.push(parse_inline_spans_with_raw_offsets(para_clean, para_start));
        }
    }

    segments
}

/// Converts a `MappedSegment` hit range list into raw source byte ranges in O(N) time.
fn highlight_ranges_to_raw_byte_span(
    spans: &[RawVisibleSpan],
    hits: &[HighlightRange],
) -> Vec<(usize, usize)> {
    let mut raw_hits: Vec<(usize, usize)> = Vec::new();
    let mut u16_tables: HashMap<usize, Vec<usize>> = HashMap::new();
    for h in hits {
        let Ok(span_idx) = h.node_id.parse::<usize>() else {
            continue;
        };
        let Some(sp) = spans.get(span_idx) else {
            continue;
        };
        let (b_start, b_end) = if sp.is_synthetic {
            (sp.syntax_byte_start, sp.syntax_byte_end)
        } else if sp.is_wrapped {
            // Keep enclosing Markdown delimiters (`**文**`, `` `code` ``, `[a](b)`) intact!
            (sp.syntax_byte_start, sp.syntax_byte_end)
        } else {
            let table = u16_tables
                .entry(span_idx)
                .or_insert_with(|| build_utf16_to_utf8_table(&sp.visible_text));
            let max_idx = table.len().saturating_sub(1);
            let rel_s = table[h.start_utf16.min(max_idx)];
            let rel_e = table[h.end_utf16.min(max_idx)];
            (sp.text_byte_start + rel_s, sp.text_byte_start + rel_e)
        };
        if b_end >= b_start {
            // Coalesce adjacent spans belonging to the same cross-delimiter match (e.g. `中` + `**文**`).
            if let Some(last) = raw_hits.last_mut() {
                if b_start <= last.1 + 4 {
                    last.1 = last.1.max(b_end);
                    continue;
                }
            }
            raw_hits.push((b_start, b_end));
        }
    }
    raw_hits
}

/// Computes a safe preview window `[start_char, end_char)` guaranteed to contain the best real
/// visible-text match (after Markdown merging and Unicode NFC normalization) (B3-03).
fn slice_large_block_preview(
    kind: &str,
    _language: Option<&str>,
    full: &str,
    compiled_hl: Option<&CompiledQuery>,
    max_chars: usize,
) -> (String, usize, usize) {
    let chars: Vec<(usize, char)> = full.char_indices().collect();
    let total_chars = chars.len();
    if total_chars <= max_chars {
        return (full.to_string(), 0, total_chars);
    }

    let byte_to_char = |byte_pos: usize| -> usize {
        if byte_pos >= full.len() {
            total_chars
        } else {
            chars
                .binary_search_by_key(&byte_pos, |&(b, _)| b)
                .unwrap_or_else(|i| i)
        }
    };

    let mut chosen_hit_chars: Option<(usize, usize)> = None;

    let raw_segments = if compiled_hl.is_some() {
        extract_raw_mapped_segments(kind, full)
    } else {
        Vec::new()
    };

    if let Some(compiled) = compiled_hl {
        let mut exact_hits: Vec<(usize, usize)> = Vec::new();
        let mut term_hits: Vec<(usize, usize, usize)> = Vec::new();

        let full_phrase_term = (compiled.terms.len() > 1).then(|| CompiledTerm {
            norm_text: compiled.full_norm.clone(),
        });

        for seg_spans in &raw_segments {
            if seg_spans.is_empty() {
                continue;
            }
            let node_ids: Vec<String> = (0..seg_spans.len()).map(|idx| idx.to_string()).collect();
            let vis = VisibleSegment {
                spans: node_ids
                    .iter()
                    .zip(seg_spans.iter())
                    .map(|(nid, sp)| (nid.as_str(), sp.visible_text.as_str()))
                    .collect(),
            };
            let mapped = MappedSegment::from_segment(&vis);

            if let Some(ref phrase_t) = full_phrase_term {
                let hits = mapped.find_highlights(phrase_t);
                for (bs, be) in highlight_ranges_to_raw_byte_span(seg_spans, &hits) {
                    exact_hits.push((byte_to_char(bs), byte_to_char(be)));
                }
            }

            for (t_idx, term) in compiled.terms.iter().enumerate() {
                let hits = mapped.find_highlights(term);
                for (bs, be) in highlight_ranges_to_raw_byte_span(seg_spans, &hits) {
                    term_hits.push((byte_to_char(bs), byte_to_char(be), t_idx));
                }
            }
        }

        if let Some(&(s, e)) = exact_hits.first() {
            chosen_hit_chars = Some((s, e));
        } else if !term_hits.is_empty() {
            term_hits.sort_by_key(|&(s, e, _)| (s, e));
            // Choose the hit window covering the maximum distinct query terms within `max_chars`.
            let mut best_distinct = 0usize;
            let mut best_span = (term_hits[0].0, term_hits[0].1);
            for (idx, &(s, e, _)) in term_hits.iter().enumerate() {
                let win_limit = s.saturating_add(max_chars);
                let mut seen = HashSet::new();
                let mut cluster_end = e;
                for &(s2, e2, t2) in &term_hits[idx..] {
                    if e2 > win_limit {
                        break;
                    }
                    seen.insert(t2);
                    cluster_end = cluster_end.max(e2);
                    let _ = s2;
                }
                if seen.len() > best_distinct {
                    best_distinct = seen.len();
                    best_span = (s, cluster_end);
                    if best_distinct == compiled.terms.len() {
                        break;
                    }
                }
            }
            chosen_hit_chars = Some(best_span);
        }
    }

    let (mut start_c, mut end_c) = if let Some((hit_s, hit_e)) = chosen_hit_chars {
        let hit_len = hit_e.saturating_sub(hit_s);
        if hit_len >= max_chars {
            let s = hit_s.min(total_chars.saturating_sub(max_chars));
            (s, (s + max_chars).min(total_chars))
        } else {
            let lead = ((max_chars - hit_len) / 4).min(hit_s);
            let mut s = hit_s.saturating_sub(lead);
            let mut e = (s + max_chars).min(total_chars);
            if e == total_chars {
                s = total_chars.saturating_sub(max_chars);
            }
            if hit_e > e {
                e = hit_e.min(total_chars);
                s = e.saturating_sub(max_chars);
            }
            if hit_s < s {
                s = hit_s;
                e = (s + max_chars).min(total_chars);
            }
            (s, e)
        }
    } else {
        (0, max_chars.min(total_chars))
    };

    // Avoid cutting through an inline Markdown delimiter (`**`, `` ` ``, `[...]`) at slice edges,
    // which could corrupt parsing of the matched hit while keeping exact non-overlapping cursors.
    if !raw_segments.is_empty() {
        let (hit_s, hit_e) = chosen_hit_chars.unwrap_or((start_c, start_c));
        for seg in &raw_segments {
            for sp in seg {
                if !sp.is_wrapped {
                    continue;
                }
                let sp_s = byte_to_char(sp.syntax_byte_start);
                let sp_e = byte_to_char(sp.syntax_byte_end);
                if start_c > 0 && sp_s < start_c && start_c < sp_e && sp_e <= hit_s {
                    start_c = sp_e;
                }
                if end_c < total_chars && sp_s < end_c && end_c < sp_e && sp_s >= hit_e {
                    end_c = sp_s;
                }
            }
        }
        if end_c <= start_c {
            end_c = (start_c + max_chars).min(total_chars);
        }
    }

    let b_start = chars[start_c].0;
    let b_end = if end_c < total_chars {
        chars[end_c].0
    } else {
        full.len()
    };
    (full[b_start..b_end].to_string(), start_c, end_c)
}

fn serialized_json_len<T: serde::Serialize>(value: &T) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |v| v.len())
}

struct AssembledBlocksPage {
    blocks: Vec<RenderedContentBlock>,
    block_start_index: usize,
    block_end_index: usize,
    prev_block_cursor: Option<usize>,
    next_block_cursor: Option<usize>,
    focus_block_ord: Option<i64>,
}

/// Checks quickly whether a single raw block contains any match for `compiled` (for choosing initial focus block).
fn raw_block_matches_query(blk: &StoredBlockRow, compiled: &CompiledQuery) -> bool {
    if !blk.searchable {
        return false;
    }
    let Some(ref body) = blk.body else {
        return false;
    };
    if body.trim().is_empty() {
        return false;
    }
    let raw_segs = extract_raw_mapped_segments(&blk.kind, body);
    for seg_spans in &raw_segs {
        if seg_spans.is_empty() {
            continue;
        }
        let node_ids: Vec<String> = (0..seg_spans.len()).map(|idx| idx.to_string()).collect();
        let vis = VisibleSegment {
            spans: node_ids
                .iter()
                .zip(seg_spans.iter())
                .map(|(nid, sp)| (nid.as_str(), sp.visible_text.as_str()))
                .collect(),
        };
        let mapped = MappedSegment::from_segment(&vis);
        for term in &compiled.terms {
            if !mapped.find_highlights(term).is_empty() {
                return true;
            }
        }
    }
    false
}

/// Shrinks a single oversized rendered block via geometric halving until it strictly fits `max_bytes`.
fn fit_single_block_to_budget(
    rev_id: &str,
    raw_blk: &StoredBlockRow,
    compiled_hl: Option<&CompiledQuery>,
    max_bytes: usize,
) -> Result<RenderedContentBlock, CoreError> {
    let mut rendered = render_content_block_with_budget(rev_id, raw_blk, compiled_hl, None);
    if serialized_json_len(&rendered) < max_bytes {
        return Ok(rendered);
    }

    let mut cur_chars = rendered
        .preview_end_char
        .saturating_sub(rendered.preview_start_char)
        .max(1);

    // Geometric halving guarantees convergence in <= log2(cur_chars) <= 24 steps.
    while cur_chars > 1 && serialized_json_len(&rendered) >= max_bytes {
        cur_chars /= 2;
        rendered = render_content_block_with_budget(rev_id, raw_blk, compiled_hl, Some(cur_chars));
    }

    if serialized_json_len(&rendered) >= max_bytes && !rendered.highlights.is_empty() {
        rendered.highlights.truncate(16);
    }

    if serialized_json_len(&rendered) >= max_bytes {
        return Err(CoreError::SecurityLimitExceeded(
            "single block exceeds 1 MiB response budget even at minimal slice",
        ));
    }
    Ok(rendered)
}

/// Assembles a contiguous, non-overlapping page of blocks strictly within `available_bytes` (B3-04).
fn assemble_blocks_page_within_budget(
    rev_id: &str,
    raw_blocks: &[StoredBlockRow],
    compiled_hl: Option<&CompiledQuery>,
    cursor_opt: Option<usize>,
    direction: BlockPageDirection,
    available_bytes: usize,
) -> Result<AssembledBlocksPage, CoreError> {
    let total = raw_blocks.len();
    if total == 0 {
        return Ok(AssembledBlocksPage {
            blocks: Vec::new(),
            block_start_index: 0,
            block_end_index: 0,
            prev_block_cursor: None,
            next_block_cursor: None,
            focus_block_ord: None,
        });
    }

    match (cursor_opt, direction) {
        (Some(cursor), BlockPageDirection::Forward) => {
            let start = cursor.min(total);
            if start >= total {
                return Ok(AssembledBlocksPage {
                    blocks: Vec::new(),
                    block_start_index: total,
                    block_end_index: total,
                    prev_block_cursor: (total > 0).then_some(total),
                    next_block_cursor: None,
                    focus_block_ord: None,
                });
            }
            let mut page = Vec::new();
            let mut used = 0usize;
            let mut end = start;
            for (idx, raw_blk) in raw_blocks.iter().enumerate().skip(start) {
                let mut rendered =
                    render_content_block_with_budget(rev_id, raw_blk, compiled_hl, None);
                let mut blk_bytes = serialized_json_len(&rendered) + 1;
                if page.is_empty() && blk_bytes > available_bytes {
                    rendered =
                        fit_single_block_to_budget(rev_id, raw_blk, compiled_hl, available_bytes)?;
                    page.push(rendered);
                    end = idx + 1;
                    break;
                }
                if used.saturating_add(blk_bytes) <= available_bytes {
                    used = used.saturating_add(blk_bytes);
                    page.push(rendered);
                    end = idx + 1;
                } else {
                    break;
                }
                let _ = &mut blk_bytes;
            }
            Ok(AssembledBlocksPage {
                focus_block_ord: page.first().map(|b| b.ord),
                blocks: page,
                block_start_index: start,
                block_end_index: end,
                prev_block_cursor: (start > 0).then_some(start),
                next_block_cursor: (end < total).then_some(end),
            })
        }
        (Some(cursor), BlockPageDirection::Backward) => {
            let end = cursor.min(total);
            if end == 0 {
                return Ok(AssembledBlocksPage {
                    blocks: Vec::new(),
                    block_start_index: 0,
                    block_end_index: 0,
                    prev_block_cursor: None,
                    next_block_cursor: (total > 0).then_some(0),
                    focus_block_ord: None,
                });
            }
            let mut rev_page = Vec::new();
            let mut used = 0usize;
            let mut start = end;
            for idx in (0..end).rev() {
                let raw_blk = &raw_blocks[idx];
                let mut rendered =
                    render_content_block_with_budget(rev_id, raw_blk, compiled_hl, None);
                let blk_bytes = serialized_json_len(&rendered) + 1;
                if rev_page.is_empty() && blk_bytes > available_bytes {
                    rendered =
                        fit_single_block_to_budget(rev_id, raw_blk, compiled_hl, available_bytes)?;
                    rev_page.push(rendered);
                    start = idx;
                    break;
                }
                if used.saturating_add(blk_bytes) <= available_bytes {
                    used = used.saturating_add(blk_bytes);
                    rev_page.push(rendered);
                    start = idx;
                } else {
                    break;
                }
            }
            rev_page.reverse();
            Ok(AssembledBlocksPage {
                focus_block_ord: rev_page.last().map(|b| b.ord),
                blocks: rev_page,
                block_start_index: start,
                block_end_index: end,
                prev_block_cursor: (start > 0).then_some(start),
                next_block_cursor: (end < total).then_some(end),
            })
        }
        (None, _) => {
            // Initial load: anchor on the first hit block (or block 0 if no highlight query).
            let focus_idx = compiled_hl
                .and_then(|c| {
                    raw_blocks
                        .iter()
                        .position(|blk| raw_block_matches_query(blk, c))
                })
                .unwrap_or(0);
            let focus_ord = raw_blocks[focus_idx].ord;

            let mut forward = Vec::new();
            let mut used = 0usize;
            let mut end = focus_idx;
            for (idx, raw_blk) in raw_blocks.iter().enumerate().skip(focus_idx) {
                let mut rendered =
                    render_content_block_with_budget(rev_id, raw_blk, compiled_hl, None);
                let blk_bytes = serialized_json_len(&rendered) + 1;
                if forward.is_empty() && blk_bytes > available_bytes {
                    rendered =
                        fit_single_block_to_budget(rev_id, raw_blk, compiled_hl, available_bytes)?;
                    used = serialized_json_len(&rendered) + 1;
                    forward.push(rendered);
                    end = idx + 1;
                    break;
                }
                if used.saturating_add(blk_bytes) <= available_bytes {
                    used = used.saturating_add(blk_bytes);
                    forward.push(rendered);
                    end = idx + 1;
                } else {
                    break;
                }
            }

            // Fill preceding blocks backwards from focus_idx - 1 while budget remains.
            let mut prefix_rev = Vec::new();
            let mut start = focus_idx;
            if focus_idx > 0 && used < available_bytes {
                for idx in (0..focus_idx).rev() {
                    let raw_blk = &raw_blocks[idx];
                    let rendered =
                        render_content_block_with_budget(rev_id, raw_blk, compiled_hl, None);
                    let blk_bytes = serialized_json_len(&rendered) + 1;
                    if used.saturating_add(blk_bytes) <= available_bytes {
                        used = used.saturating_add(blk_bytes);
                        prefix_rev.push(rendered);
                        start = idx;
                    } else {
                        break;
                    }
                }
            }
            prefix_rev.reverse();
            prefix_rev.extend(forward);

            Ok(AssembledBlocksPage {
                focus_block_ord: Some(focus_ord),
                blocks: prefix_rev,
                block_start_index: start,
                block_end_index: end,
                prev_block_cursor: (start > 0).then_some(start),
                next_block_cursor: (end < total).then_some(end),
            })
        }
    }
}

fn build_path_to_leaf<T: HasParentId>(
    all: &[T],
    by_id: &HashMap<&str, usize>,
    leaf_idx: usize,
) -> Vec<usize> {
    let mut path = Vec::new();
    let mut visited = HashSet::new();
    let mut cur = Some(leaf_idx);
    while let Some(idx) = cur {
        if !visited.insert(idx) {
            break;
        }
        path.push(idx);
        cur = all[idx].parent_id().and_then(|pid| by_id.get(pid).copied());
    }
    path.reverse();
    path
}

fn build_path_through_node<T: HasParentId>(
    all: &[T],
    by_id: &HashMap<&str, usize>,
    children_of: &HashMap<Option<&str>, Vec<usize>>,
    anchor_idx: usize,
) -> Vec<usize> {
    let mut path = build_path_to_leaf(all, by_id, anchor_idx);
    let mut visited: HashSet<usize> = path.iter().copied().collect();
    let mut cur = anchor_idx;
    while let Some(children) = children_of.get(&Some(all[cur].node_id())) {
        let Some(&next_idx) = children.first() else {
            break;
        };
        if !visited.insert(next_idx) {
            break;
        }
        path.push(next_idx);
        cur = next_idx;
    }
    path
}

trait HasParentId {
    fn node_id(&self) -> &str;
    fn parent_id(&self) -> Option<&str>;
}

// Implement `HasParentId` cleanly via a wrapper inside `get_messages_window`:
// Wait — `RawMsgMeta` is local to `get_messages_window`, so define module-level struct instead!
struct WindowGraphNode {
    id: String,
    parent_id: Option<String>,
    role: String,
    structural: bool,
    active: Option<bool>,
    model: Option<String>,
    created_at: Option<i64>,
    time_precision: String,
    source_date: Option<String>,
}

impl HasParentId for WindowGraphNode {
    fn node_id(&self) -> &str {
        &self.id
    }
    fn parent_id(&self) -> Option<&str> {
        self.parent_id.as_deref()
    }
}

fn merge_conv_hit(by_conv: &mut HashMap<String, AggregatedConv>, new_hit: SearchHit, bm25: f64) {
    match by_conv.get_mut(&new_hit.conv_id) {
        Some(existing) => {
            existing.hit.hit_count += 1;
            if existing.hit.title_highlights.is_empty() && !new_hit.title_highlights.is_empty() {
                existing.hit.title_highlights = new_hit.title_highlights.clone();
            }
            // If existing hit is a title-only hit (best_msg_id == None) and new_hit is a body hit,
            // keep rank_tier=0 while enriching anchor message & snippet so clicking jumps straight to hit!
            if existing.hit.best_msg_id.is_none() && new_hit.best_msg_id.is_some() {
                existing.hit.best_msg_id = new_hit.best_msg_id.clone();
                existing.hit.best_role = new_hit.best_role.clone();
                existing.hit.best_branch_active = new_hit.best_branch_active;
                existing.hit.snippet_text = new_hit.snippet_text.clone();
                existing.hit.snippet_highlights = new_hit.snippet_highlights.clone();
            }
            let new_is_better = new_hit.rank_tier < existing.hit.rank_tier
                || (new_hit.rank_tier == existing.hit.rank_tier && bm25 < existing.best_bm25);
            if new_is_better {
                let count = existing.hit.hit_count;
                let kept_title_hl = if new_hit.title_highlights.is_empty() {
                    existing.hit.title_highlights.clone()
                } else {
                    new_hit.title_highlights.clone()
                };
                let prev_msg_id = existing.hit.best_msg_id.clone();
                let prev_role = existing.hit.best_role.clone();
                let prev_active = existing.hit.best_branch_active;
                let prev_snip = existing.hit.snippet_text.clone();
                let prev_snip_hl = existing.hit.snippet_highlights.clone();

                existing.hit = new_hit;
                existing.hit.hit_count = count;
                existing.hit.title_highlights = kept_title_hl;
                if existing.hit.best_msg_id.is_none() && prev_msg_id.is_some() {
                    existing.hit.best_msg_id = prev_msg_id;
                    existing.hit.best_role = prev_role;
                    existing.hit.best_branch_active = prev_active;
                    existing.hit.snippet_text = prev_snip;
                    existing.hit.snippet_highlights = prev_snip_hl;
                }
                existing.best_bm25 = bm25;
            }
        }
        None => {
            let key = new_hit.conv_id.clone();
            by_conv.insert(
                key,
                AggregatedConv {
                    hit: new_hit,
                    best_bm25: bm25,
                },
            );
        }
    }
}

fn compare_aggregated(a: &AggregatedConv, b: &AggregatedConv, sort: SearchSort) -> Ordering {
    let ts_a = a.hit.updated_at.or(a.hit.created_at);
    let ts_b = b.hit.updated_at.or(b.hit.created_at);
    match sort {
        SearchSort::Relevance => a
            .hit
            .rank_tier
            .cmp(&b.hit.rank_tier)
            .then_with(|| a.best_bm25.total_cmp(&b.best_bm25))
            .then_with(|| compare_opt_ts_desc(ts_a, ts_b))
            .then_with(|| a.hit.conv_id.cmp(&b.hit.conv_id)),
        SearchSort::Newest => {
            compare_opt_ts_desc(ts_a, ts_b).then_with(|| a.hit.conv_id.cmp(&b.hit.conv_id))
        }
        SearchSort::Oldest => {
            compare_opt_ts_asc(ts_a, ts_b).then_with(|| a.hit.conv_id.cmp(&b.hit.conv_id))
        }
    }
}

fn compare_opt_ts_desc(a: Option<i64>, b: Option<i64>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => y.cmp(&x),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_opt_ts_asc(a: Option<i64>, b: Option<i64>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn append_in_clause(bound: &mut Vec<rusqlite::types::Value>, items: &[String]) -> String {
    let mut parts = Vec::with_capacity(items.len());
    for item in items {
        bound.push(rusqlite::types::Value::Text(
            item.trim().to_ascii_lowercase(),
        ));
        parts.push(format!("?{}", bound.len()));
    }
    parts.join(", ")
}

fn append_exact_in_clause(bound: &mut Vec<rusqlite::types::Value>, items: &[String]) -> String {
    let mut parts = Vec::with_capacity(items.len());
    for item in items {
        bound.push(rusqlite::types::Value::Text(item.trim().to_string()));
        parts.push(format!("?{}", bound.len()));
    }
    parts.join(", ")
}
