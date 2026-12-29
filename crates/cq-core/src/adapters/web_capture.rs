//! Pure translator for `chatquarry-web-capture-v1` payloads produced by the ChatQuarry
//! Chrome/Edge Manifest V3 browser extension (Native Messaging primary channel & user-exported
//! fallback `.json` file).
//!
//! Security & honesty boundaries:
//! - Pure read-only parser: NEVER touches SQLite, filesystem, cookies, or network.
//! - Rejects payloads exceeding `MAX_EVENT_BYTES` (8 MiB) or `limits.max_json_depth` (128).
//! - Enforces strict allowlisted HTTPS platform origins and canonical conversation URL routes,
//!   stripping query strings & fragments before recording `source_url`.
//! - Rejects empty titles, generic site titles, empty message lists, zero visible text, or
//!   unrecognized message roles (fail-closed against DOM drift).
//! - Marks records `completeness = Partial` and `ExperimentalDisclosure::synthetic_only(false)`
//!   so browser DOM captures never masquerade as verified official full exports.

use std::collections::HashSet;
use std::io::Read;

use cq_protocol::MAX_EVENT_BYTES;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::adapters::{
    check_block_size, read_bounded_json_value, strip_oversized_base64, BudgetedReader,
    CanonicalBlock, CanonicalConversation, CanonicalMessage, CanonicalTime, SourceBudget,
    SourceHeader,
};
use crate::domain::{
    BlockAvailability, BlockVisibility, Completeness, ConversationKind, CoreError,
    ExperimentalDisclosure, IdentityQuality, IngestLimits, TimePrecision, TimeQuality,
};

pub const WEB_CAPTURE_SCHEMA_V1: &str = "chatquarry-web-capture-v1";
pub const SOURCE_KIND_BROWSER_CAPTURE: &str = "browser_extension_capture";
pub const ADAPTER_VERSION_SYNTHETIC: &str = "0.1.0-synthetic";

const MAX_TITLE_CHARS: usize = 512;
const MAX_MESSAGES_PER_CAPTURE: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWebCapture {
    pub event_id: String,
    pub header: SourceHeader,
    pub conversation: CanonicalConversation,
}

