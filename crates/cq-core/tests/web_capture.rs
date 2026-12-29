use cq_core::domain::{
    ConversationListRequest, CoreError, DeleteConversationRequest, FileImportOptions, IngestLimits,
    SearchQuery,
};
use cq_core::storage::Vault;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::path::Path;
use tempfile::TempDir;

fn open_ro(vault_dir: &Path) -> Connection {
    Connection::open_with_flags(
        vault_dir.join("archive.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open readonly db")
}

fn build_chatgpt_capture_json(
    event_id: &str,
    conv_id: &str,
    page_url: &str,
    title: &str,
    captured_at_ms: i64,
    messages: Value,
) -> Vec<u8> {
    let payload = json!({
        "schema_version": "chatquarry-web-capture-v1",
        "event_id": event_id,
        "platform": "chatgpt",
        "adapter_id": "browser_ext_chatgpt_dom",
        "adapter_version": "0.1.0-exp",
        "captured_at_ms": captured_at_ms,
        "page_url": page_url,
        "conversation": {
            "native_id": conv_id,
            "title": title,
            "completeness": "partial",
            "dom_signature_version": "chatgpt-dom-v1-synthetic",
            "messages": messages,
        },
        "diagnostics": {
            "warning_codes": ["experimental_synthetic_dom_adapter"],
            "skipped_attachment_count": 0
        }
    });
    serde_json::to_vec(&payload).expect("serialize capture json")
}

#[test]
fn chatgpt_web_capture_full_lifecycle_search_dedup_append_edit_deletion_and_restart() {
    let tmp = TempDir::new().expect("tempdir");
    let vault_dir = tmp.path().join("vault");

    let conv_native_id = "67a00000-0000-4000-8000-000000000001";
    let dirty_url = format!("https://chatgpt.com/c/{conv_native_id}?utm_source=test#top");
    let clean_url = format!("https://chatgpt.com/c/{conv_native_id}");

    let msgs_v1 = json!([
        {
            "native_id": "msg-u1",
            "position": 0,
            "role": "user",
            "blocks": [{ "kind": "markdown", "body": "如何设计本地检索与归档策略？" }]
        },
        {
            "native_id": "msg-a1",
            "position": 1,
            "role": "assistant",
            "blocks": [
                { "kind": "markdown", "body": "建议采用 SQLite FTS5 并对中文两字词做分段校验。" },
                { "kind": "code", "language": "python", "body": "def tokenize(text: str) -> list[str]:\n    return list(text)" }
            ]
        },
        {
            "native_id": "msg-u2",
            "position": 2,
            "role": "user",
            "blocks": [{ "kind": "markdown", "body": "如果重复保存会怎样？" }]
        },
        {
            "native_id": "msg-a2",
            "position": 3,
            "role": "assistant",
            "blocks": [{ "kind": "markdown", "body": "按平台和原始会话标识幂等去重。" }]
        }
    ]);

    let scope_b_id;
    {
        let mut vault = Vault::open(&vault_dir).expect("open vault");
        let scope_a = vault
            .create_account_scope("chatgpt", "ChatGPT 个人空间", None)
            .expect("scope a");
        let scope_b = vault
            .create_account_scope("chatgpt", "ChatGPT 工作空间", None)
            .expect("scope b");
        scope_b_id = scope_b.id.clone();
        let scope_claude = vault
            .create_account_scope("claude", "Claude 空间", None)
            .expect("scope claude");
        let demo = vault.load_demo_archive().expect("load demo");

        // 1. Initial capture succeeds, strips URL query/fragment, stores partial completeness, indexes FTS5
        let ev1 = "11111111-1111-4111-8111-111111111111";
        let payload_v1 = build_chatgpt_capture_json(
            ev1,
            conv_native_id,
            &dirty_url,
            "本地检索方案讨论",
            1_740_000_000_000,
            msgs_v1.clone(),
        );
        let r1 = vault
            .ingest_web_capture(&payload_v1, &scope_a.id, &IngestLimits::default())
            .expect("initial web capture");
        assert_eq!(r1.status, "committed");
        assert_eq!(r1.inserted_conversations, 1);
        assert_eq!(r1.inserted_messages, 4);
        let conv_id_a = r1.conv_id.clone().expect("conv_id present");

        let ro = open_ro(&vault_dir);
        let (stored_url, stored_comp): (Option<String>, String) = ro
            .query_row(
                "SELECT source_url, completeness FROM conversations WHERE id = ?1",
                [&conv_id_a],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("read stored conv");
        assert_eq!(stored_url.as_deref(), Some(clean_url.as_str()));
        assert_eq!(stored_comp, "partial");

        // Chinese 2-char FTS5 search hits immediately
        let mut q = SearchQuery::simple("检索");
        q.platforms = vec!["chatgpt".to_string()];
        let hits = vault.search(&q).expect("search zh 2-char");
        assert!(hits.hits.iter().any(|h| h.conv_id == conv_id_a));

        // User marks favorite; subsequent re-captures must never overwrite user state
        vault
            .set_conversation_favorite(&conv_id_a, true)
            .expect("favorite");

        // 2. Exact same event_id + identical payload -> duplicate_event (0 inserts)
        let r_dup_ev = vault
            .ingest_web_capture(&payload_v1, &scope_a.id, &IngestLimits::default())
            .expect("duplicate event");
        assert_eq!(r_dup_ev.status, "duplicate_event");
        assert_eq!(r_dup_ev.inserted_conversations, 0);
        assert_eq!(r_dup_ev.inserted_messages, 0);
        assert_eq!(r_dup_ev.conv_id.as_deref(), Some(conv_id_a.as_str()));

        // 3. Same event_id + DIFFERENT payload -> EventPayloadMismatch
        let tampered_same_ev = build_chatgpt_capture_json(
            ev1,
            conv_native_id,
            &clean_url,
            "篡改后的标题",
            1_740_000_001_000,
            msgs_v1.clone(),
        );
        let err_mismatch = vault
            .ingest_web_capture(&tampered_same_ev, &scope_a.id, &IngestLimits::default())
            .expect_err("reused event_id with different payload must fail");
        assert!(matches!(err_mismatch, CoreError::EventPayloadMismatch));

        // 4. New event_id + identical content -> content dedup (0 duplicates)
        let ev2 = "22222222-2222-4222-8222-222222222222";
        let payload_v1_repeat = build_chatgpt_capture_json(
            ev2,
            conv_native_id,
            &clean_url,
            "本地检索方案讨论",
            1_740_000_005_000,
            msgs_v1.clone(),
        );
        let r_repeat = vault
            .ingest_web_capture(&payload_v1_repeat, &scope_a.id, &IngestLimits::default())
            .expect("repeat capture");
        assert_eq!(r_repeat.status, "committed");
        assert_eq!(r_repeat.inserted_conversations, 0);
        assert_eq!(r_repeat.inserted_messages, 0);
        assert_eq!(r_repeat.skipped_messages, 4);

        // 5. Appended turns -> updates existing conversation without duplicating earlier turns
        let mut msgs_v2 = msgs_v1.as_array().unwrap().clone();
        msgs_v2.push(json!({
            "native_id": "msg-u3",
            "position": 4,
            "role": "user",
            "blocks": [{ "kind": "markdown", "body": "追问增量同步如何处理？" }]
        }));
        msgs_v2.push(json!({
            "native_id": "msg-a3",
            "position": 5,
            "role": "assistant",
            "blocks": [{ "kind": "markdown", "body": "新增轮次直接增量追加并即时写入索引。" }]
        }));
        let ev3 = "33333333-3333-4333-8333-333333333333";
        let payload_v2 = build_chatgpt_capture_json(
            ev3,
            conv_native_id,
            &clean_url,
            "本地检索方案讨论",
            1_740_000_010_000,
            Value::Array(msgs_v2.clone()),
        );
        let r_append = vault
            .ingest_web_capture(&payload_v2, &scope_a.id, &IngestLimits::default())
            .expect("appended turn capture");
        assert_eq!(r_append.inserted_conversations, 0);
        assert_eq!(r_append.updated_conversations, 1);
        assert_eq!(r_append.inserted_messages, 2);
        assert_eq!(r_append.skipped_messages, 4);

        let hits_inc = vault
            .search(&SearchQuery::simple("增量"))
            .expect("search 增量");
        assert!(hits_inc.hits.iter().any(|h| h.conv_id == conv_id_a));

        // 6. Edited message -> creates new revision while preserving historical revision
        let mut msgs_v3 = msgs_v2;
        msgs_v3[1] = json!({
            "native_id": "msg-a1",
            "position": 1,
            "role": "assistant",
            "blocks": [{ "kind": "markdown", "body": "已修订：采用 FTS5 中文 bigram 索引，并通过修订版本保留原文。" }]
        });
        let ev4 = "44444444-4444-4444-8444-444444444444";
        let payload_v3 = build_chatgpt_capture_json(
            ev4,
            conv_native_id,
            &clean_url,
            "本地检索方案讨论",
            1_740_000_020_000,
            Value::Array(msgs_v3),
        );
        let r_edit = vault
            .ingest_web_capture(&payload_v3, &scope_a.id, &IngestLimits::default())
            .expect("edited turn capture");
        assert_eq!(r_edit.updated_messages, 1);

        let rev_count: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM message_revisions mr
                 JOIN messages m ON m.id = mr.msg
                 WHERE m.conv = ?1 AND m.native_id = 'msg-a1'",
                [&conv_id_a],
                |r| r.get(0),
            )
            .expect("count revisions");
        assert_eq!(rev_count, 2, "edited message must preserve prior revision");

        let hits_rev = vault
            .search(&SearchQuery::simple("修订"))
            .expect("search 修订");
        assert!(hits_rev.hits.iter().any(|h| h.conv_id == conv_id_a));

        // Favorite must still be preserved after dedup/append/edit!
        let fav: i64 = ro
            .query_row(
                "SELECT favorite FROM conversation_user_state WHERE conv = ?1",
                [&conv_id_a],
                |r| r.get(0),
            )
            .expect("check favorite");
        assert_eq!(fav, 1);
        drop(ro);

        // 7. Cross-account isolation: saving into scope_b creates a distinct conversation
        let ev5 = "55555555-5555-4555-8555-555555555555";
        let payload_b = build_chatgpt_capture_json(
            ev5,
            conv_native_id,
            &clean_url,
            "工作空间独立副本",
            1_740_000_030_000,
            msgs_v1.clone(),
        );
        let r_b = vault
            .ingest_web_capture(&payload_b, &scope_b.id, &IngestLimits::default())
            .expect("capture into scope_b");
        assert_eq!(r_b.inserted_conversations, 1);
        assert_ne!(r_b.conv_id.as_deref(), Some(conv_id_a.as_str()));

        // Wrong platform scope & demo scope rejected cleanly
        let wrong_plat = vault
            .ingest_web_capture(&payload_b, &scope_claude.id, &IngestLimits::default())
            .expect_err("chatgpt capture into claude scope must fail");
        assert!(matches!(wrong_plat, CoreError::OwnershipViolation(_)));

        let demo_err = vault
            .ingest_web_capture(
                &payload_b,
                &demo.demo_scope_ids[0],
                &IngestLimits::default(),
            )
            .expect_err("capture into demo scope must fail");
        assert!(matches!(demo_err, CoreError::DemoScopeViolation));

        // 8. Deletion marker blocks re-capture of permanently deleted conversation in scope_a
        let del = vault
            .delete_conversation(&DeleteConversationRequest {
                conv_id: conv_id_a.clone(),
                block_reimport: true,
            })
            .expect("delete with reimport block");
        assert!(del.reimport_blocked);

        let ev6 = "66666666-6666-4666-8666-666666666666";
        let payload_after_del = build_chatgpt_capture_json(
            ev6,
            conv_native_id,
            &clean_url,
            "已删除会话重抓尝试",
            1_740_000_040_000,
            msgs_v1,
        );
        let r_blocked = vault
            .ingest_web_capture(&payload_after_del, &scope_a.id, &IngestLimits::default())
            .expect("blocked re-capture returns explicit blocked report");
        assert_eq!(r_blocked.status, "blocked_by_deletion_marker");
        assert_eq!(r_blocked.inserted_conversations, 0);
        assert_eq!(r_blocked.skipped_conversations, 1);
        assert!(r_blocked.conv_id.is_none());

        // Clear demo archive before checking restart persistence
        vault.clear_demo_archive().expect("clear demo");
    }

    // 9. Restart persistence: reopening Vault preserves scope_b's browser-captured conversation & FTS5 index
    let reopened = Vault::open(&vault_dir).expect("reopen vault");
    let list = reopened
        .list_conversations(&ConversationListRequest::default())
        .expect("list after reopen");
    assert_eq!(list.total_count, 1);
    assert_eq!(list.conversations[0].scope_id, scope_b_id);

    let search_after_restart = reopened
        .search(&SearchQuery::simple("检索"))
        .expect("search after restart");
    assert_eq!(search_after_restart.total_conversations, 1);
}

#[test]
fn chatgpt_web_capture_merges_with_official_export_upgrades_partial_to_full_and_never_downgrades() {
    let tmp = TempDir::new().expect("tempdir");
    let vault_dir = tmp.path().join("vault");
    let mut vault = Vault::open(&vault_dir).expect("open vault");
    let scope = vault
        .create_account_scope("chatgpt", "合并升级测试", None)
        .expect("scope");

    let conv_native_id = "67a00000-0000-4000-8000-000000000077";
    let url = format!("https://chatgpt.com/c/{conv_native_id}");
    let web_payload = build_chatgpt_capture_json(
        "77777777-7777-4777-8777-777777777777",
        conv_native_id,
        &url,
        "浏览器先抓取的会话",
        1_740_000_000_000,
        json!([
            {
                "native_id": "m-1",
                "position": 0,
                "role": "user",
                "blocks": [{ "kind": "markdown", "body": "你好，先测试浏览器抓取。" }]
            },
            {
                "native_id": "m-2",
                "position": 1,
                "role": "assistant",
                "blocks": [{ "kind": "markdown", "body": "已收到，随后会用官方导出补全。" }]
            }
        ]),
    );

    let r_web = vault
        .ingest_web_capture(&web_payload, &scope.id, &IngestLimits::default())
        .expect("initial browser capture");
    let conv_id = r_web.conv_id.expect("conv_id");
    vault
        .set_conversation_favorite(&conv_id, true)
        .expect("favorite");

    // Official ChatGPT JSON export with matching conversation `id`
    let official_export = json!([
        {
            "id": conv_native_id,
            "title": "官方完整导出标题",
            "create_time": 1740000000.0,
            "update_time": 1740000100.0,
            "current_node": "m-2",
            "mapping": {
                "root": { "id": "root", "parent": null, "children": ["m-1"], "message": null },
                "m-1": {
                    "id": "m-1",
                    "parent": "root",
                    "children": ["m-2"],
                    "message": {
                        "id": "m-1",
                        "author": { "role": "user" },
                        "create_time": 1740000001.0,
                        "content": { "content_type": "text", "parts": ["你好，先测试浏览器抓取。"] }
                    }
                },
                "m-2": {
                    "id": "m-2",
                    "parent": "m-1",
                    "children": [],
                    "message": {
                        "id": "m-2",
                        "author": { "role": "assistant" },
                        "create_time": 1740000005.0,
                        "content": { "content_type": "text", "parts": ["已收到，随后会用官方导出补全。"] }
                    }
                }
            }
        }
    ]);
    let official_path = tmp.path().join("conversations.json");
    std::fs::write(
        &official_path,
        serde_json::to_vec(&official_export).unwrap(),
    )
    .expect("write official export");

    let r_off = vault
        .ingest_file(&official_path, &FileImportOptions::for_scope(&scope.id))
        .expect("ingest official export");
    assert_eq!(r_off.inserted_conversations, 0);
    assert_eq!(r_off.updated_conversations, 1);

    let ro = open_ro(&vault_dir);
    let comp_after_official: String = ro
        .query_row(
            "SELECT completeness FROM conversations WHERE id = ?1",
            [&conv_id],
            |r| r.get(0),
        )
        .expect("completeness");
    assert_eq!(comp_after_official, "full");

    // Re-capturing partial browser snapshot afterwards MUST NEVER downgrade `full` back to `partial`!
    let web_payload_later = build_chatgpt_capture_json(
        "88888888-8888-4888-8888-888888888888",
        conv_native_id,
        &url,
        "浏览器再次抓取",
        1_740_000_200_000,
        json!([
            {
                "native_id": "m-1",
                "position": 0,
                "role": "user",
                "blocks": [{ "kind": "markdown", "body": "你好，先测试浏览器抓取。" }]
            },
            {
                "native_id": "m-2",
                "position": 1,
                "role": "assistant",
                "blocks": [{ "kind": "markdown", "body": "已收到，随后会用官方导出补全。" }]
            }
        ]),
    );
    vault
        .ingest_web_capture(&web_payload_later, &scope.id, &IngestLimits::default())
        .expect("later partial capture");

    let comp_final: String = ro
        .query_row(
            "SELECT completeness FROM conversations WHERE id = ?1",
            [&conv_id],
            |r| r.get(0),
        )
        .expect("final completeness");
    assert_eq!(
        comp_final, "full",
        "partial capture must never downgrade full"
    );

    let total_convs = vault
        .list_conversations(&ConversationListRequest::default())
        .unwrap()
        .total_count;
    assert_eq!(total_convs, 1);
}

#[test]
fn chatgpt_web_capture_fallback_json_file_imports_via_preview_and_commit_with_fast_skip() {
    let tmp = TempDir::new().expect("tempdir");
    let vault_dir = tmp.path().join("vault");
    let mut vault = Vault::open(&vault_dir).expect("open vault");
    let scope = vault
        .create_account_scope("chatgpt", "降级下载导入空间", None)
        .expect("scope");

    let fallback_json = build_chatgpt_capture_json(
        "99999999-9999-4999-8999-999999999999",
        "67a00000-0000-4000-8000-000000000088",
        "https://chatgpt.com/g/g-custom123/c/67a00000-0000-4000-8000-000000000088?ref=nav",
        "降级手动导出测试",
        1_740_000_050_000,
        json!([
            {
                "native_id": "fb-1",
                "position": 0,
                "role": "user",
                "blocks": [{ "kind": "markdown", "body": "桌面端未启动时如何降级归档？" }]
            },
            {
                "native_id": "fb-2",
                "position": 1,
                "role": "assistant",
                "blocks": [{ "kind": "markdown", "body": "用户点击下载单个 JSON 文件，再手动拖入桌面端导入，绝不后台静默落盘。" }]
            }
        ]),
    );
    let fb_path = tmp.path().join("chatquarry-chatgpt-fallback.json");
    std::fs::write(&fb_path, &fallback_json).expect("write fallback file");

    let opts = FileImportOptions::for_scope(&scope.id);
    let preview = vault
        .preview_file_import(&fb_path, &opts)
        .expect("preview fallback json");
    assert_eq!(preview.detected_platform, "chatgpt");
    assert_eq!(preview.source_kind, "browser_extension_capture");
    assert_eq!(preview.conversation_count, 1);
    assert_eq!(preview.message_count, 2);
    assert!(!preview.scope_conflict);
    let disc = preview
        .disclosure
        .as_ref()
        .expect("experimental disclosure");
    assert_eq!(disc.evidence, "synthetic_only");
    assert!(!disc.real_export_verified);

    let mut commit_opts = FileImportOptions::for_scope(&scope.id);
    commit_opts.expected_source_sha256 = Some(preview.source_sha256.clone());
    let rep1 = vault
        .ingest_file(&fb_path, &commit_opts)
        .expect("commit fallback json");
    assert_eq!(rep1.inserted_conversations, 1);
    assert_eq!(rep1.inserted_messages, 2);
    assert!(!rep1.fast_skipped);

    // Searchable immediately via Chinese 2-char word
    let hits = vault
        .search(&SearchQuery::simple("降级"))
        .expect("search 降级");
    assert_eq!(hits.total_conversations, 1);

    // Re-importing the exact same fallback JSON file triggers fast_skip with 0 duplicates
    let rep2 = vault
        .ingest_file(&fb_path, &FileImportOptions::for_scope(&scope.id))
        .expect("re-import fallback json");
    assert!(rep2.fast_skipped);
    assert_eq!(rep2.inserted_conversations, 0);

    // Unknown generic JSON object must still be cleanly rejected as UnsupportedFormat
    let unknown_path = tmp.path().join("unknown_obj.json");
    std::fs::write(&unknown_path, br#"{"hello":"world"}"#).expect("write unknown");
    let err = vault
        .preview_file_import(&unknown_path, &opts)
        .expect_err("unknown object json must fail");
    assert!(matches!(err, CoreError::UnsupportedFormat(_)));
}

#[test]
fn chatgpt_web_capture_fail_closed_validation() {
    let tmp = TempDir::new().expect("tempdir");
    let vault_dir = tmp.path().join("vault");
    let mut vault = Vault::open(&vault_dir).expect("open vault");
    let scope = vault
        .create_account_scope("chatgpt", "校验测试", None)
        .expect("scope");
    let limits = IngestLimits::default();

    let valid_msgs = json!([
        { "native_id": "m1", "position": 0, "role": "user", "blocks": [{ "kind": "markdown", "body": "有效正文" }] }
    ]);

    let bad_cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "generic_placeholder_title",
            build_chatgpt_capture_json(
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
                "conv-1",
                "https://chatgpt.com/c/conv-1",
                "ChatGPT",
                1_740_000_000_000,
                valid_msgs.clone(),
            ),
        ),
        (
            "empty_title",
            build_chatgpt_capture_json(
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa2",
                "conv-1",
                "https://chatgpt.com/c/conv-1",
                "   ",
                1_740_000_000_000,
                valid_msgs.clone(),
            ),
        ),
        (
            "empty_messages",
            build_chatgpt_capture_json(
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa3",
                "conv-1",
                "https://chatgpt.com/c/conv-1",
                "正常标题",
                1_740_000_000_000,
                json!([]),
            ),
        ),
        (
            "whitespace_only_message_body",
            build_chatgpt_capture_json(
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa4",
                "conv-1",
                "https://chatgpt.com/c/conv-1",
                "正常标题",
                1_740_000_000_000,
                json!([{ "native_id": "m1", "position": 0, "role": "user", "blocks": [{ "kind": "markdown", "body": "   \n\t " }] }]),
            ),
        ),
        (
            "unknown_role",
            build_chatgpt_capture_json(
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa5",
                "conv-1",
                "https://chatgpt.com/c/conv-1",
                "正常标题",
                1_740_000_000_000,
                json!([{ "native_id": "m1", "position": 0, "role": "unknown_dom_role", "blocks": [{ "kind": "markdown", "body": "正文" }] }]),
            ),
        ),
        (
            "duplicate_message_native_id",
            build_chatgpt_capture_json(
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa6",
                "conv-1",
                "https://chatgpt.com/c/conv-1",
                "正常标题",
                1_740_000_000_000,
                json!([
                    { "native_id": "dup-id", "position": 0, "role": "user", "blocks": [{ "kind": "markdown", "body": "A" }] },
                    { "native_id": "dup-id", "position": 1, "role": "assistant", "blocks": [{ "kind": "markdown", "body": "B" }] }
                ]),
            ),
        ),
        (
            "non_https_url",
            build_chatgpt_capture_json(
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa7",
                "conv-1",
                "http://chatgpt.com/c/conv-1",
                "正常标题",
                1_740_000_000_000,
                valid_msgs.clone(),
            ),
        ),
        (
            "blocked_share_route",
            build_chatgpt_capture_json(
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa8",
                "conv-1",
                "https://chatgpt.com/share/conv-1",
                "正常标题",
                1_740_000_000_000,
                valid_msgs.clone(),
            ),
        ),
        (
            "blocked_auth_route",
            build_chatgpt_capture_json(
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa9",
                "login",
                "https://chatgpt.com/auth/login",
                "正常标题",
                1_740_000_000_000,
                valid_msgs.clone(),
            ),
        ),
        (
            "mismatched_conv_id_vs_url",
            build_chatgpt_capture_json(
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaa10",
                "other-conv-id",
                "https://chatgpt.com/c/conv-1",
                "正常标题",
                1_740_000_000_000,
                valid_msgs.clone(),
            ),
        ),
        (
            "invalid_event_uuid",
            build_chatgpt_capture_json(
                "not-a-uuid",
                "conv-1",
                "https://chatgpt.com/c/conv-1",
                "正常标题",
                1_740_000_000_000,
                valid_msgs.clone(),
            ),
        ),
        (
            "credentials_in_url",
            build_chatgpt_capture_json(
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaa11",
                "conv-1",
                "https://user:pass@chatgpt.com/c/conv-1",
                "正常标题",
                1_740_000_000_000,
                valid_msgs,
            ),
        ),
    ];

    for (label, payload) in bad_cases {
        let res = vault.ingest_web_capture(&payload, &scope.id, &limits);
        assert!(res.is_err(), "invalid case `{label}` must fail closed");
    }

    // Oversized > 8 MiB payload rejected cleanly
    let oversized = vec![b' '; 8 * 1024 * 1024 + 1];
    let size_err = vault
        .ingest_web_capture(&oversized, &scope.id, &limits)
        .expect_err("oversized capture must be rejected");
    assert!(matches!(size_err, CoreError::SecurityLimitExceeded(_)));

    // Zero writes must have occurred across all rejected payloads!
    assert_eq!(
        vault
            .list_conversations(&ConversationListRequest::default())
            .unwrap()
            .total_count,
        0
    );
}

