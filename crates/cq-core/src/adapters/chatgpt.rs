//! Experimental ChatGPT official-export ZIP/JSON adapter (synthetic-fixture verified only).

use std::collections::{HashMap, HashSet};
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
    ExperimentalDisclosure, IngestLimits,
};

pub const PLATFORM_ID: &str = "chatgpt";
pub const ADAPTER_ID: &str = "chatgpt_export";
pub const ADAPTER_VERSION: &str = "0.1.0-synthetic";

const MAX_USER_JSON_BYTES: u64 = 1024 * 1024; // 1 MiB

/// Streams conversations from a validated single-root ChatGPT export ZIP (B2-01, B2-06).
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

    // Optional strict single-user opaque ID extraction from user.json (NEVER email/name/phone).
    let mut strong_account_id = None;
    if let Some(user_entry) = layout.identity_entry {
        budget.record_entry_compressed(user_entry.compressed_size)?;
        let zf = archive
            .by_index(user_entry.index)
            .map_err(|_| CoreError::MalformedInput("cannot open user.json"))?;
        let reader = BudgetedReader::new(zf, user_entry.compressed_size, true, &mut budget);
        let val = read_bounded_json_value(reader, MAX_USER_JSON_BYTES, limits.max_json_depth)?;
        strong_account_id = extract_single_user_identity(&val, &["id"])?;
    }

    let mut top_warnings = Vec::new();
    let mut conv_ordinal = 0usize;

    for entry in &layout.conv_entries {
        budget.record_entry_compressed(entry.compressed_size)?;
        let zf = archive
            .by_index(entry.index)
            .map_err(|_| CoreError::MalformedInput("cannot open chatgpt conversations entry"))?;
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
        disclosure: Some(ExperimentalDisclosure::chatgpt_real_export_verified(
            is_demo,
        )),
        strong_account_id,
        warnings: top_warnings,
    })
}

