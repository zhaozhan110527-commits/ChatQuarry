//! Single-conversation Markdown & Obsidian Markdown exporter (FRAMEWORK_V2 §9, CONFIRM_V01 §2 & §4).
//!
//! Guarantees:
//! - Reads complete persisted messages and ALL `content_blocks` directly from SQLite (never reader preview).
//! - NFC-normalized, Windows/POSIX safe filenames (`<= 160` UTF-8 bytes), avoiding reserved device names.
//! - Atomic non-overwriting creation (`O_CREAT | O_EXCL` via `create_new(true)`), symlink rejection.
//! - Safe YAML Frontmatter (JSON-escaped double-quoted scalars, zero custom tags or injection).
//! - Dynamic code fences longer than any backtick run in body, HTML/remote-image/dangerous-link sanitization.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension};
use unicode_normalization::UnicodeNormalization;

use crate::adapters;
use crate::domain::{
    CoreError, ExportBranchCandidate, ExportBranchOptions, ExportFormat, ExportMarkdownRequest,
    ExportReport,
};
use crate::storage::{reject_if_symlink, set_private_file_perms, Vault};

const MAX_FILENAME_BYTES: usize = 160;
const MAX_COLLISION_ATTEMPTS: usize = 9_999;

#[cfg(windows)]
const MAX_FULL_PATH_BYTES: usize = 240;
#[cfg(not(windows))]
const MAX_FULL_PATH_BYTES: usize = 1000;

const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    let head = upper.split('.').next().unwrap_or(&upper);
    WINDOWS_RESERVED_NAMES.contains(&head)
}

fn is_forbidden_filename_char(ch: char) -> bool {
    let cp = ch as u32;
    cp <= 0x1F
        || cp == 0x7F
        || matches!(
            ch,
            '<' | '>'
                | ':'
                | '"'
                | '/'
                | '\\'
                | '|'
                | '?'
                | '*'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

/// Truncates a UTF-8 string cleanly along Unicode scalar boundaries to at most `max_bytes`.
fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &s[..end]
}

/// Builds a cross-platform safe export filename strictly within 160 UTF-8 bytes (FRAMEWORK_V2 §9).
pub fn build_safe_export_filename(
    title: &str,
    conv_id: &str,
    ext: &str,
    collision_index: Option<usize>,
) -> String {
    let nfc: String = title.nfc().collect();
    let mut cleaned = String::with_capacity(nfc.len());
    let mut last_sep = false;

    for ch in nfc.chars() {
        if is_forbidden_filename_char(ch) {
            if !last_sep {
                cleaned.push('_');
                last_sep = true;
            }
        } else if ch.is_whitespace() {
            if !last_sep {
                cleaned.push(' ');
                last_sep = true;
            }
        } else {
            cleaned.push(ch);
            last_sep = false;
        }
    }

    let mut stem = cleaned
        .trim_matches(|c: char| c.is_whitespace() || c == '.' || c == '_')
        .to_string();

    if stem.is_empty() || stem == "." || stem == ".." {
        stem = "conversation".to_string();
    }
    if is_windows_reserved_stem(&stem) {
        stem = format!("conv_{stem}");
    }

    let short_id: String = conv_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let short_id = if short_id.is_empty() {
        "archive".to_string()
    } else {
        short_id.to_ascii_lowercase()
    };

    let clean_ext: String = ext
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    let clean_ext = if clean_ext.is_empty() {
        "md".to_string()
    } else {
        clean_ext
    };

    let suffix = match collision_index {
        None => format!("-{short_id}.{clean_ext}"),
        Some(n) => format!("-{short_id}-{n}.{clean_ext}"),
    };

    // Reserve enough bytes so even collision suffix `-9999` fits inside 160 UTF-8 bytes.
    let max_suffix_len = format!("-{short_id}-{MAX_COLLISION_ATTEMPTS}.{clean_ext}").len();
    let max_stem_bytes = MAX_FILENAME_BYTES.saturating_sub(max_suffix_len).max(1);

    let mut truncated = truncate_utf8_bytes(&stem, max_stem_bytes)
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.' || c == '_')
        .to_string();
    if truncated.is_empty() || truncated == "." || truncated == ".." {
        truncated = "conversation".to_string();
    }
    if is_windows_reserved_stem(&truncated) {
        truncated = format!("conv_{truncated}");
        truncated = truncate_utf8_bytes(&truncated, max_stem_bytes)
            .trim_end_matches(|c: char| c.is_whitespace() || c == '.' || c == '_')
            .to_string();
    }

    format!("{truncated}{suffix}")
}

/// Computes a Markdown code fence strictly longer than any contiguous backtick run inside `body`.
pub fn dynamic_backtick_fence(body: &str) -> String {
    let mut max_run = 0usize;
    let mut cur_run = 0usize;
    for b in body.bytes() {
        if b == b'`' {
            cur_run += 1;
            max_run = max_run.max(cur_run);
        } else {
            cur_run = 0;
        }
    }
    "`".repeat(max_run.max(2) + 1)
}

fn push_unique_note(notes: &mut Vec<String>, note: &str) {
    if !notes.iter().any(|n| n == note) {
        notes.push(note.to_string());
    }
}

fn extract_host_hint(url: &str) -> Option<String> {
    let clean = adapters::sanitize_source_url(Some(url))?;
    let rest = clean
        .strip_prefix("https://")
        .or_else(|| clean.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.is_empty()).then(|| host.to_string())
}

/// Escapes untrusted plain-text metadata (titles, model names, attachment labels, artifact names)
/// before interpolating into Markdown headings/blockquotes so remote images (`![alt](url)`,
/// `![alt][ref]`), links, raw HTML, and block injections can NEVER activate (B4-05).
pub fn escape_markdown_plain_text(raw: &str, notes: &mut Vec<String>) -> String {
    let single_line = raw.replace("\r\n", " ").replace(['\r', '\n'], " ");
    let bytes = single_line.as_bytes();
    let mut out = String::with_capacity(single_line.len() + 8);
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'<' => {
                if matches!(
                    bytes.get(i + 1).copied(),
                    Some(b'a'..=b'z' | b'A'..=b'Z' | b'/' | b'!' | b'?')
                ) {
                    push_unique_note(notes, "raw_html_escaped");
                }
                out.push_str("&lt;");
                i += 1;
            }
            b'!' => {
                if bytes.get(i + 1).copied() == Some(b'[') {
                    push_unique_note(notes, "remote_images_neutralized");
                }
                out.push_str("\\!");
                i += 1;
            }
            b'\\' | b'[' | b']' | b'`' => {
                out.push('\\');
                out.push(b as char);
                i += 1;
            }
            _ => {
                let ch = single_line[i..]
                    .chars()
                    .next()
                    .expect("valid utf-8 boundary");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }

    out
}

fn normalize_ref_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut in_ws = false;
    for ch in label.trim().chars() {
        if ch.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            in_ws = false;
        }
    }
    out
}

fn find_matching_bracket(s: &str, open_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(open_idx) != Some(&b'[') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = open_idx;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 1;
                if i < bytes.len() {
                    let ch = s[i..].chars().next()?;
                    i += ch.len_utf8();
                }
            }
            b'`' => {
                let tick_len = s[i..].bytes().take_while(|&b| b == b'`').count();
                let delim = &s[i..i + tick_len];
                if let Some(rel_end) = s[i + tick_len..].find(delim) {
                    i += tick_len + rel_end + tick_len;
                } else {
                    i += tick_len;
                }
            }
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => {
                let ch = s[i..].chars().next()?;
                i += ch.len_utf8();
            }
        }
    }
    None
}

