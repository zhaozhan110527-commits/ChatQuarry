//! Real usable manual paste (3 modes) and TXT/Markdown file adapters.
//!
//! Preserves user-supplied content verbatim without fabricating message roles,
//! threads, or completeness (CONFIRM_V01 §2 / FRAMEWORK_V2 Appendix A).

use std::fs::File;
use std::io::Read;
use std::path::Path;

use crate::adapters::{
    check_block_size, sanitize_source_url, strip_oversized_base64, CanonicalBlock,
    CanonicalConversation, CanonicalMessage, CanonicalTime, ParsedSource,
};
use crate::domain::{
    BlockAvailability, BlockVisibility, Completeness, ConversationKind, CoreError, IngestLimits,
    ManualPasteMode, ManualPasteRequest,
};

pub const ADAPTER_ID: &str = "manual_local";
pub const ADAPTER_VERSION: &str = "0.1.0";

/// Parses a user-submitted manual paste (Fragment / Q&A / Document).
pub fn parse_manual_paste(
    req: &ManualPasteRequest,
    limits: &IngestLimits,
) -> Result<ParsedSource, CoreError> {
    let platform = req.platform.trim();
    if platform.is_empty() {
        return Err(CoreError::InvalidInput("platform must not be empty"));
    }

    let raw_text = req.text.trim();
    if raw_text.is_empty() {
        return Err(CoreError::InvalidInput(
            "manual paste text must not be empty",
        ));
    }
    check_block_size(raw_text, limits)?;

    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| derive_title_from_text(raw_text, "未命名手动归档"));

    let source_url = sanitize_source_url(req.source_url.as_deref());
    let mut conv_warnings = Vec::new();

    match req.mode {
        ManualPasteMode::Fragment => {
            let (body, extra_blocks) = strip_oversized_base64(
                raw_text,
                limits.max_inline_base64_bytes,
                &mut conv_warnings,
            );
            let mut blocks = vec![CanonicalBlock {
                kind: "text".to_string(),
                body: Some(body),
                language: None,
                mime_type: Some("text/plain".to_string()),
                source_type: Some("manual_fragment".to_string()),
                visibility: BlockVisibility::Normal,
                searchable: true,
                availability: BlockAvailability::Full,
                metadata_json: "{}".to_string(),
            }];
            blocks.extend(extra_blocks);

            let msg = CanonicalMessage {
                native_id: None,
                local_key: "frag-0".to_string(),
                parent_key: None,
                position: 0,
                role: "unknown".to_string(),
                structural: false,
                model: None,
                created: CanonicalTime::unknown(),
                updated: CanonicalTime::unknown(),
                status: "partial".to_string(),
                blocks,
                warnings: Vec::new(),
            };

            Ok(ParsedSource {
                platform: platform.to_string(),
                adapter_id: ADAPTER_ID.to_string(),
                adapter_version: ADAPTER_VERSION.to_string(),
                source_kind: "manual_fragment".to_string(),
                disclosure: None,
                strong_account_id: None,
                conversations: vec![CanonicalConversation {
                    native_id: None,
                    kind: ConversationKind::Fragment,
                    title,
                    source_url,
                    created: CanonicalTime::unknown(),
                    updated: CanonicalTime::unknown(),
                    completeness: Completeness::Partial,
                    active_node_key: Some("frag-0".to_string()),
                    messages: vec![msg],
                    warnings: conv_warnings,
                    source_refs: Vec::new(),
                }],
                warnings: Vec::new(),
            })
        }
        ManualPasteMode::Qa => {
            let answer_raw = req
                .answer_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or(CoreError::InvalidInput(
                    "answer_text is required for manual_qa mode",
                ))?;
            check_block_size(answer_raw, limits)?;

            let (q_body, q_extra) = strip_oversized_base64(
                raw_text,
                limits.max_inline_base64_bytes,
                &mut conv_warnings,
            );
            let (a_body, a_extra) = strip_oversized_base64(
                answer_raw,
                limits.max_inline_base64_bytes,
                &mut conv_warnings,
            );

            let mut q_blocks = vec![CanonicalBlock {
                kind: "text".to_string(),
                body: Some(q_body),
                language: None,
                mime_type: Some("text/plain".to_string()),
                source_type: Some("manual_qa_question".to_string()),
                visibility: BlockVisibility::Normal,
                searchable: true,
                availability: BlockAvailability::Full,
                metadata_json: "{}".to_string(),
            }];
            q_blocks.extend(q_extra);

            let mut a_blocks = vec![CanonicalBlock {
                kind: "text".to_string(),
                body: Some(a_body),
                language: None,
                mime_type: Some("text/markdown".to_string()),
                source_type: Some("manual_qa_answer".to_string()),
                visibility: BlockVisibility::Normal,
                searchable: true,
                availability: BlockAvailability::Full,
                metadata_json: "{}".to_string(),
            }];
            a_blocks.extend(a_extra);

            let q_msg = CanonicalMessage {
                native_id: None,
                local_key: "qa-user".to_string(),
                parent_key: None,
                position: 0,
                role: "user".to_string(),
                structural: false,
                model: None,
                created: CanonicalTime::unknown(),
                updated: CanonicalTime::unknown(),
                status: "complete".to_string(),
                blocks: q_blocks,
                warnings: Vec::new(),
            };
            let a_msg = CanonicalMessage {
                native_id: None,
                local_key: "qa-assistant".to_string(),
                parent_key: Some("qa-user".to_string()),
                position: 0,
                role: "assistant".to_string(),
                structural: false,
                model: None,
                created: CanonicalTime::unknown(),
                updated: CanonicalTime::unknown(),
                status: "complete".to_string(),
                blocks: a_blocks,
                warnings: Vec::new(),
            };

            Ok(ParsedSource {
                platform: platform.to_string(),
                adapter_id: ADAPTER_ID.to_string(),
                adapter_version: ADAPTER_VERSION.to_string(),
                source_kind: "manual_qa".to_string(),
                disclosure: None,
                strong_account_id: None,
                conversations: vec![CanonicalConversation {
                    native_id: None,
                    kind: ConversationKind::Thread,
                    title,
                    source_url,
                    created: CanonicalTime::unknown(),
                    updated: CanonicalTime::unknown(),
                    completeness: Completeness::Partial,
                    active_node_key: Some("qa-assistant".to_string()),
                    messages: vec![q_msg, a_msg],
                    warnings: conv_warnings,
                    source_refs: Vec::new(),
                }],
                warnings: Vec::new(),
            })
        }
        ManualPasteMode::Document => {
            let (body, extra_blocks) = strip_oversized_base64(
                raw_text,
                limits.max_inline_base64_bytes,
                &mut conv_warnings,
            );
            let mut blocks = vec![CanonicalBlock {
                kind: "text".to_string(),
                body: Some(body),
                language: None,
                mime_type: Some("text/markdown".to_string()),
                source_type: Some("manual_document".to_string()),
                visibility: BlockVisibility::Normal,
                searchable: true,
                availability: BlockAvailability::Full,
                metadata_json: "{}".to_string(),
            }];
            blocks.extend(extra_blocks);

            let msg = CanonicalMessage {
                native_id: None,
                local_key: "doc-0".to_string(),
                parent_key: None,
                position: 0,
                role: "unknown".to_string(),
                structural: false,
                model: None,
                created: CanonicalTime::unknown(),
                updated: CanonicalTime::unknown(),
                status: "unknown".to_string(),
                blocks,
                warnings: Vec::new(),
            };

            Ok(ParsedSource {
                platform: platform.to_string(),
                adapter_id: ADAPTER_ID.to_string(),
                adapter_version: ADAPTER_VERSION.to_string(),
                source_kind: "manual_document".to_string(),
                disclosure: None,
                strong_account_id: None,
                conversations: vec![CanonicalConversation {
                    native_id: None,
                    kind: ConversationKind::Document,
                    title,
                    source_url,
                    created: CanonicalTime::unknown(),
                    updated: CanonicalTime::unknown(),
                    completeness: Completeness::Unknown,
                    active_node_key: Some("doc-0".to_string()),
                    messages: vec![msg],
                    warnings: conv_warnings,
                    source_refs: Vec::new(),
                }],
                warnings: Vec::new(),
            })
        }
    }
}

