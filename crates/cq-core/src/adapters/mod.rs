//! Platform adapters and shared security-bounded streaming parsers.
//!
//! Adapters are pure data translators: they NEVER access SQLite or write arbitrary files.

pub mod chatgpt;
pub mod claude;
pub mod deepseek;
pub mod manual;
pub mod web_capture;

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{DateTime, NaiveDate};
use serde_json::Value;
use zip::ZipArchive;

use crate::domain::{
    BlockAvailability, BlockVisibility, Completeness, ConversationKind, CoreError,
    ExperimentalDisclosure, IdentityQuality, IngestLimits, TimePrecision, TimeQuality,
};

const RECURSIVE_ARCHIVE_EXTS: &[&str] = &[
    ".zip", ".tar", ".gz", ".tgz", ".bz2", ".xz", ".7z", ".rar", ".zst",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalTime {
    pub utc_ms: Option<i64>,
    pub precision: TimePrecision,
    pub source_date: Option<String>,
    pub quality: TimeQuality,
}

impl CanonicalTime {
    pub fn unknown() -> Self {
        Self {
            utc_ms: None,
            precision: TimePrecision::Unknown,
            source_date: None,
            quality: TimeQuality::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalBlock {
    pub kind: String,
    pub body: Option<String>,
    pub language: Option<String>,
    pub mime_type: Option<String>,
    pub source_type: Option<String>,
    pub visibility: BlockVisibility,
    pub searchable: bool,
    pub availability: BlockAvailability,
    pub metadata_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalMessage {
    pub native_id: Option<String>,
    /// Adapter-local unique node key used to resolve `parent_key` and `active_node_key`.
    pub local_key: String,
    pub parent_key: Option<String>,
    pub position: i64,
    pub role: String,
    pub structural: bool,
    pub model: Option<String>,
    pub created: CanonicalTime,
    pub updated: CanonicalTime,
    pub status: String,
    pub blocks: Vec<CanonicalBlock>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalConversation {
    pub native_id: Option<String>,
    pub kind: ConversationKind,
    pub title: String,
    pub source_url: Option<String>,
    pub created: CanonicalTime,
    pub updated: CanonicalTime,
    pub completeness: Completeness,
    pub active_node_key: Option<String>,
    pub messages: Vec<CanonicalMessage>,
    pub warnings: Vec<String>,
    /// Optional secondary `(namespace, source_id, identity_quality)` aliases.
    pub source_refs: Vec<(String, String, IdentityQuality)>,
}

/// Stream-friendly metadata header for a parsed source (holds NO conversation bodies, B2-06).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceHeader {
    pub platform: String,
    pub adapter_id: String,
    pub adapter_version: String,
    pub source_kind: String,
    pub disclosure: Option<ExperimentalDisclosure>,
    pub strong_account_id: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSource {
    pub platform: String,
    pub adapter_id: String,
    pub adapter_version: String,
    pub source_kind: String,
    pub disclosure: Option<ExperimentalDisclosure>,
    pub strong_account_id: Option<String>,
    pub conversations: Vec<CanonicalConversation>,
    pub warnings: Vec<String>,
}

/// Validated metadata for an individual ZIP archive entry.
#[derive(Debug, Clone)]
pub struct ValidatedZipEntry {
    pub index: usize,
    pub normalized_name: String,
    pub compressed_size: u64,
    pub declared_size: u64,
}

/// Validated single-root export layout inside a ZIP archive (B2-01).
#[derive(Debug, Clone)]
pub struct ValidatedZipLayout<'a> {
    pub conv_entries: Vec<&'a ValidatedZipEntry>,
    pub identity_entry: Option<&'a ValidatedZipEntry>,
}

/// Cumulative byte and compression-ratio budget tracker across all entries in a source.
#[derive(Debug, Clone)]
pub struct SourceBudget {
    pub limits: IngestLimits,
    pub total_uncompressed_read: u64,
    pub total_compressed_bytes: u64,
}

impl SourceBudget {
    pub fn new(limits: IngestLimits) -> Self {
        Self {
            limits,
            total_uncompressed_read: 0,
            total_compressed_bytes: 0,
        }
    }

    pub fn record_entry_compressed(&mut self, compressed: u64) -> Result<(), CoreError> {
        self.total_compressed_bytes = self
            .total_compressed_bytes
            .checked_add(compressed)
            .ok_or(CoreError::SecurityLimitExceeded("compressed byte overflow"))?;
        Ok(())
    }

    pub fn add_uncompressed(&mut self, n: u64, enforce_ratio: bool) -> Result<(), CoreError> {
        self.total_uncompressed_read =
            self.total_uncompressed_read
                .checked_add(n)
                .ok_or(CoreError::SecurityLimitExceeded(
                    "uncompressed byte overflow",
                ))?;
        if self.total_uncompressed_read > self.limits.max_total_uncompressed_bytes {
            return Err(CoreError::SecurityLimitExceeded(
                "total uncompressed byte limit exceeded",
            ));
        }
        if enforce_ratio && self.total_uncompressed_read > 0 {
            if self.total_compressed_bytes == 0 {
                return Err(CoreError::SecurityLimitExceeded(
                    "zero compressed length with non-empty payload",
                ));
            }
            let max_allowed = self
                .total_compressed_bytes
                .saturating_mul(self.limits.max_compression_ratio);
            if self.total_uncompressed_read > max_allowed {
                return Err(CoreError::SecurityLimitExceeded(
                    "cumulative compression ratio exceeded",
                ));
            }
        }
        Ok(())
    }
}

/// Streaming reader enforcing per-entry byte count, ratio, zero-compressed check, and global budget.
pub struct BudgetedReader<'a, R: Read> {
    inner: R,
    entry_read: u64,
    entry_compressed: u64,
    enforce_ratio: bool,
    budget: &'a mut SourceBudget,
    limit_error: Option<CoreError>,
}

impl<'a, R: Read> BudgetedReader<'a, R> {
    pub fn new(
        inner: R,
        entry_compressed: u64,
        enforce_ratio: bool,
        budget: &'a mut SourceBudget,
    ) -> Self {
        Self {
            inner,
            entry_read: 0,
            entry_compressed,
            enforce_ratio,
            budget,
            limit_error: None,
        }
    }

    pub fn take_limit_error(&mut self) -> Option<CoreError> {
        self.limit_error.take()
    }

    /// Drains any remaining bytes to EOF (triggering ZIP CRC verification) within budget.
    pub fn drain_to_eof(&mut self) -> Result<(), CoreError> {
        let mut buf = [0u8; 8192];
        loop {
            match self.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(_) => {}
                Err(err) => {
                    if let Some(limit_err) = self.take_limit_error() {
                        return Err(limit_err);
                    }
                    if err.kind() == io::ErrorKind::InvalidData {
                        return Err(CoreError::MalformedInput("archive crc or deflate error"));
                    }
                    return Err(CoreError::from_io(&err, "drain_entry_eof"));
                }
            }
        }
    }
}

impl<R: Read> Read for BudgetedReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n == 0 {
            return Ok(0);
        }
        let n_u64 = n as u64;
        let Some(next_entry) = self.entry_read.checked_add(n_u64) else {
            self.limit_error = Some(CoreError::SecurityLimitExceeded("entry byte overflow"));
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "entry byte overflow",
            ));
        };
        self.entry_read = next_entry;

        if self.enforce_ratio {
            if self.entry_compressed == 0 {
                self.limit_error = Some(CoreError::SecurityLimitExceeded(
                    "zero compressed length with non-empty entry",
                ));
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "zero compressed length",
                ));
            }
            let max_entry_by_ratio = self
                .entry_compressed
                .saturating_mul(self.budget.limits.max_compression_ratio);
            if self.entry_read > max_entry_by_ratio {
                self.limit_error = Some(CoreError::SecurityLimitExceeded(
                    "entry compression ratio limit exceeded",
                ));
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "entry compression ratio exceeded",
                ));
            }
        }

        if let Err(err) = self.budget.add_uncompressed(n_u64, self.enforce_ratio) {
            self.limit_error = Some(err);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "global uncompressed budget exceeded",
            ));
        }

        Ok(n)
    }
}