fn find_matching_paren(s: &str, open_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(open_idx) != Some(&b'(') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = open_idx;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 1;
            if i < bytes.len() {
                let ch = s[i..].chars().next()?;
                i += ch.len_utf8();
            }
            continue;
        }
        if let Some(q) = in_quote {
            if b == q {
                in_quote = None;
            }
            let ch = s[i..].chars().next()?;
            i += ch.len_utf8();
            continue;
        }
        match b {
            b'"' | b'\'' => {
                in_quote = Some(b);
                i += 1;
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => {
                let ch = s[i..].chars().next()?;
                i += ch.len_utf8();
            }
        }
    }
    None
}

fn extract_link_dest_url(inner: &str) -> &str {
    let trimmed = inner.trim();
    if let Some(rest) = trimmed.strip_prefix('<') {
        if let Some(end) = rest.find('>') {
            return rest[..end].trim();
        }
    }
    trimmed.split_whitespace().next().unwrap_or("")
}

fn parse_ref_link_def(line: &str) -> Option<(String, String)> {
    // CommonMark allows 0..=3 leading spaces before `[label]: dest`.
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let rest = &line[leading_spaces..];
    if !rest.starts_with('[') {
        return None;
    }
    let close_b = find_matching_bracket(rest, 0)?;
    if rest.as_bytes().get(close_b + 1) != Some(&b':') {
        return None;
    }
    let raw_label = &rest[1..close_b];
    if raw_label.trim().is_empty() {
        return None;
    }
    let after_colon = rest[close_b + 2..].trim_start();
    if after_colon.is_empty() {
        return None;
    }
    let dest = extract_link_dest_url(after_colon);
    if dest.is_empty() {
        return None;
    }
    Some((normalize_ref_label(raw_label), dest.to_string()))
}

fn format_image_placeholder(alt: &str, host: Option<String>, notes: &mut Vec<String>) -> String {
    let alt_clean = escape_markdown_plain_text(alt.trim(), notes);
    push_unique_note(notes, "remote_images_neutralized");
    match (alt_clean.is_empty(), host) {
        (true, None) => "[远程图片占位]".to_string(),
        (true, Some(h)) => format!("[远程图片占位 ({h})]"),
        (false, None) => format!("[远程图片占位: {alt_clean}]"),
        (false, Some(h)) => format!("[远程图片占位: {alt_clean} ({h})]"),
    }
}

#[derive(Debug, Clone, Copy)]
struct LineCursor<'a> {
    line: &'a str,
    byte_pos: usize,
    col: usize,
    virtual_spaces: usize,
}

impl<'a> LineCursor<'a> {
    fn new(line: &'a str) -> Self {
        Self {
            line,
            byte_pos: 0,
            col: 0,
            virtual_spaces: 0,
        }
    }

    fn rest(&self) -> &'a str {
        &self.line[self.byte_pos..]
    }

    fn is_blank(&self) -> bool {
        self.rest().bytes().all(|b| b == b' ' || b == b'\t')
    }

    /// Returns total leading whitespace columns (expanding `\t` to next 4-column tab stop per CommonMark §2.2).
    fn peek_indent_cols(&self) -> usize {
        let mut cols = self.virtual_spaces;
        let mut cur_col = self.col + self.virtual_spaces;
        for &b in self.rest().as_bytes() {
            match b {
                b' ' => {
                    cols += 1;
                    cur_col += 1;
                }
                b'\t' => {
                    let step = 4 - (cur_col % 4);
                    cols += step;
                    cur_col += step;
                }
                _ => break,
            }
        }
        cols
    }

    /// Consumes exactly `target_cols` columns of leading whitespace if available, preserving
    /// exact virtual-space remainders when a tab crosses `target_cols`.
    fn consume_indent_cols(&mut self, target_cols: usize) -> bool {
        if self.peek_indent_cols() < target_cols {
            return false;
        }
        let mut remaining = target_cols;
        if self.virtual_spaces > 0 {
            let take = remaining.min(self.virtual_spaces);
            self.virtual_spaces -= take;
            self.col += take;
            remaining -= take;
        }
        while remaining > 0 {
            match self.rest().as_bytes().first().copied() {
                Some(b' ') => {
                    self.byte_pos += 1;
                    self.col += 1;
                    remaining -= 1;
                }
                Some(b'\t') => {
                    let tab_w = 4 - (self.col % 4);
                    self.byte_pos += 1;
                    if tab_w <= remaining {
                        self.col += tab_w;
                        remaining -= tab_w;
                    } else {
                        self.col += remaining;
                        self.virtual_spaces = tab_w - remaining;
                        remaining = 0;
                    }
                }
                _ => break,
            }
        }
        true
    }

    /// Consumes leading indentation iff it is strictly 0..=3 columns relative to the current container.
    fn skip_indent_up_to_3(&mut self) -> Option<usize> {
        let indent = self.peek_indent_cols();
        if indent > 3 {
            return None;
        }
        let _ = self.consume_indent_cols(indent);
        Some(indent)
    }

    /// Consumes a CommonMark §5.1 blockquote marker (`0..=3` spaces + `>` + optional 1 space/tab col).
    fn consume_blockquote_marker(&mut self) -> bool {
        let saved = *self;
        if self.skip_indent_up_to_3().is_none() {
            *self = saved;
            return false;
        }
        if !self.rest().starts_with('>') {
            *self = saved;
            return false;
        }
        self.byte_pos += 1;
        self.col += 1;
        self.virtual_spaces = 0;
        let _ = self.consume_indent_cols(1);
        true
    }

    /// Consumes a CommonMark §5.2/§5.3 list item marker (bullet `-`/`*`/`+` or ordered `1.`/`1)`),
    /// returning `(content_indent, started_empty)`.
    ///
    /// Matches `cmark/src/blocks.c` (`parse_list_marker(..., (*container)->type == CMARK_NODE_PARAGRAPH)`):
    /// `interrupts_paragraph` is true ONLY when all open containers matched and the active tip is a
    /// `Paragraph` (preventing non-`1` ordered items or empty items from interrupting that paragraph),
    /// and false whenever an open list/blockquote container was not matched (so sibling items like
    /// `1. first\n2. ~~~`, different-delimiter lists `1. first\n2) ~~~`, or empty sibling items
    /// close the previous container and open their own list item cleanly).
    fn consume_list_marker(&mut self, interrupts_paragraph: bool) -> Option<(usize, bool)> {
        let saved = *self;
        let lead = self.skip_indent_up_to_3()?;
        let rest = self.rest();
        if is_thematic_break(rest) {
            *self = saved;
            return None;
        }

        let bytes = rest.as_bytes();
        let (marker_bytes, is_ordered_non_one) = match bytes.first().copied()? {
            b'-' | b'*' | b'+' => (1usize, false),
            b'0'..=b'9' => {
                let dlen = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
                if dlen == 0 || dlen > 9 {
                    *self = saved;
                    return None;
                }
                let delim = bytes.get(dlen).copied()?;
                if delim != b'.' && delim != b')' {
                    *self = saved;
                    return None;
                }
                let non_one = rest[..dlen].parse::<u64>().ok() != Some(1);
                (dlen + 1, non_one)
            }
            _ => {
                *self = saved;
                return None;
            }
        };

        // Marker must be followed by end-of-line or at least one ASCII space or tab.
        if let Some(&after_b) = bytes.get(marker_bytes) {
            if after_b != b' ' && after_b != b'\t' {
                *self = saved;
                return None;
            }
        }

        self.byte_pos += marker_bytes;
        self.col += marker_bytes;
        self.virtual_spaces = 0;

        let started_empty = self.is_blank();
        if interrupts_paragraph && (started_empty || is_ordered_non_one) {
            *self = saved;
            return None;
        }

        let after_ws_cols = self.peek_indent_cols();
        // CommonMark §5.2: blank item or >=5 spaces after marker uses padding = 1 column.
        let padding = if started_empty || after_ws_cols >= 5 {
            1
        } else {
            after_ws_cols.max(1)
        };
        let content_indent = lead + marker_bytes + padding;
        if started_empty {
            self.byte_pos = self.line.len();
            self.virtual_spaces = 0;
        } else {
            let _ = self.consume_indent_cols(padding);
        }
        Some((content_indent, started_empty))
    }
}

