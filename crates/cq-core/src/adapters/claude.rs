//! Experimental Claude official-export ZIP/JSON adapter (synthetic-fixture verified only).

use std::collections::HashSet;
use std::io::{Read, Seek};

use serde_json::Value;
use zip::ZipArchive;

use crate::adapters::{
    check_block_size, extract_single_user_identity, is_explicitly_hidden_message,
    parse_timestamp_value, read_bounded_json_value, strip_oversized_base64, BudgetedReader,
    CanonicalBlock, CanonicalConversation, CanonicalMessage, CanonicalTime, JsonArrayStream,
    SourceBudget, SourceHeader, ValidatedZipLayout,
};
use crate::domain::{
    BlockAvailability, BlockVisibility, Completeness, ConversationKind, CoreError,
    ExperimentalDisclosure, IdentityQuality, IngestLimits,
};

pub const PLATFORM_ID: &str = "claude";
pub const ADAPTER_ID: &str = "claude_export";
pub const ADAPTER_VERSION: &str = "0.1.0-synthetic";

const MAX_USERS_JSON_BYTES: u64 = 1024 * 1024;

/// Streams conversations from a validated single-root Claude export ZIP (B2-01, B2-06).
///
/// Non-conversation account files such as `projects.json` or recordings are ignored.
pub fn stream_zip<R: Read + Seek, F>(
    archive: &mut ZipArchive<R>,
    layout: &ValidatedZipLayout<'_>,
    limits: &IngestLimits,
    is_demo: bool,
    on_conversation: &mut F,
) -> Result<SourceHeader, CoreError>
where
    F: FnMut(usize, CanonicalConversation) -> Result<(), CoreError>,
{
    let mut budget = SourceBudget::new(*limits);

    // Optional strict single-user opaque UUID extraction from users.json/user.json (NEVER email/full_name).
    let mut strong_account_id = None;
    if let Some(users_entry) = layout.identity_entry {
        budget.record_entry_compressed(users_entry.compressed_size)?;
        let zf = archive
            .by_index(users_entry.index)
            .map_err(|_| CoreError::MalformedInput("cannot open claude users.json"))?;
        let reader = BudgetedReader::new(zf, users_entry.compressed_size, true, &mut budget);
        let val = read_bounded_json_value(reader, MAX_USERS_JSON_BYTES, limits.max_json_depth)?;
        strong_account_id = extract_single_user_identity(&val, &["uuid", "id"])?;
    }

    let mut top_warnings = Vec::new();
    let mut conv_ordinal = 0usize;

    for entry in &layout.conv_entries {
        budget.record_entry_compressed(entry.compressed_size)?;
        let zf = archive
            .by_index(entry.index)
            .map_err(|_| CoreError::MalformedInput("cannot open claude conversations entry"))?;
        let reader = BudgetedReader::new(zf, entry.compressed_size, true, &mut budget);
        stream_json_array(reader, limits, &mut conv_ordinal, on_conversation)?;
    }

    if conv_ordinal == 0 {
        top_warnings.push("empty_conversations_array".to_string());
    }

    Ok(SourceHeader {
        platform: PLATFORM_ID.to_string(),
        adapter_id: ADAPTER_ID.to_string(),
        adapter_version: ADAPTER_VERSION.to_string(),
        source_kind: "official_export_zip".to_string(),
        disclosure: Some(ExperimentalDisclosure::synthetic_only(is_demo)),
        strong_account_id,
        warnings: top_warnings,
    })
}

/// Streams a standalone Claude `conversations.json` array without holding all bodies in RAM.
pub fn stream_json_reader<R: Read, F>(
    reader: R,
    limits: &IngestLimits,
    is_demo: bool,
    on_conversation: &mut F,
) -> Result<SourceHeader, CoreError>
where
    F: FnMut(usize, CanonicalConversation) -> Result<(), CoreError>,
{
    let mut budget = SourceBudget::new(*limits);
    let budgeted = BudgetedReader::new(reader, 0, false, &mut budget);
    let mut top_warnings = Vec::new();
    let mut conv_ordinal = 0usize;
    stream_json_array(budgeted, limits, &mut conv_ordinal, on_conversation)?;
    if conv_ordinal == 0 {
        top_warnings.push("empty_conversations_array".to_string());
    }

    Ok(SourceHeader {
        platform: PLATFORM_ID.to_string(),
        adapter_id: ADAPTER_ID.to_string(),
        adapter_version: ADAPTER_VERSION.to_string(),
        source_kind: "official_export_json".to_string(),
        disclosure: Some(ExperimentalDisclosure::synthetic_only(is_demo)),
        strong_account_id: None,
        warnings: top_warnings,
    })
}