/// Pre-checks the entire ZIP central directory before streaming any entry (FRAMEWORK_V2 §5.3).
pub fn validate_zip_directory<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    limits: &IngestLimits,
) -> Result<Vec<ValidatedZipEntry>, CoreError> {
    let entry_count = archive.len();
    if entry_count == 0 {
        return Err(CoreError::MalformedInput("empty zip archive"));
    }
    if entry_count > limits.max_zip_entries {
        return Err(CoreError::SecurityLimitExceeded(
            "zip entry count limit exceeded",
        ));
    }

    let mut seen_lower = HashSet::with_capacity(entry_count);
    let mut entries = Vec::with_capacity(entry_count);
    let mut total_declared_uncompressed: u64 = 0;
    let mut total_declared_compressed: u64 = 0;

    for i in 0..entry_count {
        let file = archive
            .by_index_raw(i)
            .map_err(|_| CoreError::MalformedInput("corrupt zip central directory"))?;

        if file.encrypted() {
            return Err(CoreError::SecurityLimitExceeded(
                "encrypted zip entry rejected",
            ));
        }

        // Detect POSIX symlink entries via external unix mode bits (S_IFLNK = 0o120000).
        if let Some(mode) = file.unix_mode() {
            if (mode & 0o170000) == 0o120000 {
                return Err(CoreError::SymlinkRejected);
            }
        }

        let raw_name = file.name();
        if raw_name.is_empty()
            || raw_name.contains('\0')
            || raw_name.chars().any(|c| c.is_control())
        {
            return Err(CoreError::SecurityLimitExceeded(
                "invalid control character in zip entry path",
            ));
        }
        if raw_name.starts_with('/') || raw_name.starts_with('\\') {
            return Err(CoreError::SecurityLimitExceeded(
                "absolute zip entry path rejected",
            ));
        }
        if raw_name.len() >= 2
            && raw_name.as_bytes()[0].is_ascii_alphabetic()
            && raw_name.as_bytes()[1] == b':'
        {
            return Err(CoreError::SecurityLimitExceeded(
                "drive-prefixed zip entry path rejected",
            ));
        }

        let is_dir = raw_name.ends_with('/') || raw_name.ends_with('\\');
        let trimmed = raw_name.trim_end_matches(['/', '\\']);
        if trimmed.is_empty() {
            return Err(CoreError::SecurityLimitExceeded(
                "empty normalized zip path",
            ));
        }

        let mut parts = Vec::new();
        for seg in trimmed.split(['/', '\\']) {
            if seg.is_empty() || seg == "." || seg == ".." {
                return Err(CoreError::SecurityLimitExceeded(
                    "zip path traversal segment rejected",
                ));
            }
            parts.push(seg);
        }
        let normalized = parts.join("/");
        let lower = normalized.to_ascii_lowercase();

        if !seen_lower.insert(lower.clone()) {
            return Err(CoreError::SecurityLimitExceeded(
                "duplicate zip entry path rejected",
            ));
        }

        if is_dir {
            continue;
        }

        if RECURSIVE_ARCHIVE_EXTS
            .iter()
            .any(|ext| lower.ends_with(ext))
        {
            return Err(CoreError::SecurityLimitExceeded(
                "recursive archive inside zip rejected",
            ));
        }

        let compressed_size = file.compressed_size();
        let declared_size = file.size();

        if compressed_size == 0 && declared_size > 0 {
            return Err(CoreError::SecurityLimitExceeded(
                "zero compressed length with positive declared size",
            ));
        }
        if declared_size > 0
            && declared_size > compressed_size.saturating_mul(limits.max_compression_ratio)
        {
            return Err(CoreError::SecurityLimitExceeded(
                "declared entry compression ratio exceeded",
            ));
        }

        total_declared_compressed = total_declared_compressed
            .checked_add(compressed_size)
            .ok_or(CoreError::SecurityLimitExceeded("compressed size overflow"))?;
        total_declared_uncompressed = total_declared_uncompressed
            .checked_add(declared_size)
            .ok_or(CoreError::SecurityLimitExceeded(
                "uncompressed size overflow",
            ))?;
        if total_declared_uncompressed > limits.max_total_uncompressed_bytes {
            return Err(CoreError::SecurityLimitExceeded(
                "declared total uncompressed size limit exceeded",
            ));
        }
        if total_declared_uncompressed > 0
            && total_declared_uncompressed
                > total_declared_compressed.saturating_mul(limits.max_compression_ratio)
        {
            return Err(CoreError::SecurityLimitExceeded(
                "declared cumulative compression ratio exceeded",
            ));
        }

        entries.push(ValidatedZipEntry {
            index: i,
            normalized_name: normalized,
            compressed_size,
            declared_size,
        });
    }

    if entries.is_empty() {
        return Err(CoreError::MalformedInput("zip archive contains no files"));
    }

    Ok(entries)
}