fn is_thematic_break(rest: &str) -> bool {
    let mut marker: Option<u8> = None;
    let mut count = 0usize;
    for &b in rest.as_bytes() {
        match b {
            b' ' | b'\t' => {}
            b'-' | b'*' | b'_' => {
                if let Some(m) = marker {
                    if m != b {
                        return false;
                    }
                } else {
                    marker = Some(b);
                }
                count += 1;
            }
            _ => return false,
        }
    }
    count >= 3
}

#[derive(Debug, Clone, Copy)]
enum ContainerKind {
    BlockQuote,
    ListItem {
        content_indent: usize,
        started_empty: bool,
        saw_content: bool,
    },
}

#[derive(Debug, Clone, Copy)]
struct OpenFence {
    owner_depth: usize,
    fch: char,
    flen: usize,
}

/// Parses a CommonMark (§4.5) opening code fence strictly relative to the current container:
/// - Relative indentation MUST be 0..=3 columns (4+ spaces or tab reaching col 4 is NOT a fence).
/// - Must start with >= 3 backticks (`` ` ``) or >= 3 tildes (`~`).
/// - For backtick fences, the info string after the fence MUST NOT contain any backtick `` ` ``.
fn parse_opening_fence_cursor(cursor: &LineCursor<'_>) -> Option<(char, usize)> {
    let mut c = *cursor;
    c.skip_indent_up_to_3()?;
    let rest = c.rest();
    let first = rest.as_bytes().first().copied()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let fch = first as char;
    let flen = rest.bytes().take_while(|&b| b == first).count();
    if flen < 3 {
        return None;
    }
    let info = &rest[flen..];
    if first == b'`' && info.as_bytes().contains(&b'`') {
        return None;
    }
    Some((fch, flen))
}

/// Checks whether `cursor` is a valid CommonMark (§4.5) closing code fence for `(fch, flen)`
/// strictly relative to the fence's owning container:
/// - Relative indentation MUST be 0..=3 columns.
/// - Must contain at least `flen` contiguous `fch` characters.
/// - Remainder of line may contain ONLY optional ASCII spaces or tabs.
fn is_closing_fence_cursor(cursor: &LineCursor<'_>, fch: char, flen: usize) -> bool {
    let mut c = *cursor;
    if c.skip_indent_up_to_3().is_none() {
        return false;
    }
    let rest = c.rest();
    let fbyte = fch as u8;
    let run_len = rest.bytes().take_while(|&b| b == fbyte).count();
    if run_len < flen {
        return false;
    }
    rest[run_len..].bytes().all(|b| b == b' ' || b == b'\t')
}

fn parse_ref_link_def_cursor(cursor: &LineCursor<'_>) -> Option<(String, String)> {
    let mut c = *cursor;
    c.skip_indent_up_to_3()?;
    parse_ref_link_def(c.rest())
}

fn is_atx_heading(cursor: &LineCursor<'_>) -> bool {
    let mut c = *cursor;
    if c.skip_indent_up_to_3().is_none() {
        return false;
    }
    let rest = c.rest();
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return false;
    }
    matches!(rest.as_bytes().get(hashes), None | Some(b' ' | b'\t'))
}

fn is_setext_heading_underline(cursor: &LineCursor<'_>) -> bool {
    let mut c = *cursor;
    if c.skip_indent_up_to_3().is_none() {
        return false;
    }
    let trimmed = c.rest().trim_end_matches([' ', '\t']);
    if trimmed.is_empty() {
        return false;
    }
    let first = trimmed.as_bytes()[0];
    (first == b'=' || first == b'-') && trimmed.bytes().all(|b| b == first)
}

/// Called ONLY when `matched_depth < containers.len()`, so the last matched container is strictly
/// above the paragraph tip (`(*container)->type != CMARK_NODE_PARAGRAPH` in `cmark`).
/// Therefore any valid list marker (including sibling ordered items `2.`, new lists `2)`, or empty
/// list items) terminates the unmatched container instead of being absorbed as lazy continuation.
fn breaks_lazy_continuation(cursor: &LineCursor<'_>) -> bool {
    if cursor.is_blank() {
        return true;
    }
    let mut probe = *cursor;
    if probe.consume_blockquote_marker() {
        return true;
    }
    let mut probe = *cursor;
    if probe.consume_list_marker(false).is_some() {
        return true;
    }
    if parse_opening_fence_cursor(cursor).is_some() || is_atx_heading(cursor) {
        return true;
    }
    let mut probe = *cursor;
    probe.skip_indent_up_to_3().is_some() && is_thematic_break(probe.rest())
}