fn stream_json_array<R: Read, F>(
    reader: BudgetedReader<'_, R>,
    limits: &IngestLimits,
    conv_ordinal: &mut usize,
    on_conversation: &mut F,
) -> Result<(), CoreError>
where
    F: FnMut(usize, CanonicalConversation) -> Result<(), CoreError>,
{
    let mut stream =
        JsonArrayStream::new(reader, limits.max_json_depth, limits.max_conversation_bytes);
    while let Some(elem_bytes) = stream.next_element()? {
        let val: Value = serde_json::from_slice(&elem_bytes)
            .map_err(|_| CoreError::MalformedInput("invalid claude conversation json"))?;
        let conv = parse_conversation(&val, limits)?;
        let ord = *conv_ordinal;
        *conv_ordinal += 1;
        on_conversation(ord, conv)?;
    }
    Ok(())
}

fn parse_conversation(
    val: &Value,
    limits: &IngestLimits,
) -> Result<CanonicalConversation, CoreError> {
    let obj = val.as_object().ok_or(CoreError::MalformedInput(
        "claude conversation must be object",
    ))?;

    let chat_messages =
        obj.get("chat_messages")
            .and_then(Value::as_array)
            .ok_or(CoreError::UnsupportedFormat(
                "claude conversation missing chat_messages array",
            ))?;

    let native_id = obj
        .get("uuid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let title = obj
        .get("name")
        .or_else(|| obj.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("未命名 Claude 对话")
        .to_string();

    let created = parse_timestamp_value(obj.get("created_at"));
    let updated = parse_timestamp_value(obj.get("updated_at"));

    // Detect explicit partial/windowed exports (e.g. 30d/90d Claude export window).
    let completeness = if obj
        .get("is_partial")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || obj.get("export_date_range").is_some()
    {
        Completeness::Partial
    } else {
        Completeness::Full
    };

    let mut source_refs = Vec::new();
    if let Some(proj_uuid) = obj
        .get("project_uuid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        source_refs.push((
            "claude_project".to_string(),
            proj_uuid.to_string(),
            IdentityQuality::Native,
        ));
    }

    let mut conv_warnings = Vec::new();
    let has_explicit_parents = chat_messages.iter().any(|m| {
        m.get("parent_message_uuid")
            .and_then(Value::as_str)
            .is_some()
    });

    let mut known_keys: HashSet<String> = HashSet::with_capacity(chat_messages.len());
    for (idx, item) in chat_messages.iter().enumerate() {
        let key = item
            .get("uuid")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("claude-msg-{idx}"));
        known_keys.insert(key);
    }

    let mut missing_parents = Vec::new();
    let mut messages = Vec::with_capacity(chat_messages.len());
    let mut prev_key: Option<String> = None;

    for (idx, item) in chat_messages.iter().enumerate() {
        let mobj = item
            .as_object()
            .ok_or(CoreError::MalformedInput("claude message must be object"))?;

        let msg_uuid = mobj
            .get("uuid")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let local_key = msg_uuid
            .clone()
            .unwrap_or_else(|| format!("claude-msg-{idx}"));

        let parent_key = if has_explicit_parents {
            let pk = mobj
                .get("parent_message_uuid")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if let Some(ref p) = pk {
                if !known_keys.contains(p) {
                    known_keys.insert(p.clone());
                    missing_parents.push(p.clone());
                }
            }
            pk
        } else {
            prev_key.clone()
        };

        let position = mobj
            .get("index")
            .and_then(Value::as_i64)
            .unwrap_or(idx as i64);

        // B2-02: Drop explicitly hidden payload/attachments/model before extraction; preserve topology only.
        if is_explicitly_hidden_message(mobj) {
            if !conv_warnings
                .iter()
                .any(|w| w == "visually_hidden_node_omitted")
            {
                conv_warnings.push("visually_hidden_node_omitted".to_string());
            }
            prev_key = Some(local_key.clone());
            messages.push(CanonicalMessage {
                native_id: msg_uuid,
                local_key,
                parent_key,
                position,
                role: "system".to_string(),
                structural: true,
                model: None,
                created: CanonicalTime::unknown(),
                updated: CanonicalTime::unknown(),
                status: "hidden_structural".to_string(),
                blocks: Vec::new(),
                warnings: vec!["visually_hidden_node_omitted".to_string()],
            });
            continue;
        }

        let role = match mobj
            .get("sender")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "human" | "user" => "user",
            "assistant" => "assistant",
            "system" => "system",
            _ => "unknown",
        }
        .to_string();

        let model = mobj
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let msg_created = parse_timestamp_value(mobj.get("created_at"));
        let msg_updated = parse_timestamp_value(mobj.get("updated_at"));

        let mut msg_warnings = Vec::new();
        let mut blocks = Vec::new();

        if let Some(content_arr) = mobj.get("content").and_then(Value::as_array) {
            for block_val in content_arr {
                parse_claude_content_block(
                    block_val,
                    limits,
                    &mut blocks,
                    &mut msg_warnings,
                    &mut conv_warnings,
                )?;
            }
        } else if let Some(text) = mobj.get("text").and_then(Value::as_str) {
            if !text.is_empty() {
                check_block_size(text, limits)?;
                let (cleaned, extra) = strip_oversized_base64(
                    text,
                    limits.max_inline_base64_bytes,
                    &mut conv_warnings,
                );
                blocks.push(CanonicalBlock {
                    kind: "text".to_string(),
                    body: Some(cleaned),
                    language: None,
                    mime_type: Some("text/markdown".to_string()),
                    source_type: Some("text".to_string()),
                    visibility: BlockVisibility::Normal,
                    searchable: true,
                    availability: BlockAvailability::Full,
                    metadata_json: "{}".to_string(),
                });
                blocks.extend(extra);
            }
        }

        // Preserve visible attachment & file metadata (never drop missing attachment markers).
        if let Some(attachments) = mobj.get("attachments").and_then(Value::as_array) {
            for att in attachments {
                let name = att
                    .get("file_name")
                    .or_else(|| att.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("未命名附件");
                let extracted = att
                    .get("extracted_content")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                if let Some(ext_text) = extracted {
                    check_block_size(ext_text, limits)?;
                }
                blocks.push(CanonicalBlock {
                    kind: "file_ref".to_string(),
                    body: extracted
                        .map(ToOwned::to_owned)
                        .or_else(|| Some(name.to_string())),
                    language: None,
                    mime_type: att
                        .get("file_type")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned),
                    source_type: Some("claude_attachment".to_string()),
                    visibility: BlockVisibility::Normal,
                    searchable: extracted.is_some(),
                    availability: if extracted.is_some() {
                        BlockAvailability::Partial
                    } else {
                        BlockAvailability::Missing
                    },
                    metadata_json: serde_json::json!({
                        "original_name": name,
                        "has_extracted_text": extracted.is_some()
                    })
                    .to_string(),
                });
            }
        }

        if let Some(files) = mobj.get("files").and_then(Value::as_array) {
            for f in files {
                let name = f
                    .get("file_name")
                    .or_else(|| f.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("未命名文件");
                blocks.push(CanonicalBlock {
                    kind: "file_ref".to_string(),
                    body: Some(name.to_string()),
                    language: None,
                    mime_type: None,
                    source_type: Some("claude_file".to_string()),
                    visibility: BlockVisibility::Normal,
                    searchable: false,
                    availability: BlockAvailability::Missing,
                    metadata_json: serde_json::json!({
                        "original_name": name,
                        "status": "missing_in_export"
                    })
                    .to_string(),
                });
            }
        }

        if blocks.is_empty() {
            msg_warnings.push("empty_message_content".to_string());
            blocks.push(CanonicalBlock {
                kind: "unknown".to_string(),
                body: None,
                language: None,
                mime_type: None,
                source_type: Some("empty_claude_message".to_string()),
                visibility: BlockVisibility::Normal,
                searchable: false,
                availability: BlockAvailability::Missing,
                metadata_json: "{}".to_string(),
            });
        }

        prev_key = Some(local_key.clone());
        messages.push(CanonicalMessage {
            native_id: msg_uuid,
            local_key,
            parent_key,
            position,
            role,
            structural: false,
            model,
            created: msg_created,
            updated: msg_updated,
            status: "complete".to_string(),
            blocks,
            warnings: msg_warnings,
        });
    }

    for (idx, pk) in missing_parents.into_iter().enumerate() {
        conv_warnings.push("missing_parent_placeholder_created".to_string());
        messages.push(CanonicalMessage {
            native_id: Some(pk.clone()),
            local_key: pk,
            parent_key: None,
            position: -(idx as i64) - 1,
            role: "system".to_string(),
            structural: true,
            model: None,
            created: CanonicalTime::unknown(),
            updated: CanonicalTime::unknown(),
            status: "structural".to_string(),
            blocks: Vec::new(),
            warnings: Vec::new(),
        });
    }

    let active_node_key = obj
        .get("current_leaf_message_uuid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or(if !has_explicit_parents {
            prev_key
        } else {
            None
        });

    Ok(CanonicalConversation {
        native_id,
        kind: ConversationKind::Thread,
        title,
        source_url: None,
        created,
        updated,
        completeness,
        active_node_key,
        messages,
        warnings: conv_warnings,
        source_refs,
    })
}