/// True streaming parser over a top-level JSON array (`[ elem1, elem2, ... ]`).
///
/// Enforces exact `max_json_depth`, exact `max_conversation_bytes` per element, valid UTF-8,
/// and rejects truncated streams or trailing garbage without buffering the whole file.
pub struct JsonArrayStream<'a, R: Read> {
    reader: BudgetedReader<'a, R>,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    started: bool,
    finished: bool,
    max_depth: usize,
    max_element_bytes: u64,
}

impl<'a, R: Read> JsonArrayStream<'a, R> {
    pub fn new(reader: BudgetedReader<'a, R>, max_depth: usize, max_element_bytes: u64) -> Self {
        Self {
            reader,
            buf: vec![0u8; 16 * 1024],
            pos: 0,
            len: 0,
            started: false,
            finished: false,
            max_depth,
            max_element_bytes,
        }
    }

    fn next_byte(&mut self) -> Result<Option<u8>, CoreError> {
        if self.pos < self.len {
            let b = self.buf[self.pos];
            self.pos += 1;
            return Ok(Some(b));
        }
        self.pos = 0;
        self.len = match self.reader.read(&mut self.buf) {
            Ok(n) => n,
            Err(err) => {
                if let Some(limit_err) = self.reader.take_limit_error() {
                    return Err(limit_err);
                }
                if err.kind() == io::ErrorKind::InvalidData {
                    return Err(CoreError::MalformedInput("archive crc or deflate error"));
                }
                return Err(CoreError::from_io(&err, "read_json_stream"));
            }
        };
        if self.len == 0 {
            return Ok(None);
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(Some(b))
    }

    fn skip_ws(&mut self) -> Result<Option<u8>, CoreError> {
        while let Some(b) = self.next_byte()? {
            if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                return Ok(Some(b));
            }
        }
        Ok(None)
    }