/// Parses a local UTF-8 `.txt` or `.md` file as a single document without guessing roles.
pub fn parse_text_or_markdown_file(
    path: &Path,
    platform: &str,
    title_override: Option<&str>,
    limits: &IngestLimits,
    is_demo: bool,
) -> Result<ParsedSource, CoreError> {
    let max_bytes = text_file_max_bytes(limits);

    let mut file = File::open(path).map_err(|e| CoreError::from_io(&e, "open_text_file"))?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| CoreError::from_io(&e, "read_text_file"))?;
        if n == 0 {
            break;
        }
        if raw.len().saturating_add(n) > max_bytes {
            return Err(CoreError::SecurityLimitExceeded(
                "text file exceeds single block byte limit",
            ));
        }
        raw.extend_from_slice(&buf[..n]);
    }

    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("document.txt");
    parse_text_or_markdown_bytes(file_name, &raw, platform, title_override, limits, is_demo)
}

/// Computes the enforced byte limit for standalone `.txt` / `.md` file imports.
pub fn text_file_max_bytes(limits: &IngestLimits) -> usize {
    limits
        .max_block_bytes
        .min(usize::try_from(limits.max_conversation_bytes).unwrap_or(usize::MAX))
        .min(usize::try_from(limits.max_total_uncompressed_bytes).unwrap_or(usize::MAX))
}