/// Streams a standalone ChatGPT `conversations.json` array without holding all bodies in RAM.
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
        disclosure: Some(ExperimentalDisclosure::chatgpt_real_export_verified(
            is_demo,
        )),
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
            .map_err(|_| CoreError::MalformedInput("invalid chatgpt conversation json"))?;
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
        "chatgpt conversation must be object",
    ))?;

    let mapping =
        obj.get("mapping")
            .and_then(Value::as_object)
            .ok_or(CoreError::UnsupportedFormat(
                "chatgpt conversation missing mapping object",
            ))?;

    let native_id = obj
        .get("conversation_id")
        .or_else(|| obj.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("未命名 ChatGPT 对话")
        .to_string();

    let created = parse_timestamp_value(obj.get("create_time"));
    let updated = parse_timestamp_value(obj.get("update_time"));
    let active_node_key = obj
        .get("current_node")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let mut conv_warnings = Vec::new();

    // Build deterministic child position index from each node's `children` array.
    let mut child_positions: HashMap<(String, String), i64> = HashMap::new();
    for (node_key, node_val) in mapping {
        if let Some(children) = node_val.get("children").and_then(Value::as_array) {
            for (idx, child) in children.iter().enumerate() {
                if let Some(child_key) = child.as_str() {
                    child_positions.insert((node_key.clone(), child_key.to_string()), idx as i64);
                }
            }
        }
    }

    let mut known_keys: HashSet<String> = mapping.keys().cloned().collect();
    let mut missing_parents: Vec<String> = Vec::new();
    let mut sorted_keys: Vec<&String> = mapping.keys().collect();
    sorted_keys.sort();

    let mut messages = Vec::with_capacity(mapping.len());

    for (fallback_ord, node_key) in sorted_keys.iter().enumerate() {
        let node =
            mapping
                .get(*node_key)
                .and_then(Value::as_object)
                .ok_or(CoreError::MalformedInput(
                    "chatgpt mapping node must be object",
                ))?;

        let parent_key = node
            .get("parent")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        if let Some(ref pk) = parent_key {
            if !known_keys.contains(pk) {
                known_keys.insert(pk.clone());
                missing_parents.push(pk.clone());
            }
        }

        let position = parent_key
            .as_ref()
            .and_then(|pk| {
                child_positions
                    .get(&(pk.clone(), (*node_key).clone()))
                    .copied()
            })
            .unwrap_or(fallback_ord as i64);

        let msg_val = node.get("message");
        let Some(msg_obj) = msg_val.and_then(Value::as_object) else {
            // Null-message structural root / placeholder node (FRAMEWORK_V2 §5.2 & §5.6).
            messages.push(CanonicalMessage {
                native_id: Some((*node_key).clone()),
                local_key: (*node_key).clone(),
                parent_key,
                position,
                role: "system".to_string(),
                structural: true,
                model: None,
                created: CanonicalTime::unknown(),
                updated: CanonicalTime::unknown(),
                status: "structural".to_string(),
                blocks: Vec::new(),
                warnings: Vec::new(),
            });
            continue;
        };

        let msg_native_id = msg_obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| Some((*node_key).clone()));

        // B2-02: Handle explicitly hidden nodes BEFORE parsing content, attachments, or model.
        // Preserve ONLY tree connectivity (`native_id`, `local_key`, `parent_key`, `position`).
        if is_explicitly_hidden_message(msg_obj) {
            if !conv_warnings
                .iter()
                .any(|w| w == "visually_hidden_node_omitted")
            {
                conv_warnings.push("visually_hidden_node_omitted".to_string());
            }
            messages.push(CanonicalMessage {
                native_id: msg_native_id,
                local_key: (*node_key).clone(),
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

        let role = msg_obj
            .get("author")
            .and_then(|a| a.get("role"))
            .and_then(Value::as_str)
            .map(normalize_role)
            .unwrap_or("unknown")
            .to_string();

        let msg_created = parse_timestamp_value(msg_obj.get("create_time"));
        let msg_updated = parse_timestamp_value(msg_obj.get("update_time"));
        let status = msg_obj
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("complete")
            .to_string();

        let metadata = msg_obj.get("metadata").and_then(Value::as_object);
        let model = metadata
            .and_then(|m| {
                m.get("model_slug")
                    .or_else(|| m.get("default_model_slug"))
                    .or_else(|| m.get("model"))
            })
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let mut msg_warnings = Vec::new();
        let mut blocks = parse_chatgpt_content(
            msg_obj.get("content"),
            limits,
            &mut msg_warnings,
            &mut conv_warnings,
        )?;

        // Extract visible attachment metadata as missing file refs (never silently drop!).
        if let Some(attachments) = metadata
            .and_then(|m| m.get("attachments"))
            .and_then(Value::as_array)
        {
            for att in attachments {
                let name = att
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("未命名附件");
                let mime = att
                    .get("mime_type")
                    .or_else(|| att.get("mimeType"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                blocks.push(CanonicalBlock {
                    kind: "file_ref".to_string(),
                    body: Some(name.to_string()),
                    language: None,
                    mime_type: mime,
                    source_type: Some("chatgpt_attachment".to_string()),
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

        // Empty system wrapper with no blocks -> preserve topology as structural node.
        if blocks.is_empty() && role == "system" {
            messages.push(CanonicalMessage {
                native_id: msg_native_id,
                local_key: (*node_key).clone(),
                parent_key,
                position,
                role,
                structural: true,
                model: None,
                created: msg_created,
                updated: msg_updated,
                status: "structural".to_string(),
                blocks: Vec::new(),
                warnings: msg_warnings,
            });
            continue;
        }

        if blocks.is_empty() {
            msg_warnings.push("empty_message_content".to_string());
            blocks.push(CanonicalBlock {
                kind: "unknown".to_string(),
                body: None,
                language: None,
                mime_type: None,
                source_type: Some("empty_chatgpt_message".to_string()),
                visibility: BlockVisibility::Normal,
                searchable: false,
                availability: BlockAvailability::Missing,
                metadata_json: "{}".to_string(),
            });
        }

        messages.push(CanonicalMessage {
            native_id: msg_native_id,
            local_key: (*node_key).clone(),
            parent_key,
            position,
            role,
            structural: false,
            model,
            created: msg_created,
            updated: msg_updated,
            status,
            blocks,
            warnings: msg_warnings,
        });
    }

    // Create explicit structural placeholder nodes for any missing referenced parent IDs.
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

    Ok(CanonicalConversation {
        native_id,
        kind: ConversationKind::Thread,
        title,
        source_url: None,
        created,
        updated,
        completeness: Completeness::Full,
        active_node_key,
        messages,
        warnings: conv_warnings,
        source_refs: Vec::new(),
    })
}

fn parse_chatgpt_content(
    content_val: Option<&Value>,
    limits: &IngestLimits,
    msg_warnings: &mut Vec<String>,
    conv_warnings: &mut Vec<String>,
) -> Result<Vec<CanonicalBlock>, CoreError> {
    let Some(content) = content_val.and_then(Value::as_object) else {
        return Ok(Vec::new());
    };

    let content_type = content
        .get("content_type")
        .and_then(Value::as_str)
        .unwrap_or("text");

    let mut blocks = Vec::new();

    match content_type {
        "text" | "multimodal_text" => {
            if let Some(parts) = content.get("parts").and_then(Value::as_array) {
                for part in parts {
                    match part {
                        Value::String(s) => {
                            if s.is_empty() {
                                continue;
                            }
                            check_block_size(s, limits)?;
                            let (cleaned, extra) = strip_oversized_base64(
                                s,
                                limits.max_inline_base64_bytes,
                                conv_warnings,
                            );
                            blocks.push(CanonicalBlock {
                                kind: "text".to_string(),
                                body: Some(cleaned),
                                language: None,
                                mime_type: Some("text/markdown".to_string()),
                                source_type: Some(content_type.to_string()),
                                visibility: BlockVisibility::Normal,
                                searchable: true,
                                availability: BlockAvailability::Full,
                                metadata_json: "{}".to_string(),
                            });
                            blocks.extend(extra);
                        }
                        Value::Object(part_obj) => {
                            let part_type = part_obj
                                .get("content_type")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown_part");
                            if part_type == "image_asset_pointer" {
                                let asset_ptr = part_obj
                                    .get("asset_pointer")
                                    .and_then(Value::as_str)
                                    .unwrap_or("image");
                                blocks.push(CanonicalBlock {
                                    kind: "image_ref".to_string(),
                                    body: Some(asset_ptr.to_string()),
                                    language: None,
                                    mime_type: Some("image/*".to_string()),
                                    source_type: Some(part_type.to_string()),
                                    visibility: BlockVisibility::Normal,
                                    searchable: false,
                                    availability: BlockAvailability::Missing,
                                    metadata_json: serde_json::json!({
                                        "asset_pointer": asset_ptr,
                                        "status": "missing_in_text_archive"
                                    })
                                    .to_string(),
                                });
                            } else if let Some(text) = part_obj.get("text").and_then(Value::as_str)
                            {
                                check_block_size(text, limits)?;
                                blocks.push(CanonicalBlock {
                                    kind: "text".to_string(),
                                    body: Some(text.to_string()),
                                    language: None,
                                    mime_type: Some("text/plain".to_string()),
                                    source_type: Some(part_type.to_string()),
                                    visibility: BlockVisibility::Normal,
                                    searchable: true,
                                    availability: BlockAvailability::Full,
                                    metadata_json: "{}".to_string(),
                                });
                            } else {
                                msg_warnings.push("unknown_content_part".to_string());
                                blocks.push(CanonicalBlock {
                                    kind: "unknown".to_string(),
                                    body: None,
                                    language: None,
                                    mime_type: None,
                                    source_type: Some(part_type.to_string()),
                                    visibility: BlockVisibility::Collapsed,
                                    searchable: false,
                                    availability: BlockAvailability::Partial,
                                    metadata_json: serde_json::json!({
                                        "source_part_type": part_type
                                    })
                                    .to_string(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        "code" => {
            if let Some(text) = content.get("text").and_then(Value::as_str) {
                check_block_size(text, limits)?;
                let lang = content
                    .get("language")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                blocks.push(CanonicalBlock {
                    kind: "code".to_string(),
                    body: Some(text.to_string()),
                    language: lang,
                    mime_type: Some("text/plain".to_string()),
                    source_type: Some("code".to_string()),
                    visibility: BlockVisibility::Normal,
                    searchable: true,
                    availability: BlockAvailability::Full,
                    metadata_json: "{}".to_string(),
                });
            }
        }
        "execution_output" => {
            if let Some(text) = content.get("text").and_then(Value::as_str) {
                check_block_size(text, limits)?;
                blocks.push(CanonicalBlock {
                    kind: "tool_result".to_string(),
                    body: Some(text.to_string()),
                    language: None,
                    mime_type: Some("text/plain".to_string()),
                    source_type: Some("execution_output".to_string()),
                    visibility: BlockVisibility::Collapsed,
                    searchable: false,
                    availability: BlockAvailability::Full,
                    metadata_json: "{}".to_string(),
                });
            }
        }
        "thoughts" | "reasoning_recap" => {
            let mut joined = String::new();
            if let Some(thoughts) = content.get("thoughts").and_then(Value::as_array) {
                for item in thoughts {
                    if let Some(t) = item.get("content").and_then(Value::as_str) {
                        if !joined.is_empty() {
                            joined.push('\n');
                        }
                        joined.push_str(t);
                    }
                }
            } else if let Some(t) = content.get("content").and_then(Value::as_str) {
                joined.push_str(t);
            }
            if !joined.is_empty() {
                check_block_size(&joined, limits)?;
                blocks.push(CanonicalBlock {
                    kind: "reasoning".to_string(),
                    body: Some(joined),
                    language: None,
                    mime_type: Some("text/plain".to_string()),
                    source_type: Some(content_type.to_string()),
                    visibility: BlockVisibility::Collapsed,
                    searchable: false,
                    availability: BlockAvailability::Full,
                    metadata_json: "{}".to_string(),
                });
            }
        }
        "tether_quote" | "tether_browsing_display" => {
            let title = content
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let text = content
                .get("text")
                .or_else(|| content.get("result"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let combined = if title.is_empty() {
                text.to_string()
            } else if text.is_empty() {
                title.to_string()
            } else {
                format!("{title}\n{text}")
            };
            if !combined.is_empty() {
                check_block_size(&combined, limits)?;
                blocks.push(CanonicalBlock {
                    kind: "citation".to_string(),
                    body: Some(combined),
                    language: None,
                    mime_type: Some("text/plain".to_string()),
                    source_type: Some(content_type.to_string()),
                    visibility: BlockVisibility::Collapsed,
                    searchable: false,
                    availability: BlockAvailability::Reference,
                    metadata_json: serde_json::json!({
                        "url": content.get("url").and_then(Value::as_str)
                    })
                    .to_string(),
                });
            }
        }
        other => {
            msg_warnings.push("unknown_content_type".to_string());
            blocks.push(CanonicalBlock {
                kind: "unknown".to_string(),
                body: None,
                language: None,
                mime_type: None,
                source_type: Some(other.to_string()),
                visibility: BlockVisibility::Collapsed,
                searchable: false,
                availability: BlockAvailability::Partial,
                metadata_json: serde_json::json!({
                    "unknown_content_type": other
                })
                .to_string(),
            });
        }
    }

    Ok(blocks)
}

fn normalize_role(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "user" | "human" => "user",
        "assistant" | "model" => "assistant",
        "system" => "system",
        "tool" => "tool",
        _ => "unknown",
    }
}