    /// Reads the next raw JSON element bytes from the array, or `Ok(None)` at clean EOF.
    pub fn next_element(&mut self) -> Result<Option<Vec<u8>>, CoreError> {
        if self.finished {
            return Ok(None);
        }

        if !self.started {
            // Allow optional UTF-8 BOM at stream start.
            let mut first = self.skip_ws()?;
            if first == Some(0xEF) {
                let b2 = self.next_byte()?;
                let b3 = self.next_byte()?;
                if b2 != Some(0xBB) || b3 != Some(0xBF) {
                    return Err(CoreError::MalformedInput("invalid utf-8 bom"));
                }
                first = self.skip_ws()?;
            }
            if first != Some(b'[') {
                return Err(CoreError::UnsupportedFormat("expected json array root"));
            }
            if self.max_depth == 0 {
                return Err(CoreError::SecurityLimitExceeded(
                    "json depth limit exceeded",
                ));
            }
            self.started = true;
            match self.skip_ws()? {
                Some(b']') => {
                    self.verify_trailing_eof()?;
                    self.finished = true;
                    return Ok(None);
                }
                Some(b) => return self.read_value_starting_with(b),
                None => return Err(CoreError::MalformedInput("truncated json array")),
            }
        }

        match self.skip_ws()? {
            Some(b',') => match self.skip_ws()? {
                Some(b']') => Err(CoreError::MalformedInput("trailing comma in json array")),
                Some(b) => self.read_value_starting_with(b),
                None => Err(CoreError::MalformedInput("truncated json after comma")),
            },
            Some(b']') => {
                self.verify_trailing_eof()?;
                self.finished = true;
                Ok(None)
            }
            Some(_) => Err(CoreError::MalformedInput("expected comma or array end")),
            None => Err(CoreError::MalformedInput("unterminated json array")),
        }
    }

    fn verify_trailing_eof(&mut self) -> Result<(), CoreError> {
        if self.skip_ws()?.is_some() {
            return Err(CoreError::MalformedInput(
                "trailing garbage after json array",
            ));
        }
        self.reader.drain_to_eof()
    }

    fn read_value_starting_with(&mut self, first: u8) -> Result<Option<Vec<u8>>, CoreError> {
        // Depth starts at 1 for the outer JSON array `[`.
        let mut elem = Vec::with_capacity(1024);
        let push_byte = |vec: &mut Vec<u8>, b: u8, limit: u64| -> Result<(), CoreError> {
            if (vec.len() as u64) >= limit {
                return Err(CoreError::SecurityLimitExceeded(
                    "single conversation json byte budget exceeded",
                ));
            }
            vec.push(b);
            Ok(())
        };

        push_byte(&mut elem, first, self.max_element_bytes)?;

        if matches!(first, b'{' | b'[') {
            let mut rel_depth: usize = 1;
            if 1 + rel_depth > self.max_depth {
                return Err(CoreError::SecurityLimitExceeded(
                    "json depth limit exceeded",
                ));
            }
            let mut in_string = false;
            let mut escaped = false;

            while rel_depth > 0 {
                let Some(b) = self.next_byte()? else {
                    return Err(CoreError::MalformedInput("truncated json element"));
                };
                push_byte(&mut elem, b, self.max_element_bytes)?;

                if in_string {
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        in_string = false;
                    }
                } else {
                    match b {
                        b'"' => in_string = true,
                        b'{' | b'[' => {
                            rel_depth = rel_depth
                                .checked_add(1)
                                .ok_or(CoreError::SecurityLimitExceeded("json depth overflow"))?;
                            if 1 + rel_depth > self.max_depth {
                                return Err(CoreError::SecurityLimitExceeded(
                                    "json depth limit exceeded",
                                ));
                            }
                        }
                        b'}' | b']' => {
                            rel_depth -= 1;
                        }
                        _ => {}
                    }
                }
            }
        } else {
            return Err(CoreError::UnsupportedFormat(
                "expected json object element in conversations array",
            ));
        }

        if std::str::from_utf8(&elem).is_err() {
            return Err(CoreError::MalformedInput("invalid utf-8 in json element"));
        }

        Ok(Some(elem))
    }
}

/// Reads a bounded small JSON object (e.g. `user.json` / `users.json`) checking depth & budget.
pub fn read_bounded_json_value<R: Read>(
    mut reader: BudgetedReader<'_, R>,
    max_bytes: u64,
    max_depth: usize,
) -> Result<Value, CoreError> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(err) => {
                if let Some(limit_err) = reader.take_limit_error() {
                    return Err(limit_err);
                }
                if err.kind() == io::ErrorKind::InvalidData {
                    return Err(CoreError::MalformedInput("archive crc or deflate error"));
                }
                return Err(CoreError::from_io(&err, "read_small_json"));
            }
        };
        if n == 0 {
            break;
        }
        if (data.len() as u64).saturating_add(n as u64) > max_bytes {
            return Err(CoreError::SecurityLimitExceeded(
                "metadata json byte limit exceeded",
            ));
        }
        data.extend_from_slice(&buf[..n]);
    }

    let text =
        std::str::from_utf8(&data).map_err(|_| CoreError::MalformedInput("invalid utf-8"))?;
    let trimmed = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    validate_json_depth(trimmed.as_bytes(), max_depth)?;
    serde_json::from_str(trimmed).map_err(|_| CoreError::MalformedInput("invalid json syntax"))
}