/// Sanitizes Markdown prose for safe offline export using CommonMark Phase 1 container-block
/// tracking (FRAMEWORK_V2 §9, B4-05):
/// - Tracks nested blockquotes and bullet/ordered list items with exact tab-expanded content
///   indentation so fenced code blocks open, close, and terminate with their owning container.
/// - Preserves genuine CommonMark fenced code blocks and inline code spans verbatim (closing
///   only unclosed root-level fences so subsequent turns are never swallowed).
/// - Neutralizes ALL inline (`![alt](url)`), full/collapsed reference (`![alt][ref]`, `![alt][]`),
///   and shortcut reference (`![alt]`) remote images into static placeholders while preserving alt text.
/// - Removes image reference definitions and strips unsafe link protocols (`javascript:`, `data:`, `file:`).
/// - Escapes active raw HTML tags outside code spans.
pub fn sanitize_markdown_prose(raw: &str, notes: &mut Vec<String>) -> String {
    let lines: Vec<&str> = raw
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();

    // Pass 1: CommonMark container-aware block scan to identify exact fenced code block lines,
    // container prefix offsets, and reference link definitions.
    let mut is_fence_line = vec![false; lines.len()];
    let mut content_byte_offsets = vec![0usize; lines.len()];
    let mut ref_defs: HashMap<String, (String, usize)> = HashMap::new();
    let mut ref_def_lines: HashMap<usize, (String, String)> = HashMap::new();

    let mut containers: Vec<ContainerKind> = Vec::new();
    let mut open_fence: Option<OpenFence> = None;
    let mut in_paragraph = false;

    for (idx, &line) in lines.iter().enumerate() {
        let mut cursor = LineCursor::new(line);

        // 1a. Match currently open containers outermost -> innermost.
        let mut matched_depth = 0usize;
        for container in &mut containers {
            match container {
                ContainerKind::BlockQuote => {
                    if cursor.consume_blockquote_marker() {
                        matched_depth += 1;
                    } else {
                        break;
                    }
                }
                ContainerKind::ListItem {
                    content_indent,
                    started_empty,
                    saw_content,
                    ..
                } => {
                    if cursor.is_blank() {
                        // CommonMark §5.2: an empty list item terminates on a blank line.
                        if *started_empty && !*saw_content {
                            break;
                        }
                        matched_depth += 1;
                    } else if cursor.consume_indent_cols(*content_indent) {
                        *saw_content = true;
                        matched_depth += 1;
                    } else {
                        break;
                    }
                }
            }
        }

        // 1b. If inside an open fenced code block:
        //     - If its owning container closed (`matched_depth < owner_depth`), the fence ALSO closes!
        //     - Otherwise check container-relative closing fence (`0..=3` relative cols).
        if let Some(fence) = open_fence {
            if matched_depth < fence.owner_depth {
                containers.truncate(matched_depth);
                open_fence = None;
                in_paragraph = false;
            } else {
                is_fence_line[idx] = true;
                if is_closing_fence_cursor(&cursor, fence.fch, fence.flen) {
                    open_fence = None;
                }
                continue;
            }
        }

        // Close unmatched containers before parsing new containers/blocks on this line,
        // EXCEPT CommonMark §5.2 lazy paragraph continuation lines (which stay inside the
        // open container's paragraph without closing it, and are always sanitized as prose).
        // When `matched_depth < containers.len()`, the last matched container is NOT the tip
        // paragraph (`cmark`'s `(*container)->type != CMARK_NODE_PARAGRAPH`), so any valid list
        // marker (`2. ~~~`, `2) ~~~`, empty `2.`, etc.) breaks lazy continuation (B4-05 R4).
        if matched_depth < containers.len() {
            if in_paragraph && !breaks_lazy_continuation(&cursor) {
                content_byte_offsets[idx] = cursor.byte_pos;
                continue;
            }
            containers.truncate(matched_depth);
            in_paragraph = false;
        }

        // 1c. Open any new nested containers (`>` blockquotes or bullet/ordered list items).
        loop {
            if cursor.consume_blockquote_marker() {
                containers.push(ContainerKind::BlockQuote);
                in_paragraph = false;
                continue;
            }
            if let Some((content_indent, started_empty)) = cursor.consume_list_marker(in_paragraph)
            {
                containers.push(ContainerKind::ListItem {
                    content_indent,
                    started_empty,
                    saw_content: !started_empty,
                });
                in_paragraph = false;
                continue;
            }
            break;
        }

        // 1d. Classify leaf block relative to the innermost open container.
        if let Some((fch, flen)) = parse_opening_fence_cursor(&cursor) {
            open_fence = Some(OpenFence {
                owner_depth: containers.len(),
                fch,
                flen,
            });
            is_fence_line[idx] = true;
            in_paragraph = false;
            continue;
        }

        content_byte_offsets[idx] = cursor.byte_pos;

        if cursor.is_blank() {
            in_paragraph = false;
            continue;
        }

        // ATX headings, thematic breaks, Setext heading underlines, and indented code lines
        // (when not continuing a paragraph) are non-paragraph leaf blocks so a subsequent
        // ordered list item (e.g. `2. ~~~`) is never misclassified as paragraph continuation.
        if is_atx_heading(&cursor) {
            in_paragraph = false;
            continue;
        }
        if in_paragraph && is_setext_heading_underline(&cursor) {
            in_paragraph = false;
            continue;
        }
        {
            let mut probe = cursor;
            if probe.skip_indent_up_to_3().is_some() && is_thematic_break(probe.rest()) {
                in_paragraph = false;
                continue;
            }
        }
        if !in_paragraph && cursor.peek_indent_cols() >= 4 {
            continue;
        }

        if !in_paragraph {
            if let Some((norm_label, raw_url)) = parse_ref_link_def_cursor(&cursor) {
                ref_defs
                    .entry(norm_label.clone())
                    .or_insert_with(|| (raw_url.clone(), idx));
                ref_def_lines.insert(idx, (norm_label, raw_url));
                continue;
            }
        }

        in_paragraph = true;
    }

    // Only an unclosed TOP-LEVEL fence (`owner_depth == 0`) can swallow subsequent exported turns;
    // fences inside lists/blockquotes terminate automatically at the turn boundary (`\n\n## N.`).
    let dangling_root_fence = open_fence.filter(|f| f.owner_depth == 0);

    // Pass 2: Rewrite inline prose lines outside fences & ref-def lines, tracking image ref definitions.
    let mut used_image_def_lines: HashSet<usize> = HashSet::new();
    let mut processed: Vec<Option<String>> = Vec::with_capacity(lines.len());

    for (idx, &line) in lines.iter().enumerate() {
        if is_fence_line[idx] {
            processed.push(Some(line.to_string()));
        } else if ref_def_lines.contains_key(&idx) {
            processed.push(None);
        } else {
            let prefix_end = content_byte_offsets[idx].min(line.len());
            let prefix = &line[..prefix_end];
            let content = &line[prefix_end..];
            let sanitized_content =
                sanitize_inline_markdown_line(content, &ref_defs, &mut used_image_def_lines, notes);
            let mut full = String::with_capacity(prefix.len() + sanitized_content.len());
            full.push_str(prefix);
            full.push_str(&sanitized_content);
            processed.push(Some(full));
        }
    }

    // Pass 3: Strip image-used reference definitions and unsafe-scheme reference definitions.
    let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());
    for (idx, slot) in processed.into_iter().enumerate() {
        if let Some(s) = slot {
            out_lines.push(s);
        } else if let Some((_label, raw_url)) = ref_def_lines.get(&idx) {
            let prefix_end = content_byte_offsets[idx].min(lines[idx].len());
            let prefix = lines[idx][..prefix_end].trim_end();
            if used_image_def_lines.contains(&idx) {
                if !prefix.is_empty() {
                    out_lines.push(prefix.to_string());
                }
                continue;
            }
            if adapters::sanitize_source_url(Some(raw_url)).is_none() {
                push_unique_note(notes, "unsafe_links_stripped");
                if !prefix.is_empty() {
                    out_lines.push(prefix.to_string());
                }
                continue;
            }
            out_lines.push(escape_raw_html_fragment(lines[idx], notes));
        }
    }

    let mut out = out_lines.join("\n");

    // Close any dangling top-level code fence so a malformed prose block cannot swallow subsequent turns.
    if let Some(fence) = dangling_root_fence {
        out.push('\n');
        for _ in 0..fence.flen {
            out.push(fence.fch);
        }
        push_unique_note(notes, "unclosed_fence_closed");
    }

    out
}