/// Parses bounded UTF-8 `.txt` or `.md` bytes identically for path-based and picker-based imports (B3-05).
pub fn parse_text_or_markdown_bytes(
    file_name: &str,
    raw: &[u8],
    platform: &str,
    title_override: Option<&str>,
    limits: &IngestLimits,
    _is_demo: bool,
) -> Result<ParsedSource, CoreError> {
    let max_bytes = text_file_max_bytes(limits);
    if raw.len() > max_bytes {
        return Err(CoreError::SecurityLimitExceeded(
            "text file exceeds single block byte limit",
        ));
    }

    let text_raw =
        std::str::from_utf8(raw).map_err(|_| CoreError::MalformedInput("invalid utf-8 file"))?;
    let text = text_raw.strip_prefix('\u{FEFF}').unwrap_or(text_raw);
    if text.trim().is_empty() {
        return Err(CoreError::MalformedInput("empty text document"));
    }

    let path_hint = Path::new(file_name);
    let ext = path_hint
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let (source_kind, mime_type) = if ext == "md" || ext == "markdown" {
        ("markdown_file", "text/markdown")
    } else {
        ("text_file", "text/plain")
    };

    let stem_title = path_hint
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let title = title_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or(stem_title)
        .unwrap_or_else(|| derive_title_from_text(text, "未命名文档"));

    let mut conv_warnings = Vec::new();
    let (body, extra_blocks) =
        strip_oversized_base64(text, limits.max_inline_base64_bytes, &mut conv_warnings);

    let mut blocks = vec![CanonicalBlock {
        kind: "text".to_string(),
        body: Some(body),
        language: None,
        mime_type: Some(mime_type.to_string()),
        source_type: Some(source_kind.to_string()),
        visibility: BlockVisibility::Normal,
        searchable: true,
        availability: BlockAvailability::Full,
        metadata_json: "{}".to_string(),
    }];
    blocks.extend(extra_blocks);

    let msg = CanonicalMessage {
        native_id: None,
        local_key: "file-doc-0".to_string(),
        parent_key: None,
        position: 0,
        role: "unknown".to_string(),
        structural: false,
        model: None,
        created: CanonicalTime::unknown(),
        updated: CanonicalTime::unknown(),
        status: "unknown".to_string(),
        blocks,
        warnings: Vec::new(),
    };

    Ok(ParsedSource {
        platform: platform.to_string(),
        adapter_id: ADAPTER_ID.to_string(),
        adapter_version: ADAPTER_VERSION.to_string(),
        source_kind: source_kind.to_string(),
        disclosure: None,
        strong_account_id: None,
        conversations: vec![CanonicalConversation {
            native_id: None,
            kind: ConversationKind::Document,
            title,
            source_url: None,
            created: CanonicalTime::unknown(),
            updated: CanonicalTime::unknown(),
            completeness: Completeness::Unknown,
            active_node_key: Some("file-doc-0".to_string()),
            messages: vec![msg],
            warnings: conv_warnings,
            source_refs: Vec::new(),
        }],
        warnings: Vec::new(),
    })
}

fn derive_title_from_text(text: &str, fallback: &str) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.trim_start_matches('#').trim())
        .unwrap_or("");
    if first_line.is_empty() {
        return fallback.to_string();
    }
    first_line.chars().take(60).collect()
}