/// Checks exact nesting depth of a JSON byte slice.
pub fn validate_json_depth(bytes: &[u8], max_depth: usize) -> Result<(), CoreError> {
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    for &b in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else {
            match b {
                b'"' => in_string = true,
                b'{' | b'[' => {
                    depth = depth
                        .checked_add(1)
                        .ok_or(CoreError::SecurityLimitExceeded("json depth overflow"))?;
                    if depth > max_depth {
                        return Err(CoreError::SecurityLimitExceeded(
                            "json depth limit exceeded",
                        ));
                    }
                }
                b'}' | b']' => {
                    depth = depth.saturating_sub(1);
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Enforces single text block byte limit (FRAMEWORK_V2 §5.3).
pub fn check_block_size(text: &str, limits: &IngestLimits) -> Result<(), CoreError> {
    if text.len() > limits.max_block_bytes {
        return Err(CoreError::SecurityLimitExceeded(
            "single content block byte limit exceeded",
        ));
    }
    Ok(())
}

/// Strips oversized inline `data:<mime>;base64,<payload>` sequences and emits missing image refs.
pub fn strip_oversized_base64(
    text: &str,
    max_inline_bytes: usize,
    warnings: &mut Vec<String>,
) -> (String, Vec<CanonicalBlock>) {
    let mut cleaned = String::with_capacity(text.len());
    let mut extra_blocks = Vec::new();
    let mut cursor = 0;

    while let Some(rel_start) = text[cursor..].find("data:") {
        let start = cursor + rel_start;
        let rest = &text[start..];
        let Some(marker_pos) = rest.find(";base64,") else {
            cleaned.push_str(&text[cursor..start + 5]);
            cursor = start + 5;
            continue;
        };

        let mime = &rest[5..marker_pos];
        if mime.is_empty()
            || mime.len() > 64
            || !mime
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'+' | b'-' | b'.'))
        {
            cleaned.push_str(&text[cursor..start + 5]);
            cursor = start + 5;
            continue;
        }

        let payload_start = start + marker_pos + 8;
        let payload_len = text[payload_start..]
            .bytes()
            .take_while(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_')
            })
            .count();
        let payload_end = payload_start + payload_len;

        if payload_len > max_inline_bytes {
            cleaned.push_str(&text[cursor..start]);
            cleaned.push_str("[已省略超大内联 Base64 媒体]");
            if !warnings.iter().any(|w| w == "oversized_base64_skipped") {
                warnings.push("oversized_base64_skipped".to_string());
            }
            extra_blocks.push(CanonicalBlock {
                kind: if mime.starts_with("image/") {
                    "image_ref".to_string()
                } else {
                    "file_ref".to_string()
                },
                body: None,
                language: None,
                mime_type: Some(mime.to_string()),
                source_type: Some("inline_base64".to_string()),
                visibility: BlockVisibility::Normal,
                searchable: false,
                availability: BlockAvailability::Missing,
                metadata_json: serde_json::json!({
                    "reason": "oversized_inline_base64_skipped",
                    "encoded_bytes": payload_len
                })
                .to_string(),
            });
            cursor = payload_end;
        } else {
            cleaned.push_str(&text[cursor..payload_end]);
            cursor = payload_end;
        }
    }

    cleaned.push_str(&text[cursor..]);
    (cleaned, extra_blocks)
}

/// Parses platform timestamps into UTC ms + precision without fabricating precision.
pub fn parse_timestamp_value(val: Option<&Value>) -> CanonicalTime {
    let Some(v) = val else {
        return CanonicalTime::unknown();
    };
    match v {
        Value::Null => CanonicalTime::unknown(),
        Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                if i <= 0 {
                    return CanonicalTime::unknown();
                }
                if i >= 100_000_000_000 {
                    CanonicalTime {
                        utc_ms: Some(i),
                        precision: TimePrecision::Ms,
                        source_date: None,
                        quality: TimeQuality::Exact,
                    }
                } else {
                    CanonicalTime {
                        utc_ms: i.checked_mul(1000),
                        precision: TimePrecision::S,
                        source_date: None,
                        quality: TimeQuality::Exact,
                    }
                }
            } else if let Some(f) = num.as_f64() {
                if !f.is_finite() || f <= 0.0 {
                    return CanonicalTime::unknown();
                }
                if f >= 100_000_000_000.0 {
                    CanonicalTime {
                        utc_ms: Some(f.round() as i64),
                        precision: TimePrecision::Ms,
                        source_date: None,
                        quality: TimeQuality::Exact,
                    }
                } else {
                    let has_subsec = (f.fract()).abs() > 1e-6;
                    CanonicalTime {
                        utc_ms: Some((f * 1000.0).round() as i64),
                        precision: if has_subsec {
                            TimePrecision::Ms
                        } else {
                            TimePrecision::S
                        },
                        source_date: None,
                        quality: TimeQuality::Exact,
                    }
                }
            } else {
                CanonicalTime::unknown()
            }
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return CanonicalTime::unknown();
            }
            if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
                let has_subsec = dt.timestamp_subsec_millis() > 0;
                return CanonicalTime {
                    utc_ms: Some(dt.timestamp_millis()),
                    precision: if has_subsec {
                        TimePrecision::Ms
                    } else {
                        TimePrecision::S
                    },
                    source_date: None,
                    quality: TimeQuality::Exact,
                };
            }
            // Date-only string without timezone: preserve source_date without fabricating ms.
            if NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").is_ok() {
                return CanonicalTime {
                    utc_ms: None,
                    precision: TimePrecision::Day,
                    source_date: Some(trimmed.to_string()),
                    quality: TimeQuality::Approximate,
                };
            }
            if let Ok(f) = trimmed.parse::<f64>() {
                if f.is_finite() && f > 0.0 {
                    return parse_timestamp_value(Some(&serde_json::json!(f)));
                }
            }
            CanonicalTime::unknown()
        }
        _ => CanonicalTime::unknown(),
    }
}