fn sanitize_inline_markdown_line(
    line: &str,
    ref_defs: &HashMap<String, (String, usize)>,
    used_image_def_lines: &mut HashSet<usize>,
    notes: &mut Vec<String>,
) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;

    while i < bytes.len() {
        // 1. Preserve inline code span verbatim (`...`)
        if bytes[i] == b'`' {
            let tick_len = line[i..].bytes().take_while(|&b| b == b'`').count();
            let delim = &line[i..i + tick_len];
            if let Some(rel_end) = line[i + tick_len..].find(delim) {
                let end = i + tick_len + rel_end + tick_len;
                out.push_str(&line[i..end]);
                i = end;
                continue;
            }
        }

        // 2. Neutralize ALL CommonMark image syntax: inline `![alt](url)`, full/collapsed ref
        //    `![alt][ref]` / `![alt][]`, and shortcut ref `![alt]` (B4-05).
        if i + 1 < bytes.len() && bytes[i] == b'!' && bytes[i + 1] == b'[' {
            if let Some(close_b) = find_matching_bracket(line, i + 1) {
                let alt = &line[i + 2..close_b];
                let after_b = close_b + 1;

                // 2a. Inline image `![alt](dest "title")`
                if bytes.get(after_b) == Some(&b'(') {
                    if let Some(close_p) = find_matching_paren(line, after_b) {
                        let url = extract_link_dest_url(&line[after_b + 1..close_p]);
                        let host = extract_host_hint(url);
                        out.push_str(&format_image_placeholder(alt, host, notes));
                        i = close_p + 1;
                        continue;
                    }
                }

                // 2b. Full or collapsed reference image `![alt][label]` or `![alt][]`
                if bytes.get(after_b) == Some(&b'[') {
                    if let Some(close_r) = find_matching_bracket(line, after_b) {
                        let ref_raw = &line[after_b + 1..close_r];
                        let norm_key = if ref_raw.trim().is_empty() {
                            normalize_ref_label(alt)
                        } else {
                            normalize_ref_label(ref_raw)
                        };
                        let host = ref_defs.get(&norm_key).and_then(|(url, def_line)| {
                            used_image_def_lines.insert(*def_line);
                            extract_host_hint(url)
                        });
                        out.push_str(&format_image_placeholder(alt, host, notes));
                        i = close_r + 1;
                        continue;
                    }
                }

                // 2c. Shortcut reference image `![alt]`
                let norm_key = normalize_ref_label(alt);
                if let Some((url, def_line)) = ref_defs.get(&norm_key) {
                    used_image_def_lines.insert(*def_line);
                    let host = extract_host_hint(url);
                    out.push_str(&format_image_placeholder(alt, host, notes));
                    i = after_b;
                    continue;
                }

                // Defense against cross-turn reference definitions: neutralize leading `!` on any
                // remaining `![...]` outside code spans so no renderer can parse an external image.
                out.push_str("\\!");
                i += 1;
                continue;
            } else {
                out.push_str("\\!");
                i += 1;
                continue;
            }
        }

        // 3. Validate Markdown links `[label](url)` & `[label][ref]` — recursively sanitize label
        //    so nested `[![alt](img)](link)` neutralizes the inner image too!
        if bytes[i] == b'[' {
            if let Some(close_b) = find_matching_bracket(line, i) {
                let label = &line[i + 1..close_b];
                let after_b = close_b + 1;

                if bytes.get(after_b) == Some(&b'(') {
                    if let Some(close_p) = find_matching_paren(line, after_b) {
                        let raw_url = extract_link_dest_url(&line[after_b + 1..close_p]);
                        let safe_label = sanitize_inline_markdown_line(
                            label,
                            ref_defs,
                            used_image_def_lines,
                            notes,
                        );
                        if let Some(clean_url) = adapters::sanitize_source_url(Some(raw_url)) {
                            out.push('[');
                            out.push_str(&safe_label);
                            out.push_str("](");
                            out.push_str(&clean_url);
                            out.push(')');
                        } else {
                            out.push_str(&safe_label);
                            push_unique_note(notes, "unsafe_links_stripped");
                        }
                        i = close_p + 1;
                        continue;
                    }
                }

                if bytes.get(after_b) == Some(&b'[') {
                    if let Some(close_r) = find_matching_bracket(line, after_b) {
                        let ref_raw = &line[after_b + 1..close_r];
                        let norm_key = if ref_raw.trim().is_empty() {
                            normalize_ref_label(label)
                        } else {
                            normalize_ref_label(ref_raw)
                        };
                        let safe_label = sanitize_inline_markdown_line(
                            label,
                            ref_defs,
                            used_image_def_lines,
                            notes,
                        );
                        if let Some((raw_url, _)) = ref_defs.get(&norm_key) {
                            if adapters::sanitize_source_url(Some(raw_url)).is_none() {
                                out.push_str(&safe_label);
                                push_unique_note(notes, "unsafe_links_stripped");
                                i = close_r + 1;
                                continue;
                            }
                        }
                        out.push('[');
                        out.push_str(&safe_label);
                        out.push_str("][");
                        out.push_str(&escape_raw_html_fragment(ref_raw, notes));
                        out.push(']');
                        i = close_r + 1;
                        continue;
                    }
                }
            }
        }

        // 4. Escape raw HTML tags (`<script>`, `<img ...>`, `<svg>`, `</...>`, `<!--`, `<!`)
        if bytes[i] == b'<' {
            let next = bytes.get(i + 1).copied();
            let looks_like_html_tag =
                matches!(next, Some(b'a'..=b'z' | b'A'..=b'Z' | b'/' | b'!' | b'?'));
            if looks_like_html_tag {
                out.push_str("&lt;");
                push_unique_note(notes, "raw_html_escaped");
                i += 1;
                continue;
            }
        }

        let ch = line[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn escape_raw_html_fragment(text: &str, notes: &mut Vec<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && matches!(
                bytes.get(i + 1).copied(),
                Some(b'a'..=b'z' | b'A'..=b'Z' | b'/' | b'!' | b'?')
            )
        {
            out.push_str("&lt;");
            push_unique_note(notes, "raw_html_escaped");
            i += 1;
            continue;
        }
        let ch = text[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn format_archive_timestamp(
    utc_ms: Option<i64>,
    precision: &str,
    source_date: Option<&str>,
) -> String {
    if precision == "day" {
        if let Some(d) = source_date {
            if !d.trim().is_empty() {
                return d.trim().to_string();
            }
        }
    }
    let Some(ms) = utc_ms else {
        return "unknown".to_string();
    };
    if precision == "unknown" {
        return "unknown".to_string();
    }
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_else(|| "unknown".to_string())
}

fn yaml_quoted(s: &str) -> String {
    // JSON double-quoted string is a strictly safe YAML 1.2 scalar: escapes newlines, control chars,
    // quotes, and backslashes, and prevents YAML custom tags (`!!`), anchors (`&`), or aliases (`*`).
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

struct ExportMsgNode {
    id: String,
    parent_id: Option<String>,
    role: String,
    structural: bool,
    model: Option<String>,
    created_at: Option<i64>,
    time_precision: String,
    source_date: Option<String>,
}

struct ExportBlockRow {
    kind: String,
    body: Option<String>,
    language: Option<String>,
    visibility: String,
    availability: String,
    metadata_json: String,
}

/// Traces a single root-to-leaf path in strict parent-before-child order, returning visible message indices.
fn trace_visible_path_to_leaf(all_msgs: &[ExportMsgNode], leaf_idx: usize) -> Vec<usize> {
    let by_id: HashMap<&str, usize> = all_msgs
        .iter()
        .enumerate()
        .map(|(i, m)| (m.id.as_str(), i))
        .collect();
    let mut path = Vec::new();
    let mut visited = HashSet::new();
    let mut cur = Some(leaf_idx);
    while let Some(idx) = cur {
        if !visited.insert(idx) {
            break;
        }
        path.push(idx);
        cur = all_msgs[idx]
            .parent_id
            .as_deref()
            .and_then(|pid| by_id.get(pid).copied());
    }
    path.reverse();
    path.into_iter()
        .filter(|&i| !all_msgs[i].structural)
        .collect()
}

/// Finds all distinct visible branch leaf tips in deterministic `(position, id)` order (B4-04).
fn find_visible_branch_leaves(all_msgs: &[ExportMsgNode]) -> Vec<usize> {
    let by_id: HashMap<&str, usize> = all_msgs
        .iter()
        .enumerate()
        .map(|(i, m)| (m.id.as_str(), i))
        .collect();
    let mut has_child = vec![false; all_msgs.len()];
    for msg in all_msgs {
        if let Some(ref pid) = msg.parent_id {
            if let Some(&p_idx) = by_id.get(pid.as_str()) {
                has_child[p_idx] = true;
            }
        }
    }

    let mut seen = HashSet::new();
    let mut leaves = Vec::new();
    for (i, &child_flag) in has_child.iter().enumerate() {
        if child_flag {
            continue;
        }
        // Walk upward from a structural leaf to the deepest non-structural message on that branch.
        let mut visited = HashSet::new();
        let mut cur = Some(i);
        while let Some(idx) = cur {
            if !visited.insert(idx) {
                break;
            }
            if !all_msgs[idx].structural {
                if seen.insert(idx) {
                    leaves.push(idx);
                }
                break;
            }
            cur = all_msgs[idx]
                .parent_id
                .as_deref()
                .and_then(|pid| by_id.get(pid).copied());
        }
    }
    leaves
}

struct ExportPathResolution {
    visible_path: Vec<usize>,
    active_path_unknown: bool,
    exported_selected_branch: bool,
}

/// Resolves the exact single root-to-leaf path to export, refusing to mix mutually exclusive
/// branches when `active_node` is unknown and multiple candidate leaves exist (B4-04).
fn resolve_export_path(
    all_msgs: &[ExportMsgNode],
    conv_kind: &str,
    active_node: Option<&str>,
    selected_leaf_msg_id: Option<&str>,
) -> Result<ExportPathResolution, CoreError> {
    let by_id: HashMap<&str, usize> = all_msgs
        .iter()
        .enumerate()
        .map(|(i, m)| (m.id.as_str(), i))
        .collect();

    if let Some(sel_id) = selected_leaf_msg_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(&leaf_idx) = by_id.get(sel_id) else {
            return Err(CoreError::OwnershipViolation(
                "selected branch leaf does not belong to this conversation",
            ));
        };
        if all_msgs[leaf_idx].structural {
            return Err(CoreError::InvalidInput(
                "selected branch leaf cannot be a structural placeholder",
            ));
        }
        let visible_path = trace_visible_path_to_leaf(all_msgs, leaf_idx);
        let active_path_unknown = active_node.is_none() && conv_kind == "thread";
        let exported_selected_branch = active_node != Some(sel_id);
        return Ok(ExportPathResolution {
            visible_path,
            active_path_unknown,
            exported_selected_branch,
        });
    }

    if let Some(leaf_id) = active_node {
        if let Some(&leaf_idx) = by_id.get(leaf_id) {
            let visible_path = trace_visible_path_to_leaf(all_msgs, leaf_idx);
            return Ok(ExportPathResolution {
                visible_path,
                active_path_unknown: false,
                exported_selected_branch: false,
            });
        }
    }

    // Active path unknown: allow unique deterministic linear path/fragment, NEVER mix branches!
    let leaves = find_visible_branch_leaves(all_msgs);
    if leaves.len() > 1 {
        return Err(CoreError::BranchSelectionRequired {
            candidate_count: leaves.len(),
        });
    }
    let visible_path = if let Some(&only_leaf) = leaves.first() {
        trace_visible_path_to_leaf(all_msgs, only_leaf)
    } else {
        Vec::new()
    };
    Ok(ExportPathResolution {
        visible_path,
        active_path_unknown: conv_kind == "thread",
        exported_selected_branch: false,
    })
}

fn role_heading(role: &str) -> &'static str {
    match role {
        "user" => "User",
        "assistant" => "Assistant",
        "system" => "System",
        _ => "Message",
    }
}

fn validate_export_directory(dir: &Path) -> Result<(), CoreError> {
    if dir.as_os_str().is_empty() {
        return Err(CoreError::InvalidInput(
            "export output directory must not be empty",
        ));
    }
    reject_if_symlink(dir)?;
    let meta =
        fs::symlink_metadata(dir).map_err(|e| CoreError::from_io(&e, "stat_export_output_dir"))?;
    if meta.file_type().is_symlink() {
        return Err(CoreError::SymlinkRejected);
    }
    if !meta.file_type().is_dir() {
        return Err(CoreError::InvalidInput(
            "export output path must be an existing directory",
        ));
    }
    // Check ancestor components against symlinks only on immediate path; full canonicalization
    // verifies the directory is accessible without creating anything.
    Ok(())
}

fn write_exclusive_export_file(
    output_dir: &Path,
    title: &str,
    conv_id: &str,
    content: &str,
) -> Result<(String, PathBuf), CoreError> {
    validate_export_directory(output_dir)?;

    for attempt in 0..=MAX_COLLISION_ATTEMPTS {
        let collision = if attempt == 0 {
            None
        } else {
            Some(attempt + 1)
        };
        let fname = build_safe_export_filename(title, conv_id, "md", collision);

        // Defense in depth: guarantee single normal path component.
        let mut comps = Path::new(&fname).components();
        if !matches!(
            (comps.next(), comps.next()),
            (Some(Component::Normal(_)), None)
        ) {
            return Err(CoreError::InvalidInput("invalid sanitized export filename"));
        }

        let target = output_dir.join(&fname);
        if target.as_os_str().len() > MAX_FULL_PATH_BYTES {
            return Err(CoreError::InvalidInput(
                "export target path exceeds safe OS path length limit",
            ));
        }

        // Re-verify parent directory is still not a symlink right at open time (FRAMEWORK_V2 §9).
        reject_if_symlink(output_dir)?;
        reject_if_symlink(&target)?;

        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(mut file) => {
                let write_res: Result<(), CoreError> = (|| {
                    file.write_all(content.as_bytes())
                        .map_err(|e| CoreError::from_io(&e, "write_export_markdown"))?;
                    file.sync_all()
                        .map_err(|e| CoreError::from_io(&e, "sync_export_markdown"))?;
                    Ok(())
                })();
                if let Err(err) = write_res {
                    drop(file);
                    let _ = fs::remove_file(&target);
                    return Err(err);
                }
                set_private_file_perms(&target)?;
                return Ok((fname, target));
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(CoreError::from_io(&err, "create_export_markdown")),
        }
    }

    Err(CoreError::FileAlreadyExists)
}

/// Rendered Markdown document produced from complete persisted canonical blocks.
#[derive(Debug, Clone)]
pub struct RenderedMarkdownDoc {
    pub title: String,
    pub markdown: String,
    pub message_count: usize,
    pub block_count: usize,
    pub omissions: Vec<String>,
    pub sanitization_notes: Vec<String>,
}

impl Vault {
    /// Lists candidate export branch leaves for a conversation so users can explicitly pick a
    /// branch when `active_node` is unknown or when exporting a sibling branch (B4-04).
    pub fn list_export_branch_options(
        &self,
        conv_id: &str,
    ) -> Result<ExportBranchOptions, CoreError> {
        let conv_row: Option<(String, Option<String>)> = self
            .conn()
            .query_row(
                "SELECT c.id, c.active_node
                 FROM conversations c
                 LEFT JOIN conversation_user_state us ON us.conv = c.id
                 WHERE c.id = ?1 AND us.deleted_at IS NULL",
                params![conv_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "load_export_branch_conv"))?;
        let Some((cid, active_node)) = conv_row else {
            return Err(CoreError::NotFound("conversation"));
        };

        let all_msgs = self.load_export_messages(&cid)?;
        let leaf_indices = find_visible_branch_leaves(&all_msgs);
        let mut candidates = Vec::with_capacity(leaf_indices.len());

        for leaf_idx in leaf_indices {
            let msg = &all_msgs[leaf_idx];
            let path = trace_visible_path_to_leaf(&all_msgs, leaf_idx);
            let preview_raw: Option<String> = self
                .conn()
                .query_row(
                    "SELECT cb.body
                     FROM content_blocks cb
                     JOIN message_revisions r ON r.id = cb.rev AND r.state = 'current'
                     WHERE r.msg = ?1 AND cb.body IS NOT NULL AND TRIM(cb.body) != ''
                     ORDER BY cb.ord ASC
                     LIMIT 1",
                    params![&msg.id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| CoreError::from_sqlite(&e, "load_branch_leaf_preview"))?
                .flatten();

            let preview_text = preview_raw
                .map(|s| {
                    let clean = s.replace("\r\n", " ").replace(['\r', '\n'], " ");
                    let trimmed = clean.trim();
                    let chars: Vec<char> = trimmed.chars().collect();
                    if chars.len() > 80 {
                        let head: String = chars[..80].iter().collect();
                        format!("{head}…")
                    } else {
                        trimmed.to_string()
                    }
                })
                .unwrap_or_default();

            let is_active = active_node.as_deref() == Some(msg.id.as_str());
            candidates.push(ExportBranchCandidate {
                leaf_msg_id: msg.id.clone(),
                is_active,
                message_count: path.len(),
                leaf_role: msg.role.clone(),
                leaf_model: msg.model.clone(),
                leaf_created_at: msg.created_at,
                leaf_time_precision: msg.time_precision.clone(),
                leaf_source_date: msg.source_date.clone(),
                preview_text,
            });
        }

        let active_resolved = active_node
            .as_deref()
            .is_some_and(|aid| all_msgs.iter().any(|m| m.id == aid));
        let requires_branch_selection = !active_resolved && candidates.len() > 1;

        Ok(ExportBranchOptions {
            conv_id: cid,
            active_node,
            requires_branch_selection,
            candidates,
        })
    }

    fn load_export_messages(&self, cid: &str) -> Result<Vec<ExportMsgNode>, CoreError> {
        let mut stmt = self
            .conn()
            .prepare(
                "SELECT id, parent_id, role, structural, model, created_at, time_precision, source_date
                 FROM messages
                 WHERE conv = ?1
                 ORDER BY position ASC, id ASC",
            )
            .map_err(|e| CoreError::from_sqlite(&e, "prepare_export_msgs"))?;
        let rows = stmt
            .query_map(params![cid], |r| {
                Ok(ExportMsgNode {
                    id: r.get(0)?,
                    parent_id: r.get(1)?,
                    role: r.get(2)?,
                    structural: r.get::<_, i64>(3)? == 1,
                    model: r.get(4)?,
                    created_at: r.get(5)?,
                    time_precision: r.get(6)?,
                    source_date: r.get(7)?,
                })
            })
            .map_err(|e| CoreError::from_sqlite(&e, "query_export_msgs"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::from_sqlite(&e, "collect_export_msgs"))
    }

    /// Renders a single conversation from complete persisted database blocks into safe Markdown
    /// or Obsidian Markdown (with YAML Frontmatter) without touching the filesystem.
    pub fn render_conversation_markdown(
        &self,
        conv_id: &str,
        format: ExportFormat,
        include_reasoning: bool,
        branch_leaf_msg_id: Option<&str>,
    ) -> Result<RenderedMarkdownDoc, CoreError> {
        let row = self
            .conn()
            .query_row(
                "SELECT c.id, s.platform, c.kind, COALESCE(us.local_title, c.title),
                        c.source_url, c.created_at, c.updated_at, c.time_precision, c.source_date,
                        c.completeness, c.active_node, COALESCE(us.favorite, 0)
                 FROM conversations c
                 JOIN account_scopes s ON s.id = c.scope
                 LEFT JOIN conversation_user_state us ON us.conv = c.id
                 WHERE c.id = ?1 AND us.deleted_at IS NULL",
                params![conv_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, Option<String>>(8)?,
                        r.get::<_, String>(9)?,
                        r.get::<_, Option<String>>(10)?,
                        r.get::<_, i64>(11)? == 1,
                    ))
                },
            )
            .optional()
            .map_err(|e| CoreError::from_sqlite(&e, "load_export_conv"))?
            .ok_or(CoreError::NotFound("conversation"))?;

        let (
            cid,
            platform,
            kind,
            title,
            source_url,
            created_at,
            updated_at,
            time_precision,
            source_date,
            completeness,
            active_node,
            favorite,
        ) = row;

        let all_msgs = self.load_export_messages(&cid)?;

        let resolved =
            resolve_export_path(&all_msgs, &kind, active_node.as_deref(), branch_leaf_msg_id)?;
        let visible_path = resolved.visible_path;
        let total_visible = all_msgs.iter().filter(|m| !m.structural).count();
        let omitted_branch_msgs = total_visible.saturating_sub(visible_path.len());

        let non_current_revs: i64 = self
            .conn()
            .query_row(
                "SELECT COUNT(*)
                 FROM message_revisions r
                 JOIN messages m ON m.id = r.msg
                 WHERE m.conv = ?1 AND r.state != 'current'",
                params![&cid],
                |r| r.get(0),
            )
            .map_err(|e| CoreError::from_sqlite(&e, "count_export_history_revs"))?;

        let mut omissions: Vec<String> = Vec::new();
        let mut sanitization_notes: Vec<String> = Vec::new();

        if resolved.active_path_unknown && total_visible > 0 {
            omissions.push("active_path_unknown".to_string());
        }
        if resolved.exported_selected_branch {
            omissions.push("exported_selected_branch".to_string());
        }
        if omitted_branch_msgs > 0 {
            omissions.push(format!("other_branches_omitted:{omitted_branch_msgs}"));
        }
        if non_current_revs > 0 {
            omissions.push(format!("non_current_revisions_omitted:{non_current_revs}"));
        }

        let mut body_sections = String::new();
        let mut exported_block_count = 0usize;
        let mut omitted_reasoning = 0usize;
        let mut omitted_restricted = 0usize;
        let mut missing_attachments = 0usize;
        let mut unknown_blocks = 0usize;

        for (turn_idx, &m_idx) in visible_path.iter().enumerate() {
            let msg = &all_msgs[m_idx];
            let rev_id: Option<String> = self
                .conn()
                .query_row(
                    "SELECT id FROM message_revisions WHERE msg = ?1 AND state = 'current'",
                    params![&msg.id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| CoreError::from_sqlite(&e, "load_export_current_rev"))?;

            let Some(rid) = rev_id else {
                continue;
            };

            let blocks: Vec<ExportBlockRow> = {
                let mut bstmt = self
                    .conn()
                    .prepare(
                        "SELECT kind, body, language, visibility, availability, metadata_json
                         FROM content_blocks
                         WHERE rev = ?1
                         ORDER BY ord ASC",
                    )
                    .map_err(|e| CoreError::from_sqlite(&e, "prepare_export_blocks"))?;
                let brows = bstmt
                    .query_map(params![&rid], |r| {
                        Ok(ExportBlockRow {
                            kind: r.get(0)?,
                            body: r.get(1)?,
                            language: r.get(2)?,
                            visibility: r.get(3)?,
                            availability: r.get(4)?,
                            metadata_json: r.get(5)?,
                        })
                    })
                    .map_err(|e| CoreError::from_sqlite(&e, "query_export_blocks"))?;
                brows
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| CoreError::from_sqlite(&e, "collect_export_blocks"))?
            };

            let msg_time = format_archive_timestamp(
                msg.created_at,
                &msg.time_precision,
                msg.source_date.as_deref(),
            );
            let mut heading = format!("## {}. {}", turn_idx + 1, role_heading(&msg.role));
            if let Some(ref model) = msg.model {
                if !model.trim().is_empty() {
                    let safe_model =
                        escape_markdown_plain_text(model.trim(), &mut sanitization_notes);
                    heading.push_str(&format!(" ({safe_model})"));
                }
            }
            if msg_time != "unknown" {
                heading.push_str(&format!(" · {msg_time}"));
            }
            body_sections.push_str(&heading);
            body_sections.push_str("\n\n");

            for blk in blocks {
                if blk.visibility == "restricted" {
                    omitted_restricted += 1;
                    continue;
                }
                if blk.kind == "reasoning" && !include_reasoning {
                    omitted_reasoning += 1;
                    continue;
                }

                let meta_title = serde_json::from_str::<serde_json::Value>(&blk.metadata_json)
                    .ok()
                    .and_then(|v| {
                        v.get("title")
                            .or_else(|| v.get("original_name"))
                            .and_then(|s| s.as_str())
                            .map(ToOwned::to_owned)
                    });

                match blk.kind.as_str() {
                    "image_ref" | "file_ref" => {
                        exported_block_count += 1;
                        if blk.availability == "missing" {
                            missing_attachments += 1;
                        }
                        let label = meta_title.or(blk.body).unwrap_or_else(|| blk.kind.clone());
                        let safe_label =
                            escape_markdown_plain_text(&label, &mut sanitization_notes);
                        if blk.availability == "missing" {
                            body_sections.push_str(&format!(
                                "> [缺失附件引用: {safe_label} ({})]\n\n",
                                blk.availability
                            ));
                        } else {
                            body_sections.push_str(&format!(
                                "> [附件引用: {safe_label} ({})]\n\n",
                                blk.availability
                            ));
                        }
                    }
                    "unknown" => {
                        exported_block_count += 1;
                        unknown_blocks += 1;
                        body_sections.push_str("> [未解析内容块]\n\n");
                    }
                    "code" | "artifact" => {
                        exported_block_count += 1;
                        if let Some(ref t) = meta_title {
                            let safe_t = escape_markdown_plain_text(t, &mut sanitization_notes);
                            body_sections.push_str(&format!("**Artifact:** {safe_t}\n\n"));
                        }
                        let code_body = blk.body.unwrap_or_default();
                        let fence = dynamic_backtick_fence(&code_body);
                        let lang = blk
                            .language
                            .as_deref()
                            .unwrap_or("")
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
                            .collect::<String>();
                        if code_body.ends_with('\n') {
                            body_sections
                                .push_str(&format!("{fence}{lang}\n{code_body}{fence}\n\n"));
                        } else {
                            body_sections
                                .push_str(&format!("{fence}{lang}\n{code_body}\n{fence}\n\n"));
                        }
                    }
                    "reasoning" => {
                        exported_block_count += 1;
                        let safe_text = sanitize_markdown_prose(
                            blk.body.as_deref().unwrap_or(""),
                            &mut sanitization_notes,
                        );
                        body_sections.push_str("> **[Visible Reasoning]**\n");
                        for line in safe_text.lines() {
                            body_sections.push_str("> ");
                            body_sections.push_str(line);
                            body_sections.push('\n');
                        }
                        body_sections.push('\n');
                    }
                    _ => {
                        exported_block_count += 1;
                        let safe_text = sanitize_markdown_prose(
                            blk.body.as_deref().unwrap_or(""),
                            &mut sanitization_notes,
                        );
                        body_sections.push_str(&safe_text);
                        body_sections.push_str("\n\n");
                    }
                }
            }
        }

        if omitted_reasoning > 0 {
            omissions.push(format!("collapsed_reasoning_omitted:{omitted_reasoning}"));
        }
        if omitted_restricted > 0 {
            omissions.push(format!("restricted_blocks_omitted:{omitted_restricted}"));
        }
        if missing_attachments > 0 {
            omissions.push(format!("missing_attachments:{missing_attachments}"));
        }
        if unknown_blocks > 0 {
            omissions.push(format!("unknown_blocks:{unknown_blocks}"));
        }

        let created_str =
            format_archive_timestamp(created_at, &time_precision, source_date.as_deref());
        let updated_str =
            format_archive_timestamp(updated_at, &time_precision, source_date.as_deref());
        let exported_at = Utc::now().to_rfc3339();
        let clean_source_url = adapters::sanitize_source_url(source_url.as_deref());

        let safe_title_h1 = escape_markdown_plain_text(&title, &mut sanitization_notes);

        let mut doc = String::new();
        if format == ExportFormat::ObsidianMarkdown {
            doc.push_str("---\n");
            doc.push_str("format: \"chatquarry-obsidian-v1\"\n");
            doc.push_str(&format!("conversation_id: {}\n", yaml_quoted(&cid)));
            doc.push_str(&format!("title: {}\n", yaml_quoted(&title)));
            doc.push_str(&format!("platform: {}\n", yaml_quoted(&platform)));
            doc.push_str(&format!("kind: {}\n", yaml_quoted(&kind)));
            doc.push_str(&format!("completeness: {}\n", yaml_quoted(&completeness)));
            doc.push_str(&format!("created: {}\n", yaml_quoted(&created_str)));
            doc.push_str(&format!("updated: {}\n", yaml_quoted(&updated_str)));
            doc.push_str(&format!(
                "time_precision: {}\n",
                yaml_quoted(&time_precision)
            ));
            doc.push_str(&format!("favorite: {}\n", favorite));
            if let Some(ref url) = clean_source_url {
                doc.push_str(&format!("source_url: {}\n", yaml_quoted(url)));
            }
            doc.push_str(&format!("exported_at: {}\n", yaml_quoted(&exported_at)));
            if omissions.is_empty() {
                doc.push_str("omissions: []\n");
            } else {
                doc.push_str("omissions:\n");
                for om in &omissions {
                    doc.push_str(&format!("  - {}\n", yaml_quoted(om)));
                }
            }
            if !sanitization_notes.is_empty() {
                doc.push_str("sanitization_notes:\n");
                for note in &sanitization_notes {
                    doc.push_str(&format!("  - {}\n", yaml_quoted(note)));
                }
            }
            doc.push_str("---\n\n");
        }

        doc.push_str(&format!("# {safe_title_h1}\n\n"));

        if format == ExportFormat::Markdown {
            doc.push_str(&format!(
                "- **Platform:** `{platform}` · **Completeness:** `{completeness}` · **Messages:** {}\n",
                visible_path.len()
            ));
            doc.push_str(&format!(
                "- **Created:** `{created_str}` · **Updated:** `{updated_str}` (`{time_precision}`)\n"
            ));
            if let Some(ref url) = clean_source_url {
                doc.push_str(&format!("- **Source URL:** {url}\n"));
            }
            if !omissions.is_empty() {
                doc.push_str(&format!("- **Omissions:** {}\n", omissions.join(", ")));
            }
            if !sanitization_notes.is_empty() {
                doc.push_str(&format!(
                    "- **Sanitization:** {}\n",
                    sanitization_notes.join(", ")
                ));
            }
            doc.push_str("\n---\n\n");
        }

        doc.push_str(&body_sections);

        Ok(RenderedMarkdownDoc {
            title,
            markdown: doc,
            message_count: visible_path.len(),
            block_count: exported_block_count,
            omissions,
            sanitization_notes,
        })
    }

    /// Exports a single conversation into `req.output_dir` using an atomic non-overwriting file.
    pub fn export_conversation_markdown(
        &self,
        req: &ExportMarkdownRequest,
    ) -> Result<ExportReport, CoreError> {
        let output_dir = PathBuf::from(req.output_dir.trim());
        validate_export_directory(&output_dir)?;
        // B4-02: Refuse writing exported files inside the active vault or its key directory!
        self.reject_if_inside_vault_or_key_dir(
            &output_dir,
            "export output directory cannot be inside the active vault directory",
        )?;

        let rendered = self.render_conversation_markdown(
            &req.conv_id,
            req.format,
            req.include_reasoning,
            req.branch_leaf_msg_id.as_deref(),
        )?;

        let (file_name, output_path) = write_exclusive_export_file(
            &output_dir,
            &rendered.title,
            &req.conv_id,
            &rendered.markdown,
        )?;

        Ok(ExportReport {
            conv_id: req.conv_id.clone(),
            format: req.format,
            file_name,
            output_path: output_path.display().to_string(),
            bytes_written: rendered.markdown.len(),
            message_count: rendered.message_count,
            block_count: rendered.block_count,
            omissions: rendered.omissions,
            sanitization_notes: rendered.sanitization_notes,
            plaintext_export_notice: true,
        })
    }
}