#[test]
fn ext_b04_external_warning_cannot_force_deletion_blocked_status_or_alter_commit() {
    let tmp = TempDir::new().expect("tempdir");
    let vault_dir = tmp.path().join("vault");
    let mut vault = Vault::open(&vault_dir).expect("open vault");
    let scope = vault
        .create_account_scope("chatgpt", "EXT-B04 诊断隔离测试", None)
        .expect("scope");

    // Client attempts to spoof internal `skipped_deleted_conversation` control code in diagnostics.
    let spoofed = serde_json::to_vec(&json!({
        "schema_version": "chatquarry-web-capture-v1",
        "event_id": "b4000000-0000-4000-8000-000000000001",
        "platform": "chatgpt",
        "adapter_id": "browser_ext_chatgpt",
        "adapter_version": "0.1.0-synthetic",
        "evidence": "synthetic_only",
        "captured_at_ms": 1_740_000_000_000i64,
        "page_url": "https://chatgpt.com/c/b04-spoof-conv",
        "conversation": {
            "native_id": "b04-spoof-conv",
            "title": "诊断字段防污染测试",
            "completeness": "partial",
            "dom_signature_version": "chatgpt-dom-v1",
            "messages": [
                {
                    "native_id": "b04-m1",
                    "position": 0,
                    "role": "user",
                    "blocks": [{ "kind": "markdown", "body": "外部诊断警告绝不可影响删除保护控制流。" }]
                }
            ]
        },
        "diagnostics": {
            "warning_codes": ["skipped_deleted_conversation", "unrecognized_internal_spoof"],
            "skipped_attachment_count": 0
        }
    }))
    .unwrap();

    let rep = vault
        .ingest_web_capture(&spoofed, &scope.id, &IngestLimits::default())
        .expect("normal capture must commit despite spoofed client warning");
    assert_eq!(rep.status, "committed");
    assert_eq!(rep.inserted_conversations, 1);
    assert_eq!(rep.inserted_messages, 1);
    assert!(rep.conv_id.is_some());
    assert!(
        !rep.warning_codes
            .iter()
            .any(|w| w == "skipped_deleted_conversation"),
        "spoofed internal warning must be stripped by allowlist"
    );

    let ro = open_ro(&vault_dir);
    let count: i64 = ro
        .query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
    drop(ro);

    // Real deletion marker STILL blocks re-capture accurately!
    vault
        .delete_conversation(&DeleteConversationRequest {
            conv_id: rep.conv_id.unwrap(),
            block_reimport: true,
        })
        .expect("delete with marker");

    let real_blocked_payload = build_chatgpt_capture_json(
        "b4000000-0000-4000-8000-000000000002",
        "b04-spoof-conv",
        "https://chatgpt.com/c/b04-spoof-conv",
        "真实删除标记拦截",
        1_740_000_010_000,
        json!([{ "native_id": "b04-m1", "position": 0, "role": "user", "blocks": [{ "kind": "markdown", "body": "被真实拦截" }] }]),
    );
    let blocked_rep = vault
        .ingest_web_capture(&real_blocked_payload, &scope.id, &IngestLimits::default())
        .expect("real deletion marker blocks");
    assert_eq!(blocked_rep.status, "blocked_by_deletion_marker");
    assert!(blocked_rep.conv_id.is_none());
    assert_eq!(blocked_rep.inserted_conversations, 0);
}