/// Validates and sanitizes an optional external source URL (http/https only, no credentials).
pub fn sanitize_source_url(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() || s.len() > 2048 || s.chars().any(|c| c.is_control()) {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return None;
    }
    // Reject embedded userinfo (`https://user:pass@host`) to avoid credential persistence.
    let after_scheme = if lower.starts_with("https://") {
        &s[8..]
    } else {
        &s[7..]
    };
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(s.to_string())
}

/// Streams conversations from a local file without retaining the whole archive in memory (B2-06).
///
/// Shares identical layout, security, and identity validation between preview and ingest (B2-01).
pub fn stream_parse_file<F>(
    path: &Path,
    limits: &IngestLimits,
    is_demo: bool,
    explicit_platform: Option<&str>,
    title_override: Option<&str>,
    mut on_conversation: F,
) -> Result<SourceHeader, CoreError>
where
    F: FnMut(usize, CanonicalConversation) -> Result<(), CoreError>,
{
    let mut file = File::open(path).map_err(|e| CoreError::from_io(&e, "open_import_file"))?;
    let mut magic = [0u8; 4];
    let read_n = file
        .read(&mut magic)
        .map_err(|e| CoreError::from_io(&e, "peek_import_file"))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| CoreError::from_io(&e, "rewind_import_file"))?;

    if read_n == 0 {
        return Err(CoreError::MalformedInput("empty import file"));
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    // ZIP signature: PK\x03\x04 or PK\x05\x06 (empty zip)
    if (read_n >= 4 && (&magic == b"PK\x03\x04" || &magic == b"PK\x05\x06")) || ext == "zip" {
        return detect_and_stream_zip(
            file,
            limits,
            is_demo,
            explicit_platform,
            &mut on_conversation,
        );
    }

    if ext == "txt" || ext == "md" || ext == "markdown" {
        let platform = explicit_platform
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("manual");
        let parsed =
            manual::parse_text_or_markdown_file(path, platform, title_override, limits, is_demo)?;
        for (idx, conv) in parsed.conversations.into_iter().enumerate() {
            on_conversation(idx, conv)?;
        }
        return Ok(SourceHeader {
            platform: parsed.platform,
            adapter_id: parsed.adapter_id,
            adapter_version: parsed.adapter_version,
            source_kind: parsed.source_kind,
            disclosure: parsed.disclosure,
            strong_account_id: parsed.strong_account_id,
            warnings: parsed.warnings,
        });
    }

    // Check if JSON array (ChatGPT / DeepSeek / Claude standalone conversations.json)
    if ext == "json" || looks_like_json(&magic[..read_n]) {
        return detect_and_stream_json_file(
            file,
            limits,
            is_demo,
            explicit_platform,
            &mut on_conversation,
        );
    }

    Err(CoreError::UnsupportedFormat(
        "unrecognized file extension or binary content",
    ))
}

fn looks_like_json(prefix: &[u8]) -> bool {
    let trimmed = prefix.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(prefix);
    trimmed
        .iter()
        .find(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .is_some_and(|b| matches!(b, b'[' | b'{'))
}

fn entry_parent_dir(normalized_name: &str) -> &str {
    match normalized_name.rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    }
}

fn entry_basename(normalized_name: &str) -> &str {
    normalized_name
        .rsplit('/')
        .next()
        .unwrap_or(normalized_name)
}

pub fn is_identity_json_entry(normalized_name: &str) -> bool {
    let base = entry_basename(normalized_name);
    base.eq_ignore_ascii_case("user.json") || base.eq_ignore_ascii_case("users.json")
}

/// Validates that a ZIP contains a single unambiguous export root and at most one matching
/// identity file under that exact same root (B2-01). Rejects mixed/multi-root archives cleanly.
pub fn validate_zip_export_layout<'a>(
    entries: &'a [ValidatedZipEntry],
) -> Result<ValidatedZipLayout<'a>, CoreError> {
    let mut conv_entries: Vec<&'a ValidatedZipEntry> = entries
        .iter()
        .filter(|e| is_conversations_json_entry(&e.normalized_name))
        .collect();
    let identity_entries: Vec<&'a ValidatedZipEntry> = entries
        .iter()
        .filter(|e| is_identity_json_entry(&e.normalized_name))
        .collect();

    if identity_entries.len() > 1 {
        return Err(CoreError::AccountScopeConflict);
    }

    if conv_entries.is_empty() {
        return Err(CoreError::UnsupportedFormat(
            "zip archive has no recognized conversations json entry",
        ));
    }

    let mut conv_roots: HashSet<&str> = HashSet::new();
    for entry in &conv_entries {
        conv_roots.insert(entry_parent_dir(&entry.normalized_name));
    }
    if conv_roots.len() > 1 {
        return Err(CoreError::OwnershipViolation(
            "multiple conversation export roots in zip archive rejected",
        ));
    }

    let root_dir = *conv_roots.iter().next().expect("non-empty conv_roots");
    let identity_entry = identity_entries.into_iter().next();
    if let Some(id_entry) = identity_entry {
        if entry_parent_dir(&id_entry.normalized_name) != root_dir {
            return Err(CoreError::OwnershipViolation(
                "identity file root does not match conversations export root",
            ));
        }
    }

    // Deterministic shard order independent of ZIP central directory order.
    conv_entries.sort_by(|a, b| a.normalized_name.cmp(&b.normalized_name));

    Ok(ValidatedZipLayout {
        conv_entries,
        identity_entry,
    })
}

