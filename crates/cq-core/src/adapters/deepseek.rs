//! Experimental DeepSeek official-export ZIP/JSON adapter (synthetic-fixture verified only).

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

pub const PLATFORM_ID: &str = "deepseek";
pub const ADAPTER_ID: &str = "deepseek_export";
pub const ADAPTER_VERSION: &str = "0.1.0-synthetic";

const MAX_USER_JSON_BYTES: u64 = 1024 * 1024;

/// Streams conversations from a validated single-root DeepSeek export ZIP (B2-01, B2-06).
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

    let mut strong_account_id = None;
    if let Some(user_entry) = layout.identity_entry {
        budget.record_entry_compressed(user_entry.compressed_size)?;
        let zf = archive
            .by_index(user_entry.index)
            .map_err(|_| CoreError::MalformedInput("cannot open deepseek user.json"))?;
        let reader = BudgetedReader::new(zf, user_entry.compressed_size, true, &mut budget);
        let val = read_bounded_json_value(reader, MAX_USER_JSON_BYTES, limits.max_json_depth)?;
        strong_account_id = extract_single_user_identity(&val, &["id", "user_id"])?;
    }

    let mut top_warnings = Vec::new();
    let mut conv_ordinal = 0usize;
    for entry in &layout.conv_entries {
        budget.record_entry_compressed(entry.compressed_size)?;
        let zf = archive
            .by_index(entry.index)
            .map_err(|_| CoreError::MalformedInput("cannot open deepseek conversations entry"))?;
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

/// Streams a standalone DeepSeek `conversations.json` array without holding all bodies in RAM.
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
            .map_err(|_| CoreError::MalformedInput("invalid deepseek conversation json"))?;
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
        "deepseek conversation must be object",
    ))?;

    let native_id = obj
        .get("id")
        .or_else(|| obj.get("conversation_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("未命名 DeepSeek 对话")
        .to_string();

    let created = parse_timestamp_value(obj.get("inserted_at").or_else(|| obj.get("create_time")));
    let updated = parse_timestamp_value(obj.get("updated_at").or_else(|| obj.get("update_time")));

    let mut conv_warnings = Vec::new();
    let mut active_node_key = obj
        .get("current_node")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let messages = if let Some(mapping) = obj.get("mapping").and_then(Value::as_object) {
        parse_mapping_nodes(mapping, limits, &mut active_node_key, &mut conv_warnings)?
    } else if let Some(arr) = obj.get("messages").and_then(Value::as_array) {
        parse_linear_messages(arr, limits, &mut active_node_key, &mut conv_warnings)?
    } else {
        return Err(CoreError::UnsupportedFormat(
            "deepseek conversation missing mapping or messages",
        ));
    };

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

fn parse_mapping_nodes(
    mapping: &serde_json::Map<String, Value>,
    limits: &IngestLimits,
    active_node_key: &mut Option<String>,
    conv_warnings: &mut Vec<String>,
) -> Result<Vec<CanonicalMessage>, CoreError> {
    let mut child_positions: HashMap<(String, String), i64> = HashMap::new();
    for (node_key, node_val) in mapping {
        if let Some(children) = node_val.get("children").and_then(Value::as_array) {
            for (idx, child) in children.iter().enumerate() {
                if let Some(ck) = child.as_str() {
                    child_positions.insert((node_key.clone(), ck.to_string()), idx as i64);
                }
            }
        }
    }

    let mut known_keys: HashSet<String> = mapping.keys().cloned().collect();
    let mut missing_parents = Vec::new();
    let mut sorted_keys: Vec<&String> = mapping.keys().collect();
    sorted_keys.sort();

    let mut messages = Vec::with_capacity(mapping.len());

    for (fallback_ord, node_key) in sorted_keys.iter().enumerate() {
        let node = mapping
            .get(*node_key)
            .and_then(Value::as_object)
            .ok_or(CoreError::MalformedInput("deepseek node must be object"))?;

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

        let Some(msg_obj) = node.get("message").and_then(Value::as_object) else {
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

        let msg = parse_deepseek_message_obj(
            msg_obj,
            (*node_key).clone(),
            parent_key,
            position,
            limits,
            conv_warnings,
        )?;
        messages.push(msg);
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

    // If no explicit current_node was provided, leave active_node_key as None (never guess!).
    let _ = active_node_key;
    Ok(messages)
}

fn parse_linear_messages(
    arr: &[Value],
    limits: &IngestLimits,
    active_node_key: &mut Option<String>,
    conv_warnings: &mut Vec<String>,
) -> Result<Vec<CanonicalMessage>, CoreError> {
    let mut messages = Vec::with_capacity(arr.len());
    let mut prev_key: Option<String> = None;

    for (idx, item) in arr.iter().enumerate() {
        let msg_obj = item
            .as_object()
            .ok_or(CoreError::MalformedInput("deepseek message must be object"))?;
        let local_key = msg_obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("ds-linear-{idx}"));

        let parent_key = msg_obj
            .get("parent_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| prev_key.clone());

        let msg = parse_deepseek_message_obj(
            msg_obj,
            local_key.clone(),
            parent_key,
            idx as i64,
            limits,
            conv_warnings,
        )?;
        prev_key = Some(local_key);
        messages.push(msg);
    }

    if active_node_key.is_none() {
        *active_node_key = prev_key;
    }

    Ok(messages)
}

fn parse_deepseek_message_obj(
    msg_obj: &serde_json::Map<String, Value>,
    local_key: String,
    parent_key: Option<String>,
    position: i64,
    limits: &IngestLimits,
    conv_warnings: &mut Vec<String>,
) -> Result<CanonicalMessage, CoreError> {
    let native_id = msg_obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| Some(local_key.clone()));

    // B2-02: Drop explicitly hidden payload/attachments/model before extraction; preserve topology only.
    if is_explicitly_hidden_message(msg_obj) {
        if !conv_warnings
            .iter()
            .any(|w| w == "visually_hidden_node_omitted")
        {
            conv_warnings.push("visually_hidden_node_omitted".to_string());
        }
        return Ok(CanonicalMessage {
            native_id,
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
    }

    let model = msg_obj
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let created = parse_timestamp_value(
        msg_obj
            .get("inserted_at")
            .or_else(|| msg_obj.get("create_time")),
    );
    let updated = parse_timestamp_value(
        msg_obj
            .get("updated_at")
            .or_else(|| msg_obj.get("update_time")),
    );

    let mut msg_warnings = Vec::new();
    let mut blocks = Vec::new();
    let mut inferred_role: Option<&'static str> =
        msg_obj.get("role").and_then(Value::as_str).map(|r| {
            match r.trim().to_ascii_lowercase().as_str() {
                "user" | "human" => "user",
                "assistant" | "model" => "assistant",
                "system" => "system",
                "tool" => "tool",
                _ => "unknown",
            }
        });

    if let Some(fragments) = msg_obj.get("fragments").and_then(Value::as_array) {
        for frag in fragments {
            let Some(fobj) = frag.as_object() else {
                continue;
            };
            let ftype = fobj
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("UNKNOWN")
                .trim()
                .to_ascii_uppercase();
            let content = fobj
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();

            match ftype.as_str() {
                "REQUEST" => {
                    if inferred_role.is_none() {
                        inferred_role = Some("user");
                    }
                    check_block_size(content, limits)?;
                    let (cleaned, extra) = strip_oversized_base64(
                        content,
                        limits.max_inline_base64_bytes,
                        conv_warnings,
                    );
                    blocks.push(CanonicalBlock {
                        kind: "text".to_string(),
                        body: Some(cleaned),
                        language: None,
                        mime_type: Some("text/plain".to_string()),
                        source_type: Some("REQUEST".to_string()),
                        visibility: BlockVisibility::Normal,
                        searchable: true,
                        availability: BlockAvailability::Full,
                        metadata_json: "{}".to_string(),
                    });
                    blocks.extend(extra);
                }
                "THINK" => {
                    if inferred_role.is_none() {
                        inferred_role = Some("assistant");
                    }
                    // Explicitly visible reasoning only, collapsed & excluded from default search.
                    if !content.is_empty() {
                        check_block_size(content, limits)?;
                        blocks.push(CanonicalBlock {
                            kind: "reasoning".to_string(),
                            body: Some(content.to_string()),
                            language: None,
                            mime_type: Some("text/plain".to_string()),
                            source_type: Some("THINK".to_string()),
                            visibility: BlockVisibility::Collapsed,
                            searchable: false,
                            availability: BlockAvailability::Full,
                            metadata_json: "{}".to_string(),
                        });
                    }
                }
                "RESPONSE" => {
                    if inferred_role.is_none() {
                        inferred_role = Some("assistant");
                    }
                    check_block_size(content, limits)?;
                    let (cleaned, extra) = strip_oversized_base64(
                        content,
                        limits.max_inline_base64_bytes,
                        conv_warnings,
                    );
                    blocks.push(CanonicalBlock {
                        kind: "text".to_string(),
                        body: Some(cleaned),
                        language: None,
                        mime_type: Some("text/markdown".to_string()),
                        source_type: Some("RESPONSE".to_string()),
                        visibility: BlockVisibility::Normal,
                        searchable: true,
                        availability: BlockAvailability::Full,
                        metadata_json: "{}".to_string(),
                    });
                    blocks.extend(extra);
                }
                "SEARCH" => {
                    let results = fobj.get("results").and_then(Value::as_array);
                    let summary = if !content.is_empty() {
                        check_block_size(content, limits)?;
                        Some(content.to_string())
                    } else {
                        results.map(|arr| {
                            arr.iter()
                                .filter_map(|r| r.get("title").and_then(Value::as_str))
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                    };
                    let meta = serde_json::json!({
                        "result_count": results.map_or(0, Vec::len)
                    })
                    .to_string();
                    blocks.push(CanonicalBlock {
                        kind: "citation".to_string(),
                        body: summary,
                        language: None,
                        mime_type: Some("text/plain".to_string()),
                        source_type: Some("SEARCH".to_string()),
                        visibility: BlockVisibility::Collapsed,
                        searchable: false,
                        availability: BlockAvailability::Reference,
                        metadata_json: meta,
                    });
                }
                other => {
                    msg_warnings.push("unknown_deepseek_fragment".to_string());
                    blocks.push(CanonicalBlock {
                        kind: "unknown".to_string(),
                        body: None,
                        language: None,
                        mime_type: None,
                        source_type: Some(other.to_string()),
                        visibility: BlockVisibility::Collapsed,
                        searchable: false,
                        availability: BlockAvailability::Partial,
                        metadata_json: serde_json::json!({ "fragment_type": other }).to_string(),
                    });
                }
            }
        }
    } else if let Some(text) = msg_obj.get("content").and_then(Value::as_str) {
        check_block_size(text, limits)?;
        let (cleaned, extra) =
            strip_oversized_base64(text, limits.max_inline_base64_bytes, conv_warnings);
        blocks.push(CanonicalBlock {
            kind: "text".to_string(),
            body: Some(cleaned),
            language: None,
            mime_type: Some("text/markdown".to_string()),
            source_type: Some("content".to_string()),
            visibility: BlockVisibility::Normal,
            searchable: true,
            availability: BlockAvailability::Full,
            metadata_json: "{}".to_string(),
        });
        blocks.extend(extra);
    }

    // Visible missing attachment references.
    if let Some(files) = msg_obj
        .get("files")
        .or_else(|| msg_obj.get("attachments"))
        .and_then(Value::as_array)
    {
        for f in files {
            let name = f
                .get("file_name")
                .or_else(|| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("未命名附件");
            let mime = f
                .get("mime_type")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            blocks.push(CanonicalBlock {
                kind: "file_ref".to_string(),
                body: Some(name.to_string()),
                language: None,
                mime_type: mime,
                source_type: Some("deepseek_file".to_string()),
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
            source_type: Some("empty_deepseek_message".to_string()),
            visibility: BlockVisibility::Normal,
            searchable: false,
            availability: BlockAvailability::Missing,
            metadata_json: "{}".to_string(),
        });
    }

    Ok(CanonicalMessage {
        native_id,
        local_key,
        parent_key,
        position,
        role: inferred_role.unwrap_or("unknown").to_string(),
        structural: false,
        model,
        created,
        updated,
        status: msg_obj
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("complete")
            .to_string(),
        blocks,
        warnings: msg_warnings,
    })
}