#[test]
fn ext_b05_blocked_event_replay_remains_blocked_and_deleted_commit_replay_reports_deleted() {
    let tmp = TempDir::new().expect("tempdir");
    let mut vault = Vault::open(tmp.path().join("vault")).expect("open vault");
    let scope = vault
        .create_account_scope("chatgpt", "EXT-B05 重放语义测试", None)
        .expect("scope");

    let conv_native = "b05-replay-conv";
    let url = format!("https://chatgpt.com/c/{conv_native}");
    let msgs = json!([
        { "native_id": "b05-m1", "position": 0, "role": "user", "blocks": [{ "kind": "markdown", "body": "测试重放一致性" }] }
    ]);

    // 1. Commit event E1 -> replay E1 -> delete conv -> replay E1 MUST report duplicate_event_deleted!
    let ev1 = build_chatgpt_capture_json(
        "b5000000-0000-4000-8000-000000000001",
        conv_native,
        &url,
        "重放测试会话",
        1_740_000_000_000,
        msgs.clone(),
    );
    let r1 = vault
        .ingest_web_capture(&ev1, &scope.id, &IngestLimits::default())
        .expect("initial commit");
    assert_eq!(r1.status, "committed");
    let cid = r1.conv_id.clone().expect("conv_id");

    let r1_dup = vault
        .ingest_web_capture(&ev1, &scope.id, &IngestLimits::default())
        .expect("replay while present");
    assert_eq!(r1_dup.status, "duplicate_event");
    assert_eq!(r1_dup.conv_id.as_deref(), Some(cid.as_str()));

    vault
        .delete_conversation(&DeleteConversationRequest {
            conv_id: cid,
            block_reimport: true,
        })
        .expect("delete with block_reimport");

    let r1_after_del = vault
        .ingest_web_capture(&ev1, &scope.id, &IngestLimits::default())
        .expect("replay after deletion");
    assert_eq!(r1_after_del.status, "duplicate_event_deleted");
    assert!(r1_after_del.conv_id.is_none());
    assert!(r1_after_del
        .warning_codes
        .iter()
        .any(|w| w == "previously_saved_conversation_now_deleted"));

    // 2. New event E2 blocked by deletion marker -> replaying E2 MUST STILL return blocked_by_deletion_marker!
    let ev2 = build_chatgpt_capture_json(
        "b5000000-0000-4000-8000-000000000002",
        conv_native,
        &url,
        "被阻止的事件",
        1_740_000_010_000,
        msgs,
    );
    let r2_first = vault
        .ingest_web_capture(&ev2, &scope.id, &IngestLimits::default())
        .expect("first blocked attempt");
    assert_eq!(r2_first.status, "blocked_by_deletion_marker");
    assert!(r2_first.conv_id.is_none());

    let r2_replay = vault
        .ingest_web_capture(&ev2, &scope.id, &IngestLimits::default())
        .expect("replayed blocked attempt");
    assert_eq!(
        r2_replay.status, "blocked_by_deletion_marker",
        "replaying a blocked event MUST never claim duplicate_event / saved"
    );
    assert!(r2_replay.conv_id.is_none());
    assert_eq!(
        vault
            .list_conversations(&ConversationListRequest::default())
            .unwrap()
            .total_count,
        0
    );
}