/// Strictly extracts a single unambiguous account ID from `user.json` / `users.json` (B2-01).
///
/// Rejects multi-user arrays or conflicting ID fields instead of silently picking the first item.
pub fn extract_single_user_identity(
    val: &Value,
    id_fields: &[&str],
) -> Result<Option<String>, CoreError> {
    match val {
        Value::Null => Ok(None),
        Value::Array(arr) => {
            if arr.is_empty() {
                return Ok(None);
            }
            if arr.len() > 1 {
                return Err(CoreError::AccountScopeConflict);
            }
            let obj = arr[0].as_object().ok_or(CoreError::MalformedInput(
                "user identity item must be object",
            ))?;
            extract_id_from_user_obj(obj, id_fields)
        }
        Value::Object(obj) => extract_id_from_user_obj(obj, id_fields),
        _ => Err(CoreError::MalformedInput(
            "user identity file must be json object or array",
        )),
    }
}

fn extract_id_from_user_obj(
    obj: &serde_json::Map<String, Value>,
    id_fields: &[&str],
) -> Result<Option<String>, CoreError> {
    let mut found: Option<String> = None;
    for field in id_fields {
        if let Some(s) = obj
            .get(*field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(ref existing) = found {
                if existing != s {
                    return Err(CoreError::AccountScopeConflict);
                }
            } else {
                found = Some(s.to_string());
            }
        }
    }
    Ok(found)
}

/// Returns `true` when a source message carries an explicit hidden marker (B2-02).
pub fn is_explicitly_hidden_message(msg_obj: &serde_json::Map<String, Value>) -> bool {
    let direct_hidden = msg_obj
        .get("is_visually_hidden_from_conversation")
        .and_then(Value::as_bool)
        == Some(true)
        || msg_obj.get("is_hidden").and_then(Value::as_bool) == Some(true);
    if direct_hidden {
        return true;
    }
    if let Some(meta) = msg_obj.get("metadata").and_then(Value::as_object) {
        if meta
            .get("is_visually_hidden_from_conversation")
            .and_then(Value::as_bool)
            == Some(true)
            || meta.get("is_hidden").and_then(Value::as_bool) == Some(true)
        {
            return true;
        }
    }
    false
}

fn detect_and_stream_zip<F>(
    file: File,
    limits: &IngestLimits,
    is_demo: bool,
    explicit_platform: Option<&str>,
    on_conversation: &mut F,
) -> Result<SourceHeader, CoreError>
where
    F: FnMut(usize, CanonicalConversation) -> Result<(), CoreError>,
{
    let mut archive =
        ZipArchive::new(file).map_err(|_| CoreError::MalformedInput("invalid zip container"))?;
    let entries = validate_zip_directory(&mut archive, limits)?;
    let layout = validate_zip_export_layout(&entries)?;

    let has_claude_users = layout
        .identity_entry
        .is_some_and(|e| entry_basename(&e.normalized_name).eq_ignore_ascii_case("users.json"));

    // Peek the first conversation element safely under limits to identify platform schema.
    let first_entry = layout.conv_entries[0];
    let detected = {
        let mut probe_budget = SourceBudget::new(*limits);
        probe_budget.record_entry_compressed(first_entry.compressed_size)?;
        let zf = archive
            .by_index(first_entry.index)
            .map_err(|_| CoreError::MalformedInput("cannot open zip entry"))?;
        let reader = BudgetedReader::new(zf, first_entry.compressed_size, true, &mut probe_budget);
        let mut stream =
            JsonArrayStream::new(reader, limits.max_json_depth, limits.max_conversation_bytes);
        match stream.next_element()? {
            Some(elem_bytes) => {
                let elem: Value = serde_json::from_slice(&elem_bytes)
                    .map_err(|_| CoreError::MalformedInput("invalid json in first conversation"))?;
                classify_conversation_element(&elem, has_claude_users)?
            }
            None => explicit_platform
                .and_then(|p| match p.trim().to_ascii_lowercase().as_str() {
                    "chatgpt" => Some("chatgpt"),
                    "deepseek" => Some("deepseek"),
                    "claude" => Some("claude"),
                    _ => None,
                })
                .ok_or(CoreError::UnsupportedFormat(
                    "cannot detect platform from empty conversations array",
                ))?,
        }
    };

    if let Some(exp) = explicit_platform.map(str::trim).filter(|s| !s.is_empty()) {
        if !exp.eq_ignore_ascii_case(detected) {
            return Err(CoreError::UnsupportedFormat(
                "file format does not match selected platform",
            ));
        }
    }

    match detected {
        "chatgpt" => chatgpt::stream_zip(&mut archive, &layout, limits, is_demo, on_conversation),
        "deepseek" => deepseek::stream_zip(&mut archive, &layout, limits, is_demo, on_conversation),
        "claude" => claude::stream_zip(&mut archive, &layout, limits, is_demo, on_conversation),
        _ => Err(CoreError::UnsupportedFormat("unsupported platform export")),
    }
}