const ALLOWED_CLIENT_DIAGNOSTIC_CODES: &[&str] = &[
    "browser_capture_attachments_not_archived",
    "browser_dom_partial_snapshot",
    "browser_dom_possibly_virtualized",
    "experimental_synthetic_dom_adapter",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWebCapture {
    schema_version: String,
    event_id: String,
    platform: String,
    #[serde(default)]
    adapter_id: Option<String>,
    #[serde(default)]
    adapter_version: Option<String>,
    #[serde(default)]
    evidence: Option<String>,
    captured_at_ms: i64,
    page_url: String,
    conversation: RawCapturedConversation,
    #[serde(default)]
    diagnostics: RawDiagnostics,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCapturedConversation {
    #[serde(default)]
    native_id: Option<String>,
    title: String,
    #[serde(default)]
    completeness: Option<String>,
    #[serde(default)]
    dom_signature_version: Option<String>,
    messages: Vec<RawCapturedMessage>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCapturedMessage {
    #[serde(default)]
    native_id: Option<String>,
    #[serde(default)]
    position: Option<i64>,
    role: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    created_at_ms: Option<i64>,
    blocks: Vec<RawCapturedBlock>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCapturedBlock {
    kind: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    visibility: Option<String>,
    #[serde(default)]
    availability: Option<String>,
    #[serde(default)]
    mime_type: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDiagnostics {
    #[serde(default)]
    warning_codes: Vec<String>,
    #[serde(default)]
    skipped_attachment_count: usize,
}

fn is_valid_id_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= 128
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Validates `page_url` against strict HTTPS allowlisted conversation routes for `platform`.
/// Returns `(canonical_url_without_query_or_fragment, extracted_native_conv_id)`.
pub fn validate_and_extract_platform_url(
    platform: &str,
    raw_url: &str,
) -> Result<(String, String), CoreError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return Err(CoreError::MalformedInput("invalid page_url in web capture"));
    }

    let rest = trimmed
        .strip_prefix("https://")
        .ok_or(CoreError::MalformedInput(
            "web capture page_url must use https",
        ))?;

    // Strip query string and fragment so secrets/tracking tokens are never stored.
    let without_frag = rest.split('#').next().unwrap_or(rest);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);

    let (authority, path) = match without_query.find('/') {
        Some(idx) => (&without_query[..idx], &without_query[idx..]),
        None => (without_query, "/"),
    };

    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return Err(CoreError::MalformedInput(
            "web capture page_url authority is invalid or contains credentials/port",
        ));
    }

    let host = authority.to_ascii_lowercase();
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    if segments.iter().any(|&s| s == "." || s == "..") {
        return Err(CoreError::MalformedInput(
            "web capture page_url contains unsafe path segments",
        ));
    }

    // Explicitly block share/login/auth routes on all platforms.
    if matches!(
        segments.first().copied(),
        Some("share" | "auth" | "login" | "settings" | "gpts")
    ) {
        return Err(CoreError::MalformedInput(
            "web capture refuses share, auth, or non-conversation pages",
        ));
    }

    let conv_id = match platform {
        "chatgpt" => {
            // ChatGPT MVP strictly enforces single-domain `https://chatgpt.com` (EXT-B10).
            if host != "chatgpt.com" {
                return Err(CoreError::OwnershipViolation(
                    "chatgpt web capture url host mismatch (only chatgpt.com allowed)",
                ));
            }
            match segments.as_slice() {
                ["c", id] if is_valid_id_segment(id) => (*id).to_string(),
                ["g", gizmo, "c", id] if is_valid_id_segment(gizmo) && is_valid_id_segment(id) => {
                    (*id).to_string()
                }
                _ => {
                    return Err(CoreError::MalformedInput(
                        "chatgpt web capture url missing canonical /c/<id> conversation route",
                    ));
                }
            }
        }
        _ => {
            return Err(CoreError::UnsupportedFormat(
                "unsupported web capture platform (ChatGPT MVP only)",
            ));
        }
    };

    let clean_url = format!("https://{host}{path}");
    Ok((clean_url, conv_id))
}

fn is_generic_placeholder_title(platform: &str, title: &str) -> bool {
    let low = title.trim().to_ascii_lowercase();
    if low.is_empty() {
        return true;
    }
    matches!(
        (platform, low.as_str()),
        ("chatgpt", "chatgpt" | "openai")
            | ("deepseek", "deepseek" | "deepseek chat")
            | ("claude", "claude" | "claude.ai")
    )
}

/// Parses and strictly validates a bounded `chatquarry-web-capture-v1` JSON payload.
pub fn parse_web_capture_bytes(
    raw: &[u8],
    limits: &IngestLimits,
    is_demo: bool,
) -> Result<ParsedWebCapture, CoreError> {
    let max_bytes = (MAX_EVENT_BYTES as u64).min(limits.max_conversation_bytes);
    if (raw.len() as u64) > max_bytes {
        return Err(CoreError::SecurityLimitExceeded(
            "web capture payload exceeds 8 MiB limit",
        ));
    }
    if raw.is_empty() {
        return Err(CoreError::MalformedInput("empty web capture payload"));
    }

    let mut budget = SourceBudget::new(*limits);
    let budgeted = BudgetedReader::new(raw, 0, false, &mut budget);
    let val: Value = read_bounded_json_value(budgeted, max_bytes, limits.max_json_depth)?;
    parse_web_capture_value(val, limits, is_demo)
}

/// Streams a standalone `chatquarry-web-capture-v1` JSON file (user-exported fallback file).
pub fn stream_json_reader<R: Read, F>(
    reader: R,
    limits: &IngestLimits,
    is_demo: bool,
    explicit_platform: Option<&str>,
    on_conversation: &mut F,
) -> Result<SourceHeader, CoreError>
where
    F: FnMut(usize, CanonicalConversation) -> Result<(), CoreError>,
{
    let max_bytes = (MAX_EVENT_BYTES as u64).min(limits.max_conversation_bytes);
    let mut budget = SourceBudget::new(*limits);
    let budgeted = BudgetedReader::new(reader, 0, false, &mut budget);
    let val = read_bounded_json_value(budgeted, max_bytes, limits.max_json_depth)?;
    let parsed = parse_web_capture_value(val, limits, is_demo)?;
    if let Some(exp) = explicit_platform.map(str::trim).filter(|s| !s.is_empty()) {
        if !exp.eq_ignore_ascii_case(&parsed.header.platform) {
            return Err(CoreError::UnsupportedFormat(
                "web capture file platform does not match selected platform",
            ));
        }
    }
    on_conversation(0, parsed.conversation)?;
    Ok(parsed.header)
}

pub(crate) fn parse_web_capture_value(
    val: Value,
    limits: &IngestLimits,
    is_demo: bool,
) -> Result<ParsedWebCapture, CoreError> {
    let schema_ver = val
        .as_object()
        .and_then(|o| o.get("schema_version"))
        .and_then(Value::as_str)
        .map(str::trim);
    if schema_ver != Some(WEB_CAPTURE_SCHEMA_V1) {
        return Err(CoreError::UnsupportedFormat(
            "unsupported web capture schema_version",
        ));
    }

    let raw: RawWebCapture = serde_json::from_value(val)
        .map_err(|_| CoreError::MalformedInput("invalid chatquarry-web-capture-v1 structure"))?;
    if raw.schema_version.trim() != WEB_CAPTURE_SCHEMA_V1 {
        return Err(CoreError::UnsupportedFormat(
            "unsupported web capture schema_version",
        ));
    }

    if let Some(ev) = raw.evidence.as_deref() {
        if ev.trim() != "synthetic_only" {
            return Err(CoreError::MalformedInput(
                "web capture evidence field must be synthetic_only",
            ));
        }
    }

    let event_uuid = Uuid::parse_str(raw.event_id.trim())
        .map_err(|_| CoreError::MalformedInput("web capture event_id must be a valid UUID"))?;
    let event_id = event_uuid.to_string();

    let platform = raw.platform.trim().to_ascii_lowercase();
    if platform != "chatgpt" {
        return Err(CoreError::UnsupportedFormat(
            "unsupported web capture platform (ChatGPT MVP only)",
        ));
    }

    if raw.captured_at_ms <= 0 {
        return Err(CoreError::MalformedInput(
            "web capture captured_at_ms must be positive",
        ));
    }

    let (clean_url, url_conv_id) = validate_and_extract_platform_url(&platform, &raw.page_url)?;

    let native_id = match raw
        .conversation
        .native_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(provided) => {
            if !is_valid_id_segment(provided) || provided != url_conv_id {
                return Err(CoreError::MalformedInput(
                    "web capture conversation native_id mismatches canonical page_url",
                ));
            }
            provided.to_string()
        }
        None => url_conv_id,
    };

    let title = raw.conversation.title.trim().to_string();
    if is_generic_placeholder_title(&platform, &title) {
        return Err(CoreError::MalformedInput(
            "web capture missing non-empty conversation title",
        ));
    }
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(CoreError::SecurityLimitExceeded(
            "web capture title exceeds length limit",
        ));
    }

    if raw.conversation.messages.is_empty() {
        return Err(CoreError::MalformedInput(
            "web capture contains zero messages",
        ));
    }
    if raw.conversation.messages.len() > MAX_MESSAGES_PER_CAPTURE {
        return Err(CoreError::SecurityLimitExceeded(
            "web capture message count exceeds limit",
        ));
    }

    // Browser DOM capture accepts only `partial` or `unknown` (fail-closed on unknown values, EXT-N09).
    let completeness = match raw.conversation.completeness.as_deref().map(str::trim) {
        None | Some("partial") => Completeness::Partial,
        Some("unknown") => Completeness::Unknown,
        Some(_) => {
            return Err(CoreError::MalformedInput(
                "web capture completeness must be partial or unknown",
            ));
        }
    };

    let captured_time = CanonicalTime {
        utc_ms: Some(raw.captured_at_ms),
        precision: TimePrecision::Ms,
        source_date: None,
        quality: TimeQuality::Approximate,
    };

    // Strict allowlist for client-supplied diagnostic warnings so untrusted client input
    // can NEVER inject internal control codes like `skipped_deleted_conversation` (EXT-B04).
    let mut conv_warnings = Vec::new();
    for code in raw.diagnostics.warning_codes.into_iter().take(16) {
        let c = code.trim();
        if ALLOWED_CLIENT_DIAGNOSTIC_CODES.contains(&c)
            && !conv_warnings.iter().any(|existing| existing == c)
        {
            conv_warnings.push(c.to_string());
        }
    }
    if raw.diagnostics.skipped_attachment_count > 0
        && !conv_warnings
            .iter()
            .any(|w| w == "browser_capture_attachments_not_archived")
    {
        conv_warnings.push("browser_capture_attachments_not_archived".to_string());
    }

    let mut seen_msg_native_ids: HashSet<String> = HashSet::new();
    let mut messages = Vec::with_capacity(raw.conversation.messages.len());
    let mut prev_local_key: Option<String> = None;
    let mut any_visible_non_empty_text = false;

    for (idx, rmsg) in raw.conversation.messages.into_iter().enumerate() {
        let role = rmsg.role.trim().to_ascii_lowercase();
        // ChatGPT DOM capture accepts only verified user/assistant roles (refuses DOM-injected system, EXT-B02).
        if !matches!(role.as_str(), "user" | "assistant") {
            return Err(CoreError::MalformedInput(
                "web capture contains unrecognized or untrusted message role",
            ));
        }

        let msg_native_id = match rmsg
            .native_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(nid) => {
                if nid.len() > 256 || nid.bytes().any(|b| b < 0x20 || b == 0x7f) {
                    return Err(CoreError::MalformedInput(
                        "web capture message native_id is invalid",
                    ));
                }
                if !seen_msg_native_ids.insert(nid.to_string()) {
                    return Err(CoreError::MalformedInput(
                        "web capture contains duplicate message native_id",
                    ));
                }
                Some(nid.to_string())
            }
            None => None,
        };

        if rmsg.blocks.is_empty() {
            return Err(CoreError::MalformedInput(
                "web capture message has zero content blocks",
            ));
        }

        let mut blocks = Vec::with_capacity(rmsg.blocks.len());
        let mut msg_warnings = Vec::new();

        for rblk in rmsg.blocks {
            let kind = rblk.kind.trim().to_ascii_lowercase();
            if !matches!(
                kind.as_str(),
                "markdown" | "text" | "code" | "thinking" | "artifact" | "attachment_ref"
            ) {
                return Err(CoreError::MalformedInput(
                    "web capture contains unsupported content block kind",
                ));
            }

            let visibility = match rblk.visibility.as_deref().map(str::trim) {
                Some("collapsed") => BlockVisibility::Collapsed,
                Some("restricted") => BlockVisibility::Restricted,
                Some("normal") => BlockVisibility::Normal,
                None if kind == "thinking" => BlockVisibility::Collapsed,
                None => BlockVisibility::Normal,
                Some(_) => {
                    return Err(CoreError::MalformedInput(
                        "web capture contains invalid block visibility",
                    ));
                }
            };

            let mut availability = match rblk.availability.as_deref().map(str::trim) {
                None | Some("full") => BlockAvailability::Full,
                Some("partial") => BlockAvailability::Partial,
                Some("missing") => BlockAvailability::Missing,
                Some("reference") => BlockAvailability::Reference,
                Some(_) => {
                    return Err(CoreError::MalformedInput(
                        "web capture contains invalid block availability",
                    ));
                }
            };

            let mut body = rblk.body;
            let mut extra_missing_blocks: Vec<CanonicalBlock> = Vec::new();
            if let Some(ref text) = body {
                check_block_size(text, limits)?;
                let (stripped, omitted_blocks) =
                    strip_oversized_base64(text, limits.max_inline_base64_bytes, &mut msg_warnings);
                if !omitted_blocks.is_empty() {
                    body = if stripped.is_empty() {
                        None
                    } else {
                        Some(stripped)
                    };
                    if body.is_none() {
                        availability = BlockAvailability::Missing;
                    }
                    extra_missing_blocks = omitted_blocks;
                }
            }

            let searchable = visibility == BlockVisibility::Normal
                && kind != "thinking"
                && kind != "attachment_ref"
                && body.as_deref().is_some_and(|s| !s.trim().is_empty());

            if searchable {
                any_visible_non_empty_text = true;
            }

            let language = rblk
                .language
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 64)
                .map(String::from);

            let mime_type = rblk
                .mime_type
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 128)
                .map(String::from);

            let meta_json = match raw.conversation.dom_signature_version.as_deref() {
                Some(sig) if !sig.trim().is_empty() && sig.len() <= 64 => {
                    serde_json::json!({ "dom_signature_version": sig.trim() }).to_string()
                }
                _ => "{}".to_string(),
            };

            blocks.push(CanonicalBlock {
                kind,
                body,
                language,
                mime_type,
                source_type: Some("browser_dom".to_string()),
                visibility,
                searchable,
                availability,
                metadata_json: meta_json,
            });
            blocks.extend(extra_missing_blocks);
        }

        let msg_has_content = blocks.iter().any(|b| {
            b.kind == "attachment_ref" || b.body.as_deref().is_some_and(|s| !s.trim().is_empty())
        });
        if !msg_has_content {
            return Err(CoreError::MalformedInput(
                "web capture message has no visible text or attachment reference",
            ));
        }

        let created = match rmsg.created_at_ms {
            Some(ms) if ms > 0 => CanonicalTime {
                utc_ms: Some(ms),
                precision: TimePrecision::Ms,
                source_date: None,
                quality: TimeQuality::Approximate,
            },
            _ => CanonicalTime::unknown(),
        };

        let local_key = format!("cap:{idx}");
        let position = match rmsg.position {
            Some(p) if p < 0 => {
                return Err(CoreError::MalformedInput(
                    "web capture message position must be non-negative",
                ));
            }
            Some(p) => p,
            None => idx as i64,
        };
        let model = rmsg
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .map(String::from);

        messages.push(CanonicalMessage {
            native_id: msg_native_id,
            local_key: local_key.clone(),
            parent_key: prev_local_key.clone(),
            position,
            role,
            structural: false,
            model,
            created,
            updated: captured_time.clone(),
            status: "finished".to_string(),
            blocks,
            warnings: msg_warnings,
        });
        prev_local_key = Some(local_key);
    }

    if !any_visible_non_empty_text {
        return Err(CoreError::MalformedInput(
            "web capture contains no non-empty visible message text",
        ));
    }

    let adapter_id = raw
        .adapter_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64)
        .map(String::from)
        .unwrap_or_else(|| format!("browser_ext_{platform}"));

    let adapter_version = raw
        .adapter_version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64)
        .map(String::from)
        .unwrap_or_else(|| ADAPTER_VERSION_SYNTHETIC.to_string());

    let header = SourceHeader {
        platform: platform.clone(),
        adapter_id,
        adapter_version,
        source_kind: SOURCE_KIND_BROWSER_CAPTURE.to_string(),
        disclosure: Some(ExperimentalDisclosure::synthetic_only(is_demo)),
        strong_account_id: None,
        warnings: conv_warnings.clone(),
    };

    let conversation = CanonicalConversation {
        native_id: Some(native_id),
        kind: ConversationKind::Thread,
        title,
        source_url: Some(clean_url),
        created: CanonicalTime::unknown(),
        updated: captured_time,
        completeness,
        active_node_key: prev_local_key,
        messages,
        warnings: conv_warnings,
        source_refs: vec![(
            format!("{platform}:browser_capture"),
            event_id.clone(),
            IdentityQuality::Derived,
        )],
    };

    Ok(ParsedWebCapture {
        event_id,
        header,
        conversation,
    })
}