#[test]
fn ext_b07_b10_n09_n10_outer_event_binding_single_domain_and_strict_schema() {
    let tmp = TempDir::new().expect("tempdir");
    let mut vault = Vault::open(tmp.path().join("vault")).expect("open vault");
    let scope = vault
        .create_account_scope("chatgpt", "严格校验测试", None)
        .expect("scope");
    let limits = IngestLimits::default();

    let good = build_chatgpt_capture_json(
        "b7000000-0000-4000-8000-000000000001",
        "b07-conv",
        "https://chatgpt.com/c/b07-conv",
        "外层绑定测试",
        1_740_000_000_000,
        json!([{ "native_id": "m1", "position": 0, "role": "user", "blocks": [{ "kind": "markdown", "body": "正文" }] }]),
    );

    // EXT-B07: outer transport event_id != inner event_id -> EventIdMismatch!
    let mismatch = vault
        .ingest_web_capture_with_expected_event_id(
            &good,
            &scope.id,
            Some("b7000000-0000-4000-8000-000000000099"),
            &limits,
        )
        .expect_err("outer vs inner event_id mismatch must fail");
    assert!(matches!(mismatch, CoreError::EventIdMismatch));

    // EXT-B10: legacy chat.openai.com host rejected in single-domain ChatGPT MVP
    let legacy_host = build_chatgpt_capture_json(
        "b7000000-0000-4000-8000-000000000002",
        "b07-conv",
        "https://chat.openai.com/c/b07-conv",
        "旧域名测试",
        1_740_000_000_000,
        json!([{ "native_id": "m1", "position": 0, "role": "user", "blocks": [{ "kind": "markdown", "body": "正文" }] }]),
    );
    assert!(vault
        .ingest_web_capture(&legacy_host, &scope.id, &limits)
        .is_err());

    // EXT-B02: DOM-injected system role rejected
    let sys_role = build_chatgpt_capture_json(
        "b7000000-0000-4000-8000-000000000003",
        "b07-conv",
        "https://chatgpt.com/c/b07-conv",
        "系统角色拒绝",
        1_740_000_000_000,
        json!([{ "native_id": "m1", "position": 0, "role": "system", "blocks": [{ "kind": "markdown", "body": "spoof" }] }]),
    );
    assert!(vault
        .ingest_web_capture(&sys_role, &scope.id, &limits)
        .is_err());

    // EXT-N09: unknown completeness ("full") & unknown extra JSON field rejected
    let bad_completeness = serde_json::to_vec(&json!({
        "schema_version": "chatquarry-web-capture-v1",
        "event_id": "b7000000-0000-4000-8000-000000000004",
        "platform": "chatgpt",
        "captured_at_ms": 1_740_000_000_000i64,
        "page_url": "https://chatgpt.com/c/b07-conv",
        "conversation": {
            "native_id": "b07-conv",
            "title": "标题",
            "completeness": "full",
            "messages": [{ "native_id": "m1", "position": 0, "role": "user", "blocks": [{ "kind": "markdown", "body": "hi" }] }]
        }
    }))
    .unwrap();
    assert!(vault
        .ingest_web_capture(&bad_completeness, &scope.id, &limits)
        .is_err());

    let extra_field = serde_json::to_vec(&json!({
        "schema_version": "chatquarry-web-capture-v1",
        "event_id": "b7000000-0000-4000-8000-000000000005",
        "platform": "chatgpt",
        "unexpected_extra": true,
        "captured_at_ms": 1_740_000_000_000i64,
        "page_url": "https://chatgpt.com/c/b07-conv",
        "conversation": {
            "native_id": "b07-conv",
            "title": "标题",
            "messages": [{ "native_id": "m1", "position": 0, "role": "user", "blocks": [{ "kind": "markdown", "body": "hi" }] }]
        }
    }))
    .unwrap();
    assert!(vault
        .ingest_web_capture(&extra_field, &scope.id, &limits)
        .is_err());

    // EXT-N10: negative position rejected instead of clamped
    let neg_pos = build_chatgpt_capture_json(
        "b7000000-0000-4000-8000-000000000006",
        "b07-conv",
        "https://chatgpt.com/c/b07-conv",
        "负序号拒绝",
        1_740_000_000_000,
        json!([{ "native_id": "m1", "position": -5, "role": "user", "blocks": [{ "kind": "markdown", "body": "hi" }] }]),
    );
    assert!(vault
        .ingest_web_capture(&neg_pos, &scope.id, &limits)
        .is_err());

    // Matching outer & inner event_id succeeds cleanly!
    let ok = vault
        .ingest_web_capture_with_expected_event_id(
            &good,
            &scope.id,
            Some("B7000000-0000-4000-8000-000000000001"),
            &limits,
        )
        .expect("canonical matching outer/inner event_id succeeds");
    assert_eq!(ok.status, "committed");
}