fn detect_and_stream_json_file<F>(
    mut file: File,
    limits: &IngestLimits,
    is_demo: bool,
    explicit_platform: Option<&str>,
    on_conversation: &mut F,
) -> Result<SourceHeader, CoreError>
where
    F: FnMut(usize, CanonicalConversation) -> Result<(), CoreError>,
{
    // Peek first non-whitespace byte: a JSON object `{` may be a `chatquarry-web-capture-v1`
    // fallback file exported by the browser extension.
    let first_non_ws = {
        let mut b = [0u8; 1];
        let mut found = None;
        for _ in 0..4096 {
            let n = file
                .read(&mut b)
                .map_err(|e| CoreError::from_io(&e, "peek_json_first_byte"))?;
            if n == 0 {
                break;
            }
            if !b[0].is_ascii_whitespace() {
                found = Some(b[0]);
                break;
            }
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|e| CoreError::from_io(&e, "rewind_after_json_peek"))?;
        found
    };

    if first_non_ws == Some(b'{') {
        return web_capture::stream_json_reader(
            file,
            limits,
            is_demo,
            explicit_platform,
            on_conversation,
        );
    }

    let detected = {
        let mut probe_budget = SourceBudget::new(*limits);
        let reader = BudgetedReader::new(&mut file, 0, false, &mut probe_budget);
        let mut stream =
            JsonArrayStream::new(reader, limits.max_json_depth, limits.max_conversation_bytes);
        match stream.next_element()? {
            Some(elem_bytes) => {
                let elem: Value = serde_json::from_slice(&elem_bytes)
                    .map_err(|_| CoreError::MalformedInput("invalid json conversation element"))?;
                classify_conversation_element(&elem, false)?
            }
            None => explicit_platform
                .and_then(|p| match p.trim().to_ascii_lowercase().as_str() {
                    "chatgpt" => Some("chatgpt"),
                    "deepseek" => Some("deepseek"),
                    "claude" => Some("claude"),
                    _ => None,
                })
                .ok_or(CoreError::UnsupportedFormat(
                    "cannot detect platform from empty json array",
                ))?,
        }
    };

    if let Some(exp) = explicit_platform.map(str::trim).filter(|s| !s.is_empty()) {
        if !exp.eq_ignore_ascii_case(detected) {
            return Err(CoreError::UnsupportedFormat(
                "file format does not match selected platform",
            ));
        }
    }

    file.seek(SeekFrom::Start(0))
        .map_err(|e| CoreError::from_io(&e, "rewind_json_file"))?;

    match detected {
        "chatgpt" => chatgpt::stream_json_reader(file, limits, is_demo, on_conversation),
        "deepseek" => deepseek::stream_json_reader(file, limits, is_demo, on_conversation),
        "claude" => claude::stream_json_reader(file, limits, is_demo, on_conversation),
        _ => Err(CoreError::UnsupportedFormat("unsupported json export")),
    }
}

pub fn is_conversations_json_entry(normalized_name: &str) -> bool {
    let base = normalized_name
        .rsplit('/')
        .next()
        .unwrap_or(normalized_name)
        .to_ascii_lowercase();
    if base == "conversations.json" {
        return true;
    }
    if let Some(rest) = base
        .strip_prefix("conversations-")
        .and_then(|s| s.strip_suffix(".json"))
    {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn classify_conversation_element(
    elem: &Value,
    has_claude_users: bool,
) -> Result<&'static str, CoreError> {
    let obj = elem.as_object().ok_or(CoreError::UnsupportedFormat(
        "conversation must be json object",
    ))?;

    if obj.get("chat_messages").and_then(Value::as_array).is_some()
        && (obj.get("uuid").and_then(Value::as_str).is_some() || has_claude_users)
    {
        return Ok("claude");
    }

    if let Some(mapping) = obj.get("mapping").and_then(Value::as_object) {
        let mut saw_deepseek_fragments = false;
        let mut saw_chatgpt_author_content = false;
        for node in mapping.values() {
            if let Some(msg) = node.get("message").and_then(Value::as_object) {
                if msg.get("fragments").and_then(Value::as_array).is_some() {
                    saw_deepseek_fragments = true;
                }
                if msg.get("author").is_some() && msg.get("content").is_some() {
                    saw_chatgpt_author_content = true;
                }
            }
        }
        if saw_deepseek_fragments && !saw_chatgpt_author_content {
            return Ok("deepseek");
        }
        if obj.get("inserted_at").is_some() && !saw_chatgpt_author_content {
            return Ok("deepseek");
        }
        if saw_chatgpt_author_content
            || obj.get("current_node").is_some()
            || obj.get("conversation_id").is_some()
            || obj.get("create_time").is_some()
        {
            return Ok("chatgpt");
        }
    }

    if let Some(msgs) = obj.get("messages").and_then(Value::as_array) {
        if msgs
            .iter()
            .any(|m| m.get("fragments").and_then(Value::as_array).is_some())
        {
            return Ok("deepseek");
        }
    }

    Err(CoreError::UnsupportedFormat(
        "unrecognized conversation export schema",
    ))
}