fn parse_claude_content_block(
    block_val: &Value,
    limits: &IngestLimits,
    blocks: &mut Vec<CanonicalBlock>,
    msg_warnings: &mut Vec<String>,
    conv_warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    let Some(bobj) = block_val.as_object() else {
        return Ok(());
    };
    let btype = bobj.get("type").and_then(Value::as_str).unwrap_or("text");

    match btype {
        "text" => {
            if let Some(text) = bobj.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    check_block_size(text, limits)?;
                    let (cleaned, extra) =
                        strip_oversized_base64(text, limits.max_inline_base64_bytes, conv_warnings);
                    blocks.push(CanonicalBlock {
                        kind: "text".to_string(),
                        body: Some(cleaned),
                        language: None,
                        mime_type: Some("text/markdown".to_string()),
                        source_type: Some("text".to_string()),
                        visibility: BlockVisibility::Normal,
                        searchable: true,
                        availability: BlockAvailability::Full,
                        metadata_json: "{}".to_string(),
                    });
                    blocks.extend(extra);
                }
            }
        }
        "thinking" => {
            if let Some(thinking) = bobj.get("thinking").and_then(Value::as_str) {
                if !thinking.is_empty() {
                    check_block_size(thinking, limits)?;
                    blocks.push(CanonicalBlock {
                        kind: "reasoning".to_string(),
                        body: Some(thinking.to_string()),
                        language: None,
                        mime_type: Some("text/plain".to_string()),
                        source_type: Some("thinking".to_string()),
                        visibility: BlockVisibility::Collapsed,
                        searchable: false,
                        availability: BlockAvailability::Full,
                        metadata_json: "{}".to_string(),
                    });
                }
            }
        }
        "artifact" => {
            let body = bobj
                .get("content")
                .or_else(|| bobj.get("text"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !body.is_empty() {
                check_block_size(body, limits)?;
            }
            let title = bobj.get("title").and_then(Value::as_str);
            let language = bobj
                .get("language")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let mime = bobj
                .get("mime_type")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            blocks.push(CanonicalBlock {
                kind: "artifact".to_string(),
                body: (!body.is_empty()).then(|| body.to_string()),
                language,
                mime_type: mime,
                source_type: Some("artifact".to_string()),
                visibility: BlockVisibility::Normal,
                searchable: !body.is_empty(),
                availability: if body.is_empty() {
                    BlockAvailability::Missing
                } else {
                    BlockAvailability::Full
                },
                metadata_json: serde_json::json!({
                    "title": title,
                    "identifier": bobj.get("identifier").and_then(Value::as_str)
                })
                .to_string(),
            });
        }
        "tool_use" | "tool_result" => {
            // Safe summary only: never persist raw arbitrary tool secrets/env payloads.
            let name = bobj.get("name").and_then(Value::as_str).unwrap_or("tool");
            blocks.push(CanonicalBlock {
                kind: btype.to_string(),
                body: Some(format!("[工具记录: {name}]")),
                language: None,
                mime_type: Some("text/plain".to_string()),
                source_type: Some(btype.to_string()),
                visibility: BlockVisibility::Collapsed,
                searchable: false,
                availability: BlockAvailability::Partial,
                metadata_json: serde_json::json!({ "tool_name": name }).to_string(),
            });
        }
        other => {
            msg_warnings.push("unknown_claude_block".to_string());
            blocks.push(CanonicalBlock {
                kind: "unknown".to_string(),
                body: None,
                language: None,
                mime_type: None,
                source_type: Some(other.to_string()),
                visibility: BlockVisibility::Collapsed,
                searchable: false,
                availability: BlockAvailability::Partial,
                metadata_json: serde_json::json!({ "block_type": other }).to_string(),
            });
        }
    }

    Ok(())
}
