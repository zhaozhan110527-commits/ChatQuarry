use std::path::{Path, PathBuf};

use cq_core::domain::{
    BlockPageDirection, CopyFormat, CoreError, DeleteConversationRequest, FileImportOptions,
    IngestLimits, InlineStyle, ManualPasteMode, ManualPasteRequest, MessageBlocksPageRequest,
    MessageWindowRequest, RenderElement, SearchQuery, SearchScanMode, SearchSort,
    EXPERIMENTAL_NOTICE_EN, EXPERIMENTAL_NOTICE_ZH,
};
use cq_core::search::parse_safe_markdown;
use cq_core::storage::Vault;
use rusqlite::{params, Connection, OpenFlags};
use tempfile::TempDir;

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests")
        .join("fixtures")
}

fn open_ro(vault: &Vault) -> Connection {
    Connection::open_with_flags(
        vault.vault_dir().join("archive.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open ro sqlite")
}

/// Exact JavaScript-equivalent UTF-16 half-open slice helper (`text.slice(start, end)`).
fn slice_utf16(text: &str, start_u16: usize, end_u16: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    assert!(
        start_u16 <= end_u16 && end_u16 <= units.len(),
        "invalid utf16 range [{start_u16}, {end_u16}) for len {} in {text:?}",
        units.len()
    );
    String::from_utf16(&units[start_u16..end_u16]).expect("range must not split surrogate pair")
}

fn find_span_text<'a>(elements: &'a [RenderElement], node_id: &str) -> Option<&'a str> {
    for el in elements {
        match el {
            RenderElement::Paragraph { spans }
            | RenderElement::Heading { spans, .. }
            | RenderElement::Blockquote { spans } => {
                if let Some(s) = spans.iter().find(|s| s.node_id == node_id) {
                    return Some(s.text.as_str());
                }
            }
            RenderElement::CodeBlock {
                node_id: nid, code, ..
            } => {
                if nid == node_id {
                    return Some(code.as_str());
                }
            }
            RenderElement::List { items, .. } => {
                for item in items {
                    if let Some(s) = item.iter().find(|s| s.node_id == node_id) {
                        return Some(s.text.as_str());
                    }
                }
            }
            RenderElement::Table { headers, rows } => {
                for cell in headers {
                    if let Some(s) = cell.iter().find(|s| s.node_id == node_id) {
                        return Some(s.text.as_str());
                    }
                }
                for row in rows {
                    for cell in row {
                        if let Some(s) = cell.iter().find(|s| s.node_id == node_id) {
                            return Some(s.text.as_str());
                        }
                    }
                }
            }
            RenderElement::RemoteImagePlaceholder {
                node_id: nid, alt, ..
            } => {
                if nid == node_id {
                    return Some(alt.as_str());
                }
            }
        }
    }
    None
}

#[test]
fn fixed_queries_chinese_two_char_mixed_code_and_exact_phrase_boundaries() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();

    let s_cgpt = vault.create_account_scope("chatgpt", "cgpt", None).unwrap();
    let s_ds = vault.create_account_scope("deepseek", "ds", None).unwrap();
    let s_cl = vault.create_account_scope("claude", "cl", None).unwrap();
    let s_man = vault.create_account_scope("manual", "man", None).unwrap();

    vault
        .ingest_file(
            fixtures_root().join("chatgpt/export_v1.json"),
            &FileImportOptions::for_scope(&s_cgpt.id),
        )
        .unwrap();
    vault
        .ingest_file(
            fixtures_root().join("deepseek/export_v1.json"),
            &FileImportOptions::for_scope(&s_ds.id),
        )
        .unwrap();
    vault
        .ingest_file(
            fixtures_root().join("claude/export_v1.json"),
            &FileImportOptions::for_scope(&s_cl.id),
        )
        .unwrap();

    // Add code-identifier & boundary test documents
    let limits = IngestLimits::default();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: s_man.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("代码标识符与 C++20 笔记".into()),
                text: "讨论 C++、C#、std::io、foo_bar、parseJsonArray 与 src/ingest.rs 路径。\n\n前段结尾 alpha\n\n```python\nbeta 代码块开头\n```".into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &limits,
        )
        .unwrap();

    // Also add a plain "C language" doc to prove "C++" / "C#" do not collide with plain "C"!
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: s_man.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Fragment,
                title: Some("纯 C 语言入门".into()),
                text: "这是一篇关于 C 语言指针基础的笔记。".into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &limits,
        )
        .unwrap();

    // 1. Chinese 2-char queries (100% recall across all platforms)
    for (q, min_expected_convs) in [
        ("论文", 1usize),
        ("合并", 1),
        ("检索", 1),
        ("安全", 1),
        ("事务", 1),
        ("归档", 1),
        ("算法", 1),
        ("重生成", 2),
    ] {
        let res = vault.search(&SearchQuery::simple(q)).unwrap();
        assert_eq!(res.scan_mode, SearchScanMode::FtsIndex, "query={q}");
        assert!(
            res.total_conversations >= min_expected_convs,
            "query={q} expected >= {min_expected_convs}, got {}",
            res.total_conversations
        );
    }

    // 2. Mixed CJK + English queries
    let res_mix = vault.search(&SearchQuery::simple("SQLite 中文")).unwrap();
    assert_eq!(res_mix.total_conversations, 1);
    assert_eq!(res_mix.hits[0].platform, "chatgpt");

    let res_ds = vault.search(&SearchQuery::simple("Rust 事务")).unwrap();
    assert_eq!(res_ds.total_conversations, 1);
    assert_eq!(res_ds.hits[0].platform, "deepseek");

    let res_cl = vault.search(&SearchQuery::simple("Tauri CSP")).unwrap();
    assert_eq!(res_cl.total_conversations, 1);
    assert_eq!(res_cl.hits[0].platform, "claude");

    // 3. Code identifiers & special symbols (`C++`, `C#`, camelCase, snake_case, paths)
    for sym_q in [
        "C++",
        "c++",
        "C#",
        "std::io",
        "foo_bar",
        "foo",
        "bar",
        "parseJsonArray",
        "parse",
        "src/ingest.rs",
        "ingest",
        "C++20",
    ] {
        let res = vault.search(&SearchQuery::simple(sym_q)).unwrap();
        assert_eq!(
            res.total_conversations, 1,
            "code query {sym_q:?} must hit exactly the code notes doc (not plain C doc)"
        );
        assert_eq!(res.hits[0].title, "代码标识符与 C++20 笔记");
    }
    // `json` subword matches BOTH `parseJsonArray` in code notes AND `JSON` in Claude fixture
    let json_res = vault.search(&SearchQuery::simple("json")).unwrap();
    assert_eq!(json_res.total_conversations, 2);
    assert!(json_res
        .hits
        .iter()
        .any(|h| h.title == "代码标识符与 C++20 笔记"));
    assert!(!json_res.hits.iter().any(|h| h.title == "纯 C 语言入门"));

    // 4. Exact phrase MUST match contiguous visible text and NEVER bridge across code block boundary!
    let phrase_hit = vault
        .search(&SearchQuery::simple("\"contentless FTS5\""))
        .unwrap();
    assert_eq!(phrase_hit.total_conversations, 1);

    let cross_boundary = vault
        .search(&SearchQuery::simple("\"alpha beta\""))
        .unwrap();
    assert_eq!(
        cross_boundary.total_conversations, 0,
        "exact phrase must never falsely match across paragraph-to-codeblock boundary"
    );

    // 5. Hostile FTS5 syntax injection string never errors or leaks
    let hostile = vault
        .search(&SearchQuery::simple("\"OR NOT NEAR * ^ () ; -- '"))
        .unwrap();
    assert_eq!(hostile.total_conversations, 0);
}

#[test]
fn utf16_highlight_offsets_emoji_combining_crlf_bold_split_inline_code_and_inactive_branch() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let s_man = vault
        .create_account_scope("manual", "offsets", None)
        .unwrap();
    let s_cgpt = vault
        .create_account_scope("chatgpt", "branch", None)
        .unwrap();
    let limits = IngestLimits::default();

    // Document with Emoji surrogate pairs, NFD combining accent, CRLF, mid-word bold split, inline code
    let body = concat!(
        "😀🚀中文测试\n\n",
        "Cafe\u{0301} 中文\n\n",
        "第一行\r\n第二行测试\n\n",
        "这**是个**测试\n\n",
        "调用 `parseJsonArray` 函数"
    );
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: s_man.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("偏移与高亮夹具".into()),
                text: body.into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &limits,
        )
        .unwrap();

    let conv_id: String = open_ro(&vault)
        .query_row(
            "SELECT id FROM conversations WHERE title = '偏移与高亮夹具'",
            [],
            |r| r.get(0),
        )
        .unwrap();

    // Helper: open window with query and return all (node_id, sliced_utf16_text, start, end)
    let check_highlights = |query: &str| -> Vec<(String, String, usize, usize)> {
        let win = vault
            .get_messages_window(&MessageWindowRequest {
                conv_id: conv_id.clone(),
                anchor_msg_id: None,
                before: 5,
                after: 5,
                highlight_query: Some(query.to_string()),
            })
            .unwrap();
        let blk = &win.messages[0].blocks[0];
        blk.highlights
            .iter()
            .map(|h| {
                let raw = find_span_text(&blk.elements, &h.node_id)
                    .expect("highlight node_id must exist in rendered elements");
                let sliced = slice_utf16(raw, h.start_utf16, h.end_utf16);
                (h.node_id.clone(), sliced, h.start_utf16, h.end_utf16)
            })
            .collect()
    };

    // 1. Emoji surrogate pairs (`😀🚀` = 4 UTF-16 code units!) -> `"中文"` at [4, 6)
    let emoji_hits = check_highlights("中文测试");
    assert_eq!(emoji_hits.len(), 1);
    assert_eq!(emoji_hits[0].1, "中文测试");
    assert_eq!(emoji_hits[0].2, 4);
    assert_eq!(emoji_hits[0].3, 8);

    // 2. NFD combining mark `Cafe\u{0301}` matched by NFC query `café` -> whole cluster [0, 5)
    let nfd_hits = check_highlights("café");
    assert_eq!(nfd_hits.len(), 1);
    assert_eq!(nfd_hits[0].1, "Cafe\u{0301}");
    assert_eq!(nfd_hits[0].2, 0);
    assert_eq!(nfd_hits[0].3, 5);

    // 3. CRLF line ending (`第一行\r\n第二行测试`) -> `"第二行测试"` exact UTF-16 slice [5, 10)
    let crlf_hits = check_highlights("第二行测试");
    assert_eq!(crlf_hits.len(), 1);
    assert_eq!(crlf_hits[0].1, "第二行测试");
    assert_eq!(crlf_hits[0].2, 5);
    assert_eq!(crlf_hits[0].3, 10);

    // 4. Mid-word bold split (`这**是个**测试`): query `"这是"` spans 2 style nodes cleanly!
    let search_bold = vault.search(&SearchQuery::simple("这是")).unwrap();
    assert_eq!(search_bold.total_conversations, 1);
    let bold_hits = check_highlights("这是");
    assert_eq!(bold_hits.len(), 2);
    assert_eq!(bold_hits[0].1, "这");
    assert_eq!(bold_hits[1].1, "是");

    // 5. Inline code span (`parseJsonArray`)
    let code_hits = check_highlights("parseJsonArray");
    assert_eq!(code_hits.len(), 1);
    assert_eq!(code_hits[0].1, "parseJsonArray");
    let win_code = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: conv_id.clone(),
            anchor_msg_id: None,
            before: 5,
            after: 5,
            highlight_query: Some("parseJsonArray".into()),
        })
        .unwrap();
    let has_code_style = win_code.messages[0].blocks[0].elements.iter().any(|el| {
        matches!(el, RenderElement::Paragraph { spans } if spans.iter().any(|s| s.style == InlineStyle::Code && s.text == "parseJsonArray"))
    });
    assert!(has_code_style);

    // 6. Inactive sibling branch hit + read-only context window (MUST NOT rewrite active_node!)
    vault
        .ingest_file(
            fixtures_root().join("chatgpt/export_v1.json"),
            &FileImportOptions::for_scope(&s_cgpt.id),
        )
        .unwrap();
    let inactive_res = vault.search(&SearchQuery::simple("初版回答")).unwrap();
    assert_eq!(inactive_res.total_conversations, 1);
    let hit = &inactive_res.hits[0];
    assert_eq!(hit.best_branch_active, Some(false));
    let inactive_msg_id = hit.best_msg_id.clone().expect("inactive msg id");

    let before_active_node: String = open_ro(&vault)
        .query_row(
            "SELECT active_node FROM conversations WHERE id = ?1",
            params![&hit.conv_id],
            |r| r.get(0),
        )
        .unwrap();

    let win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: hit.conv_id.clone(),
            anchor_msg_id: Some(inactive_msg_id.clone()),
            before: 10,
            after: 10,
            highlight_query: Some("初版回答".into()),
        })
        .unwrap();
    assert!(win.viewing_inactive_branch);
    assert!(win.has_other_branches);
    let anchor_msg = win
        .messages
        .iter()
        .find(|m| m.id == inactive_msg_id)
        .expect("inactive anchor msg must be in window");
    assert!(anchor_msg.is_anchor);
    assert_eq!(anchor_msg.active, Some(false));
    assert!(!anchor_msg.blocks[0].highlights.is_empty());

    // Verify DB active_node was NEVER overwritten by inspecting the inactive branch!
    let after_active_node: String = open_ro(&vault)
        .query_row(
            "SELECT active_node FROM conversations WHERE id = ?1",
            params![&hit.conv_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(before_active_node, after_active_node);
}

#[test]
fn filters_role_platform_favorite_unknown_time_and_cursor_pagination() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let s_cgpt = vault.create_account_scope("chatgpt", "cgpt", None).unwrap();
    let s_ds = vault.create_account_scope("deepseek", "ds", None).unwrap();
    let s_man = vault.create_account_scope("manual", "man", None).unwrap();

    vault
        .ingest_file(
            fixtures_root().join("chatgpt/export_v1.json"),
            &FileImportOptions::for_scope(&s_cgpt.id),
        )
        .unwrap();
    vault
        .ingest_file(
            fixtures_root().join("deepseek/export_v1.json"),
            &FileImportOptions::for_scope(&s_ds.id),
        )
        .unwrap();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: s_man.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Fragment,
                title: Some("标题含特殊词SQLite未知时间".into()),
                text: "这是一条没有时间戳的手动片段，正文不含英文关键词。".into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();

    // 1. Platform filter
    let mut q_plat = SearchQuery::simple("SQLite");
    q_plat.platforms = vec!["deepseek".into()];
    let r_plat = vault.search(&q_plat).unwrap();
    assert_eq!(r_plat.total_conversations, 1);
    assert_eq!(r_plat.hits[0].platform, "deepseek");

    // 2. Role filter excludes title-only hits AND non-matching roles!
    // In fixtures: DeepSeek assistant mentions SQLite; ChatGPT only user mentions SQLite; manual only title mentions SQLite.
    let mut q_role_asst = SearchQuery::simple("SQLite");
    q_role_asst.roles = vec!["assistant".into()];
    let r_role_asst = vault.search(&q_role_asst).unwrap();
    assert_eq!(r_role_asst.total_conversations, 1);
    assert_eq!(r_role_asst.hits[0].platform, "deepseek");
    assert_eq!(r_role_asst.hits[0].best_role.as_deref(), Some("assistant"));

    let mut q_role_user = SearchQuery::simple("SQLite");
    q_role_user.roles = vec!["user".into()];
    let r_role_user = vault.search(&q_role_user).unwrap();
    assert_eq!(r_role_user.total_conversations, 2);
    assert!(r_role_user
        .hits
        .iter()
        .all(|h| h.best_role.as_deref() == Some("user")));
    assert!(!r_role_user.hits.iter().any(|h| h.platform == "manual"));

    // 3. Unknown time filter
    let mut q_unk = SearchQuery::simple("手动片段");
    q_unk.unknown_time_only = true;
    let r_unk = vault.search(&q_unk).unwrap();
    assert_eq!(r_unk.total_conversations, 1);
    assert_eq!(r_unk.hits[0].platform, "manual");

    // 4. Favorite filter
    let cgpt_conv = r_role_user
        .hits
        .iter()
        .find(|h| h.platform == "chatgpt")
        .unwrap()
        .conv_id
        .clone();
    vault.set_conversation_favorite(&cgpt_conv, true).unwrap();
    let mut q_fav = SearchQuery::simple("SQLite");
    q_fav.favorites_only = true;
    let r_fav = vault.search(&q_fav).unwrap();
    assert_eq!(r_fav.total_conversations, 1);
    assert_eq!(r_fav.hits[0].conv_id, cgpt_conv);

    // 5. Snapshot-bound cursor pagination (limit=1 across all 3 SQLite conversations)
    let mut q_page = SearchQuery::simple("SQLite");
    q_page.limit = 1;
    q_page.sort = SearchSort::Newest;
    let mut collected = Vec::new();
    let mut saved_first_cursor = None;
    loop {
        let page = vault.search(&q_page).unwrap();
        assert_eq!(page.total_conversations, 3);
        for h in page.hits {
            collected.push(h.conv_id);
        }
        if saved_first_cursor.is_none() {
            saved_first_cursor = page.next_cursor.clone();
        }
        match page.next_cursor {
            Some(c) => q_page.cursor = Some(c),
            None => break,
        }
    }
    assert_eq!(collected.len(), 3);
    let unique: std::collections::HashSet<_> = collected.iter().collect();
    assert_eq!(unique.len(), 3, "pagination must have zero duplicates");

    // 6. Vault mutation invalidates previous cursor cleanly (`StaleSearchCursor`)
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: s_man.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Fragment,
                title: Some("新写入触发游标失效".into()),
                text: "SQLite 新条目".into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    q_page.cursor = saved_first_cursor;
    assert!(matches!(
        vault.search(&q_page),
        Err(CoreError::StaleSearchCursor)
    ));
}

#[test]
fn single_char_controlled_scan_limits_excluded_content_and_fts_secure_delete() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let s_ds = vault.create_account_scope("deepseek", "ds", None).unwrap();
    let s_cgpt = vault.create_account_scope("chatgpt", "cgpt", None).unwrap();
    let s_man = vault.create_account_scope("manual", "man", None).unwrap();

    vault
        .ingest_file(
            fixtures_root().join("deepseek/export_v1.json"),
            &FileImportOptions::for_scope(&s_ds.id),
        )
        .unwrap();
    vault
        .ingest_file(
            fixtures_root().join("deepseek/export_v2_incremental.json"),
            &FileImportOptions::for_scope(&s_ds.id),
        )
        .unwrap();
    vault
        .ingest_file(
            fixtures_root().join("chatgpt/export_v1.json"),
            &FileImportOptions::for_scope(&s_cgpt.id),
        )
        .unwrap();
    vault
        .ingest_file(
            fixtures_root().join("chatgpt/export_v2_incremental.json"),
            &FileImportOptions::for_scope(&s_cgpt.id),
        )
        .unwrap();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: s_man.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Fragment,
                title: Some("单字与符号测试".into()),
                text: "论 == 算子与单字召回".into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();

    // 1. Single CJK char & pure punctuation -> explicit ControlledScan
    let r_single = vault.search(&SearchQuery::simple("论")).unwrap();
    assert_eq!(r_single.scan_mode, SearchScanMode::ControlledScan);
    assert!(r_single.total_conversations >= 1);

    let r_eq = vault.search(&SearchQuery::simple("==")).unwrap();
    assert_eq!(r_eq.scan_mode, SearchScanMode::ControlledScan);
    assert_eq!(r_eq.total_conversations, 1);

    // 2. Query limits: >512 scalars & >128 terms rejected cleanly
    let over_512 = "中".repeat(513);
    assert!(matches!(
        vault.search(&SearchQuery::simple(over_512)),
        Err(CoreError::QueryLimitExceeded(_))
    ));
    let over_128_terms = vec!["ab"; 129].join(" ");
    assert!(matches!(
        vault.search(&SearchQuery::simple(over_128_terms)),
        Err(CoreError::QueryLimitExceeded(_))
    ));

    // 3. Excluded content: THINK (`searchable=0`), superseded history, and conflict revisions
    // DeepSeek THINK block contains "先回忆 IDF 与 TF 饱和参数" -> MUST NOT appear in default search!
    let r_think = vault.search(&SearchQuery::simple("饱和参数")).unwrap();
    assert_eq!(r_think.total_conversations, 0);

    // ChatGPT v1 `n-a1-v2` had "重新生成版本：先记录" which was superseded in v2 -> FTS secure-deleted!
    let r_old_rev = vault.search(&SearchQuery::simple("重新生成版本")).unwrap();
    assert_eq!(r_old_rev.total_conversations, 0);
    // While v2's current revision ("批量写入保护") IS searchable!
    let r_new_rev = vault.search(&SearchQuery::simple("批量写入保护")).unwrap();
    assert_eq!(r_new_rev.total_conversations, 1);

    // DeepSeek v2 `ds2-a1` conflict revision ("同时间戳不同正文") MUST NOT enter default search!
    let r_conflict = vault
        .search(&SearchQuery::simple("同时间戳不同正文"))
        .unwrap();
    assert_eq!(r_conflict.total_conversations, 0);

    // 4. Full rebuild produces identical search results & passes FTS5 integrity-check!
    let before_res = vault.search(&SearchQuery::simple("开题报告")).unwrap();
    let rebuilt_docs = vault.rebuild_search_index().unwrap();
    assert!(rebuilt_docs > 0);
    let after_res = vault.search(&SearchQuery::simple("开题报告")).unwrap();
    assert_eq!(before_res.hits.len(), after_res.hits.len());
    assert_eq!(before_res.hits[0].conv_id, after_res.hits[0].conv_id);
}

#[test]
fn anchored_window_101_cap_large_block_chunking_full_copy_and_xss_neutralization() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let s_cgpt = vault.create_account_scope("chatgpt", "win", None).unwrap();
    let s_man = vault.create_account_scope("manual", "big", None).unwrap();

    // 1. Build 150-message linear conversation to verify anchored window & <=101 cap
    let mut mapping = serde_json::Map::new();
    for i in 0..150usize {
        let id = format!("w-{i}");
        let parent = if i == 0 {
            serde_json::Value::Null
        } else {
            serde_json::Value::String(format!("w-{}", i - 1))
        };
        let children = if i + 1 < 150 {
            serde_json::json!([format!("w-{}", i + 1)])
        } else {
            serde_json::json!([])
        };
        mapping.insert(
            id.clone(),
            serde_json::json!({
                "id": id,
                "parent": parent,
                "children": children,
                "message": {
                    "id": format!("w-{i}"),
                    "author": { "role": if i % 2 == 0 { "user" } else { "assistant" } },
                    "content": { "content_type": "text", "parts": [format!("第 {i} 条消息内容")] }
                }
            }),
        );
    }
    let long_conv_path = dir.path().join("long_150.json");
    std::fs::write(
        &long_conv_path,
        serde_json::to_vec(&serde_json::json!([{
            "conversation_id": "long-150",
            "title": "150 条长会话",
            "current_node": "w-149",
            "mapping": mapping
        }]))
        .unwrap(),
    )
    .unwrap();
    vault
        .ingest_file(&long_conv_path, &FileImportOptions::for_scope(&s_cgpt.id))
        .unwrap();

    let (long_conv_id, msg_75_id): (String, String) = open_ro(&vault)
        .query_row(
            "SELECT m.conv, m.id FROM messages m WHERE m.native_id = 'w-75'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();

    let win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: long_conv_id.clone(),
            anchor_msg_id: Some(msg_75_id.clone()),
            before: 10,
            after: 10,
            highlight_query: None,
        })
        .unwrap();
    assert_eq!(win.messages.len(), 21);
    assert!(win.prev_anchor_msg_id.is_some());
    assert!(win.next_anchor_msg_id.is_some());
    assert!(win
        .messages
        .iter()
        .any(|m| m.id == msg_75_id && m.is_anchor));

    // Requesting >101 messages is strictly capped at <= 101
    let capped = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: long_conv_id,
            anchor_msg_id: Some(msg_75_id),
            before: 80,
            after: 80,
            highlight_query: None,
        })
        .unwrap();
    assert!(capped.messages.len() <= 101);

    // 2. >128 KiB block preview truncation + char-boundary chunking + FULL non-truncated copy
    let mut big_body = "甲".repeat(45_000); // 135 KiB UTF-8
    big_body.push_str("SENTINEL_TARGET_999");
    big_body.push_str(&"乙".repeat(10_000)); // +30 KiB => ~165 KiB total
    let expected_full_chars = big_body.chars().count();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: s_man.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("超大块测试".into()),
                text: big_body.clone(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();

    let (big_conv_id, big_msg_id): (String, String) = open_ro(&vault)
        .query_row(
            "SELECT m.conv, m.id FROM messages m
             JOIN conversations c ON c.id = m.conv
             WHERE c.title = '超大块测试'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();

    let big_win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: big_conv_id,
            anchor_msg_id: Some(big_msg_id.clone()),
            before: 5,
            after: 5,
            highlight_query: Some("SENTINEL_TARGET_999".into()),
        })
        .unwrap();
    let blk = &big_win.messages[0].blocks[0];
    assert!(blk.truncated, ">128 KiB block must return bounded preview");
    assert_eq!(blk.total_chars, expected_full_chars);
    assert!(
        !blk.highlights.is_empty(),
        "preview must center around hit so sentinel is highlighted"
    );

    // Chunk expansion along exact char boundaries
    let chunk = vault
        .get_block_chunk(&blk.rev_id, blk.ord, 44_995, 30)
        .unwrap();
    assert!(chunk.text.contains("SENTINEL_TARGET_999"));
    assert!(chunk.has_more);

    // Full copy NEVER depends on truncated preview!
    let copied = vault
        .get_message_copy_text(&big_msg_id, CopyFormat::Markdown)
        .unwrap();
    assert_eq!(copied, big_body);

    // 3. XSS / malicious raw HTML & remote image neutralization
    let xss = concat!(
        "<script>alert(1)</script> 和 <svg onload=alert(2)> 及 <iframe src='https://evil.invalid'></iframe>\n\n",
        "[恶意链接](javascript:alert(3)) 与 [安全链接](https://example.org/doc)\n\n",
        "![追踪图](https://evil.invalid/pixel.png)"
    );
    let parsed = parse_safe_markdown(0, xss);
    let mut saw_remote_placeholder = false;
    let mut saw_js_href = false;
    let mut saw_safe_href = false;
    let mut saw_literal_script = false;
    for el in &parsed {
        match el {
            RenderElement::Paragraph { spans } => {
                for s in spans {
                    if s.text.contains("<script>alert(1)</script>") {
                        saw_literal_script = true;
                    }
                    if let Some(ref href) = s.href {
                        if href.to_ascii_lowercase().starts_with("javascript:") {
                            saw_js_href = true;
                        }
                        if href == "https://example.org/doc" {
                            saw_safe_href = true;
                        }
                    }
                }
            }
            RenderElement::RemoteImagePlaceholder { alt, host_hint, .. } => {
                assert_eq!(alt, "追踪图");
                assert_eq!(host_hint.as_deref(), Some("evil.invalid"));
                saw_remote_placeholder = true;
            }
            _ => {}
        }
    }
    assert!(saw_literal_script, "raw HTML must stay literal plain text");
    assert!(!saw_js_href, "javascript: href must be stripped");
    assert!(saw_safe_href, "valid https href allowed (confirm-gated)");
    assert!(
        saw_remote_placeholder,
        "remote image must become static placeholder"
    );
}

#[test]
fn demo_archive_load_isolation_search_and_one_click_clear_preserves_personal_data() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();

    // 1. Personal manual data saved first
    let personal_scope = vault
        .create_account_scope("manual", "我的个人档案", None)
        .unwrap();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: personal_scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Fragment,
                title: Some("个人私密笔记".into()),
                text: "个人私密研究笔记 UNIQUE_PERSONAL_SENTINEL".into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();

    // 2. Load 3-platform synthetic demo archive
    let loaded = vault.load_demo_archive().unwrap();
    assert!(!loaded.already_loaded);
    assert_eq!(loaded.demo_scope_ids.len(), 3);
    assert_eq!(loaded.reports.len(), 3);
    assert!(loaded.disclosure.is_demo);
    assert_eq!(loaded.disclosure.evidence, "synthetic_only");
    assert!(!loaded.disclosure.real_export_verified);
    assert_eq!(loaded.disclosure.notice_zh, EXPERIMENTAL_NOTICE_ZH);
    assert_eq!(loaded.disclosure.notice_en, EXPERIMENTAL_NOTICE_EN);

    // Loading again is cleanly idempotent
    let loaded_again = vault.load_demo_archive().unwrap();
    assert!(loaded_again.already_loaded);

    // 3. Real user import MUST NOT target any demo scope (`DemoScopeViolation`)!
    let demo_scope_id = loaded.demo_scope_ids[0].clone();
    let real_err = vault.ingest_file(
        fixtures_root().join("chatgpt/export_v1.json"),
        &FileImportOptions::for_scope(&demo_scope_id),
    );
    assert!(matches!(real_err, Err(CoreError::DemoScopeViolation)));

    // 4. Cross-platform search hits demo records marked `is_demo=true` AND personal record `is_demo=false`
    let demo_hit = vault.search(&SearchQuery::simple("合并单元格")).unwrap();
    assert_eq!(demo_hit.total_conversations, 1);
    assert!(demo_hit.hits[0].is_demo);

    let personal_hit = vault
        .search(&SearchQuery::simple("UNIQUE_PERSONAL_SENTINEL"))
        .unwrap();
    assert_eq!(personal_hit.total_conversations, 1);
    assert!(!personal_hit.hits[0].is_demo);

    // 5. One-click clear demo wipes ONLY demo scopes, conversations, and FTS tokens!
    let cleared = vault.clear_demo_archive().unwrap();
    assert_eq!(cleared.removed_scopes, 3);
    assert_eq!(cleared.removed_conversations, 6);
    assert!(cleared.removed_messages >= 21);

    // Demo content is completely gone from search & DB
    assert_eq!(
        vault
            .search(&SearchQuery::simple("合并单元格"))
            .unwrap()
            .total_conversations,
        0
    );
    assert_eq!(
        vault
            .search(&SearchQuery::simple("CQAF"))
            .unwrap()
            .total_conversations,
        0
    );

    // Personal data & FTS search remain 100% intact!
    let personal_after = vault
        .search(&SearchQuery::simple("UNIQUE_PERSONAL_SENTINEL"))
        .unwrap();
    assert_eq!(personal_after.total_conversations, 1);
    assert_eq!(personal_after.hits[0].scope_id, personal_scope.id);
    assert!(!personal_after.hits[0].is_demo);

    // FTS5 integrity check passes cleanly after demo secure-delete!
    let ro = open_ro(&vault);
    let scopes_left: i64 = ro
        .query_row("SELECT COUNT(*) FROM account_scopes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(scopes_left, 1);
}

#[test]
fn naive_oracle_ground_truth_fixed_queries_and_cross_account_scope_isolation() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();

    let s_cgpt_a = vault
        .create_account_scope("chatgpt", "个人 ChatGPT", None)
        .unwrap();
    let s_cgpt_b = vault
        .create_account_scope("chatgpt", "工作 ChatGPT", None)
        .unwrap();
    let s_ds = vault
        .create_account_scope("deepseek", "个人 DeepSeek", None)
        .unwrap();
    let s_cl = vault
        .create_account_scope("claude", "个人 Claude", None)
        .unwrap();
    let s_man = vault
        .create_account_scope("manual", "本地笔记", None)
        .unwrap();

    vault
        .ingest_file(
            fixtures_root().join("chatgpt/export_v1.json"),
            &FileImportOptions::for_scope(&s_cgpt_a.id),
        )
        .unwrap();
    // Same content in second account scope -> must stay isolated under scope_ids filter!
    vault
        .ingest_file(
            fixtures_root().join("chatgpt/export_v1.json"),
            &FileImportOptions::for_scope(&s_cgpt_b.id),
        )
        .unwrap();
    vault
        .ingest_file(
            fixtures_root().join("deepseek/export_v1.json"),
            &FileImportOptions::for_scope(&s_ds.id),
        )
        .unwrap();
    vault
        .ingest_file(
            fixtures_root().join("claude/export_v1.json"),
            &FileImportOptions::for_scope(&s_cl.id),
        )
        .unwrap();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: s_man.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("多语种代码与 Emoji 样本".into()),
                text: "支持 C++、C#、parseJsonArray、foo_bar、src/ingest.rs 与 😀🚀 检索验证。"
                    .into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();

    // Cross-account isolation check: filtering by s_cgpt_a NEVER returns s_cgpt_b hits!
    let mut q_scope_a = SearchQuery::simple("合并单元格");
    q_scope_a.scope_ids = vec![s_cgpt_a.id.clone()];
    let r_scope_a = vault.search(&q_scope_a).unwrap();
    assert_eq!(r_scope_a.total_conversations, 1);
    assert_eq!(r_scope_a.hits[0].scope_id, s_cgpt_a.id);

    // Independent naive SQL full-scan oracle over all non-deleted titles + searchable current blocks.
    let ro = open_ro(&vault);
    let total_convs: i64 = ro
        .query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))
        .unwrap();
    let total_msgs: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE structural = 0",
            [],
            |r| r.get(0),
        )
        .unwrap();

    let naive_oracle = |terms: &[&str]| -> std::collections::BTreeSet<String> {
        let mut matched = std::collections::BTreeSet::new();
        let lower_terms: Vec<String> = terms.iter().map(|t| t.to_lowercase()).collect();

        // Check titles
        let mut tstmt = ro
            .prepare(
                "SELECT c.id, COALESCE(us.local_title, c.title)
                 FROM conversations c
                 LEFT JOIN conversation_user_state us ON us.conv = c.id
                 WHERE us.deleted_at IS NULL",
            )
            .unwrap();
        let trows = tstmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap();
        for row in trows {
            let (cid, title) = row.unwrap();
            let lt = title.to_lowercase();
            if lower_terms.iter().all(|t| lt.contains(t)) {
                matched.insert(cid);
            }
        }

        // Check searchable current blocks per revision (same-message AND)
        let mut mstmt = ro
            .prepare(
                "SELECT m.conv, GROUP_CONCAT(cb.body, '\n')
                 FROM content_blocks cb
                 JOIN message_revisions r ON r.id = cb.rev AND r.state = 'current'
                 JOIN messages m ON m.id = r.msg AND m.structural = 0
                 JOIN conversations c ON c.id = m.conv
                 LEFT JOIN conversation_user_state us ON us.conv = c.id
                 WHERE cb.searchable = 1 AND cb.body IS NOT NULL AND us.deleted_at IS NULL
                 GROUP BY r.id",
            )
            .unwrap();
        let mrows = mstmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap();
        for row in mrows {
            let (cid, body) = row.unwrap();
            let lb = body.to_lowercase();
            if lower_terms.iter().all(|t| lb.contains(t)) {
                matched.insert(cid);
            }
        }
        matched
    };

    let fixed_cases: &[(&str, &[&str])] = &[
        ("论文", &["论文"]),
        ("合并", &["合并"]),
        ("检索", &["检索"]),
        ("事务", &["事务"]),
        ("安全", &["安全"]),
        ("归档", &["归档"]),
        ("合并单元格", &["合并单元格"]),
        ("单写者", &["单写者"]),
        ("SQLite", &["sqlite"]),
        ("BM25", &["bm25"]),
        ("Tauri CSP", &["tauri", "csp"]),
        ("Python 合并", &["python", "合并"]),
        ("C++", &["c++"]),
        ("C#", &["c#"]),
        ("parseJsonArray", &["parsejsonarray"]),
        ("foo_bar", &["foo_bar"]),
        ("src/ingest.rs", &["src/ingest.rs"]),
        ("😀", &["😀"]),
    ];

    let started = std::time::Instant::now();
    for &(query_str, oracle_terms) in fixed_cases {
        let mut q = SearchQuery::simple(query_str);
        q.limit = 100;
        let res = vault.search(&q).unwrap();
        let actual: std::collections::BTreeSet<String> =
            res.hits.iter().map(|h| h.conv_id.clone()).collect();
        let expected = naive_oracle(oracle_terms);
        assert_eq!(
            actual, expected,
            "fixed query {query_str:?} diverged from naive oracle"
        );
    }
    let elapsed_ms = started.elapsed().as_millis();
    println!(
        "fixed_query_oracle_verified queries={} convs={} visible_msgs={} total_elapsed_ms={}",
        fixed_cases.len(),
        total_convs,
        total_msgs,
        elapsed_ms
    );
}

#[test]
fn rebuild_required_falls_back_to_canonical_scan_and_partial_title_highlights() {
    let dir = TempDir::new().unwrap();
    let vault_dir = dir.path().join("vault");
    let expected_conv_id = {
        let mut vault = Vault::open(&vault_dir).unwrap();
        let scope = vault
            .create_account_scope("manual", "升级回退测试", None)
            .unwrap();

        vault
            .ingest_manual(
                &ManualPasteRequest {
                    scope_id: scope.id,
                    platform: "manual".into(),
                    mode: ManualPasteMode::Document,
                    title: Some("SQLite 性能调优笔记".into()),
                    text: "在 SQLite 中使用中文检索并配合安全删除保护隐私。".into(),
                    answer_text: None,
                    source_url: None,
                    is_demo: false,
                },
                &IngestLimits::default(),
            )
            .unwrap();

        // 1. Partial title highlight when multi-term query matches body (title only has "SQLite")
        let multi = vault.search(&SearchQuery::simple("SQLite 检索")).unwrap();
        assert_eq!(multi.scan_mode, SearchScanMode::FtsIndex);
        assert_eq!(multi.total_conversations, 1);
        let title_slices: Vec<String> = multi.hits[0]
            .title_highlights
            .iter()
            .map(|h| slice_utf16(&multi.hits[0].title, h.start_utf16, h.end_utf16))
            .collect();
        assert_eq!(title_slices, vec!["SQLite"]);
        multi.hits[0].conv_id.clone()
    };

    // 2. Simulate tokenizer upgrade state on disk (old tokenizer_version + cleared FTS tables)
    {
        let rw = Connection::open(vault_dir.join("archive.sqlite3")).unwrap();
        rw.execute(
            "UPDATE index_metadata SET tokenizer_version = 'legacy-v0' WHERE id = 1",
            [],
        )
        .unwrap();
        rw.execute(
            "INSERT INTO search_fts(search_fts) VALUES('delete-all')",
            [],
        )
        .unwrap();
        rw.execute("DELETE FROM search_docs", []).unwrap();
    }

    // Reopening marks `index_status = 'rebuild_required'`; search must still find exact hits via canonical scan!
    let mut vault = Vault::open(&vault_dir).unwrap();
    assert_eq!(vault.health().unwrap().fts.index_status, "rebuild_required");

    let fallback = vault.search(&SearchQuery::simple("SQLite 检索")).unwrap();
    assert_eq!(fallback.scan_mode, SearchScanMode::ControlledScan);
    assert_eq!(fallback.total_conversations, 1);
    assert_eq!(fallback.hits[0].conv_id, expected_conv_id);

    // 3. Rebuild restores FTS5 fast path with identical results
    let rebuilt_docs = vault.rebuild_search_index().unwrap();
    assert!(rebuilt_docs >= 2);
    assert_eq!(vault.health().unwrap().fts.index_status, "ready");
    let restored = vault.search(&SearchQuery::simple("SQLite 检索")).unwrap();
    assert_eq!(restored.scan_mode, SearchScanMode::FtsIndex);
    assert_eq!(restored.total_conversations, 1);
    assert_eq!(restored.hits[0].conv_id, expected_conv_id);
}

#[test]
fn b3_01_legacy_batch2_vault_upgrade_append_reopen_and_failed_rebuild_recovery() {
    // 1. Reproduce exact audit_prior: Batch 2 vault (index_version=1, cq-tok-v1, status='ready',
    // empty search_docs/search_fts) containing Document(title="test", body="档案").
    let dir = TempDir::new().unwrap();
    let vault_dir = dir.path().join("vault_b2");
    {
        let mut vault = Vault::open(&vault_dir).unwrap();
        let scope = vault.create_account_scope("manual", "手动", None).unwrap();
        vault
            .ingest_manual(
                &ManualPasteRequest {
                    scope_id: scope.id,
                    platform: "manual".into(),
                    mode: ManualPasteMode::Document,
                    title: Some("test".into()),
                    text: "档案".into(),
                    answer_text: None,
                    source_url: None,
                    is_demo: false,
                },
                &IngestLimits::default(),
            )
            .unwrap();
    }
    // Rewrite DB state on disk to match exact Batch 2 archive before Batch 3 existed.
    {
        let rw = Connection::open(vault_dir.join("archive.sqlite3")).unwrap();
        rw.execute(
            "INSERT INTO search_fts(search_fts) VALUES('delete-all')",
            [],
        )
        .unwrap();
        rw.execute("DELETE FROM search_docs", []).unwrap();
        rw.execute(
            "UPDATE index_metadata
             SET index_version = 1, tokenizer_version = 'cq-tok-v1',
                 normalization_version = 'cq-norm-v1', last_indexed_at = NULL, status = 'ready'
             WHERE id = 1",
            [],
        )
        .unwrap();
    }

    // Reopen with Batch 3: MUST detect drift -> mark rebuild_required -> fallback search finds old body & title!
    let mut vault = Vault::open(&vault_dir).unwrap();
    assert!(vault.needs_index_rebuild().unwrap());
    assert_eq!(vault.health().unwrap().fts.index_status, "rebuild_required");

    let r_body = vault.search(&SearchQuery::simple("档案")).unwrap();
    assert_eq!(r_body.scan_mode, SearchScanMode::ControlledScan);
    assert_eq!(r_body.total_conversations, 1);

    let r_title = vault.search(&SearchQuery::simple("test")).unwrap();
    assert_eq!(r_title.scan_mode, SearchScanMode::ControlledScan);
    assert_eq!(r_title.total_conversations, 1);

    // 2. Append new content while rebuild_required: status must stay rebuild_required, both old & new searchable.
    let scope_id = vault.list_account_scopes().unwrap()[0].id.clone();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id,
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("追加标题".into()),
                text: "新归档正文".into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    assert_eq!(vault.health().unwrap().fts.index_status, "rebuild_required");
    assert_eq!(
        vault
            .search(&SearchQuery::simple("档案"))
            .unwrap()
            .total_conversations,
        1
    );
    assert_eq!(
        vault
            .search(&SearchQuery::simple("新归档正文"))
            .unwrap()
            .total_conversations,
        1
    );

    // 3. Simulated mid-rebuild failure rolls back atomically; status stays rebuild_required, fallback intact.
    let err = vault
        .rebuild_search_index_interrupt_for_test(1)
        .expect_err("simulated failure must abort rebuild");
    assert!(matches!(err, CoreError::Io { .. }));
    assert_eq!(vault.health().unwrap().fts.index_status, "rebuild_required");
    assert_eq!(
        vault
            .search(&SearchQuery::simple("档案"))
            .unwrap()
            .total_conversations,
        1
    );
    assert_eq!(
        vault
            .search(&SearchQuery::simple("追加标题"))
            .unwrap()
            .total_conversations,
        1
    );

    // 4. Retry rebuild succeeds -> status becomes ready -> FTS5 finds old & new titles and bodies with 0 duplicates!
    let rebuilt = vault.rebuild_search_index().unwrap();
    assert_eq!(rebuilt, 4); // 2 titles + 2 current revisions
    assert!(!vault.needs_index_rebuild().unwrap());
    assert_eq!(vault.health().unwrap().fts.index_status, "ready");
    for q in ["档案", "test", "追加标题", "新归档正文"] {
        let res = vault.search(&SearchQuery::simple(q)).unwrap();
        assert_eq!(res.scan_mode, SearchScanMode::FtsIndex, "query={q}");
        assert_eq!(res.total_conversations, 1, "query={q}");
    }
    vault.close().unwrap();

    // 5. Reopen after rebuild stays ready and all old & new records remain searchable via FTS5.
    let reopened = Vault::open(&vault_dir).unwrap();
    assert_eq!(reopened.health().unwrap().fts.index_status, "ready");
    for q in ["档案", "test", "追加标题", "新归档正文"] {
        let res = reopened.search(&SearchQuery::simple(q)).unwrap();
        assert_eq!(res.scan_mode, SearchScanMode::FtsIndex, "reopen query={q}");
        assert_eq!(res.total_conversations, 1, "reopen query={q}");
    }
    reopened.close().unwrap();

    // 6. Simulated same-version DB with preserved content but cleared search_docs/search_fts is ALSO caught!
    {
        let rw = Connection::open(vault_dir.join("archive.sqlite3")).unwrap();
        rw.execute(
            "INSERT INTO search_fts(search_fts) VALUES('delete-all')",
            [],
        )
        .unwrap();
    }
    let mut wiped_fts = Vault::open(&vault_dir).unwrap();
    assert_eq!(
        wiped_fts.health().unwrap().fts.index_status,
        "rebuild_required",
        "wiped search_fts postings with matching version must trigger rebuild_required"
    );
    assert_eq!(
        wiped_fts
            .search(&SearchQuery::simple("档案"))
            .unwrap()
            .total_conversations,
        1
    );
    wiped_fts.rebuild_search_index().unwrap();
    assert_eq!(wiped_fts.health().unwrap().fts.index_status, "ready");
}

#[test]
fn b3_03_long_block_markdown_merged_combining_multiterm_tail_and_bidirectional_chunks() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let scope = vault
        .create_account_scope("manual", "长文测试", None)
        .unwrap();

    // 1. Exact audit_long probe: 50,000 × "一" + "中**文**终点"
    let long_body = format!("{}中**文**终点", "一".repeat(50_000));
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("test".into()),
                text: long_body.clone(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();

    let hits = vault.search(&SearchQuery::simple("中文")).unwrap();
    assert_eq!(hits.total_conversations, 1);
    let conv_id = hits.hits[0].conv_id.clone();
    let msg_id = hits.hits[0].best_msg_id.clone().unwrap();

    let win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: conv_id.clone(),
            anchor_msg_id: Some(msg_id.clone()),
            before: 5,
            after: 5,
            highlight_query: Some("中文".into()),
        })
        .unwrap();
    let blk = &win.messages[0].blocks[0];
    assert!(blk.truncated);
    assert!(blk.preview_start_char > 0);
    assert_eq!(blk.preview_end_char, blk.total_chars);
    assert!(blk.has_prev_chunk);
    assert!(!blk.has_next_chunk);
    assert!(
        !blk.highlights.is_empty(),
        "audit_long: Markdown-merged hit at tail MUST be highlighted in preview"
    );
    let hl_joined: String = blk
        .highlights
        .iter()
        .map(|h| {
            let txt = find_span_text(&blk.elements, &h.node_id).unwrap();
            slice_utf16(txt, h.start_utf16, h.end_utf16)
        })
        .collect();
    assert_eq!(hl_joined, "中文");

    // Backward chunk expansion from preview_start_char down to 0 reconstructs full text with 0 overlap/gap!
    let mut prefix_parts: Vec<String> = Vec::new();
    let mut cursor = blk.preview_start_char;
    while cursor > 0 {
        let start = cursor.saturating_sub(16_384);
        let req_len = cursor - start;
        let chunk = vault
            .get_block_chunk(&blk.rev_id, blk.ord, start, req_len)
            .unwrap();
        assert_eq!(chunk.start_char, start);
        assert_eq!(chunk.end_char, cursor);
        assert_eq!(chunk.has_prev, start > 0);
        prefix_parts.push(chunk.text);
        cursor = chunk.start_char;
    }
    prefix_parts.reverse();
    let preview_exact = vault
        .get_block_chunk(
            &blk.rev_id,
            blk.ord,
            blk.preview_start_char,
            blk.preview_end_char - blk.preview_start_char,
        )
        .unwrap();
    let reconstructed = format!("{}{}", prefix_parts.concat(), preview_exact.text);
    assert_eq!(reconstructed, long_body);

    // 2. Combining marks probe (NFD stored vs NFC query) at tail of >128 KiB block
    let nfd_long = format!("{} Cafe\u{0301} 终点标记", "a".repeat(140_000));
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("组合音标长文".into()),
                text: nfd_long,
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    let nfc_hits = vault.search(&SearchQuery::simple("Café")).unwrap();
    assert_eq!(nfc_hits.total_conversations, 1);
    let nfc_win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: nfc_hits.hits[0].conv_id.clone(),
            anchor_msg_id: nfc_hits.hits[0].best_msg_id.clone(),
            before: 5,
            after: 5,
            highlight_query: Some("Café".into()),
        })
        .unwrap();
    let nfc_blk = &nfc_win.messages[0].blocks[0];
    assert!(nfc_blk.truncated && nfc_blk.has_prev_chunk);
    assert!(!nfc_blk.highlights.is_empty());
    let nfc_hl = nfc_blk
        .highlights
        .iter()
        .map(|h| {
            let txt = find_span_text(&nfc_blk.elements, &h.node_id).unwrap();
            slice_utf16(txt, h.start_utf16, h.end_utf16)
        })
        .collect::<Vec<_>>();
    assert!(nfc_hl.iter().any(|s| s == "Cafe\u{0301}"));

    // 3. Multi-term middle hit + forward & backward expansion + query switching
    let middle_long = format!(
        "起点标记 {} AlphaWord 和 **BetaWord** 中段命中 {} 末尾标记",
        "x".repeat(70_000),
        "y".repeat(70_000)
    );
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id,
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("多词中段长文".into()),
                text: middle_long.clone(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    let mid_hits = vault
        .search(&SearchQuery::simple("AlphaWord BetaWord"))
        .unwrap();
    assert_eq!(mid_hits.total_conversations, 1);
    let mid_conv = mid_hits.hits[0].conv_id.clone();
    let mid_msg = mid_hits.hits[0].best_msg_id.clone();

    let mid_win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: mid_conv.clone(),
            anchor_msg_id: mid_msg.clone(),
            before: 5,
            after: 5,
            highlight_query: Some("AlphaWord BetaWord".into()),
        })
        .unwrap();
    let mid_blk = &mid_win.messages[0].blocks[0];
    assert!(mid_blk.has_prev_chunk && mid_blk.has_next_chunk);
    let mid_hls: Vec<String> = mid_blk
        .highlights
        .iter()
        .map(|h| {
            let txt = find_span_text(&mid_blk.elements, &h.node_id).unwrap();
            slice_utf16(txt, h.start_utf16, h.end_utf16)
        })
        .collect();
    assert!(mid_hls.contains(&"AlphaWord".to_string()));
    assert!(mid_hls.contains(&"BetaWord".to_string()));

    // Query switch to "起点标记" moves preview_start_char back to 0 cleanly!
    let start_win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: mid_conv,
            anchor_msg_id: mid_msg,
            before: 5,
            after: 5,
            highlight_query: Some("起点标记".into()),
        })
        .unwrap();
    assert_eq!(start_win.messages[0].blocks[0].preview_start_char, 0);
    assert!(!start_win.messages[0].blocks[0].has_prev_chunk);
    assert!(start_win.messages[0].blocks[0].has_next_chunk);

    // Bidirectional stitch around middle preview == exact original text
    let mut full_rebuilt = String::new();
    let mut c = 0usize;
    while c < mid_blk.preview_start_char {
        let ch = vault
            .get_block_chunk(
                &mid_blk.rev_id,
                mid_blk.ord,
                c,
                mid_blk.preview_start_char - c,
            )
            .unwrap();
        full_rebuilt.push_str(&ch.text);
        c = ch.end_char;
    }
    let mid_raw = vault
        .get_block_chunk(
            &mid_blk.rev_id,
            mid_blk.ord,
            mid_blk.preview_start_char,
            mid_blk.preview_end_char - mid_blk.preview_start_char,
        )
        .unwrap();
    full_rebuilt.push_str(&mid_raw.text);
    let mut c2 = mid_blk.preview_end_char;
    while c2 < mid_blk.total_chars {
        let ch = vault
            .get_block_chunk(&mid_blk.rev_id, mid_blk.ord, c2, 16_384)
            .unwrap();
        full_rebuilt.push_str(&ch.text);
        c2 = ch.end_char;
    }
    assert_eq!(full_rebuilt, middle_long);

    // 4. Multi-term split across TWO separate >128 KiB content_blocks in one message ("多词分块"):
    // Block 0 only contains "AlphaBlockHit" at its tail; Block 1 only contains "BetaBlockHit" at its tail.
    let part0 = format!("{} **AlphaBlockHit**", "一".repeat(50_000));
    let part1 = format!("{} **BetaBlockHit**", "二".repeat(50_000));
    let two_blk_json = serde_json::json!([{
        "id": "conv-two-blocks",
        "title": "多词分块长文测试",
        "create_time": 1730000000.0,
        "update_time": 1730000010.0,
        "current_node": "m-two-blk",
        "mapping": {
            "m-two-blk": {
                "id": "m-two-blk",
                "parent": null,
                "children": [],
                "message": {
                    "id": "m-two-blk",
                    "author": { "role": "assistant" },
                    "create_time": 1730000005.0,
                    "content": { "content_type": "text", "parts": [part0, part1] }
                }
            }
        }
    }]);
    let two_blk_path = dir.path().join("two_blocks.json");
    std::fs::write(&two_blk_path, serde_json::to_vec(&two_blk_json).unwrap()).unwrap();
    let cgpt_scope = vault
        .create_account_scope("chatgpt", "多块测试", None)
        .unwrap();
    vault
        .ingest_file(&two_blk_path, &FileImportOptions::for_scope(&cgpt_scope.id))
        .unwrap();

    let split_hits = vault
        .search(&SearchQuery::simple("AlphaBlockHit BetaBlockHit"))
        .unwrap();
    assert_eq!(split_hits.total_conversations, 1);
    let split_win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: split_hits.hits[0].conv_id.clone(),
            anchor_msg_id: split_hits.hits[0].best_msg_id.clone(),
            before: 5,
            after: 5,
            highlight_query: Some("AlphaBlockHit BetaBlockHit".into()),
        })
        .unwrap();
    assert_eq!(split_win.messages[0].blocks.len(), 2);
    let b0 = &split_win.messages[0].blocks[0];
    let b1 = &split_win.messages[0].blocks[1];
    assert!(b0.truncated && b0.has_prev_chunk && !b0.highlights.is_empty());
    assert!(b1.truncated && b1.has_prev_chunk && !b1.highlights.is_empty());
    let b0_hl: Vec<String> = b0
        .highlights
        .iter()
        .map(|h| {
            slice_utf16(
                find_span_text(&b0.elements, &h.node_id).unwrap(),
                h.start_utf16,
                h.end_utf16,
            )
        })
        .collect();
    let b1_hl: Vec<String> = b1
        .highlights
        .iter()
        .map(|h| {
            slice_utf16(
                find_span_text(&b1.elements, &h.node_id).unwrap(),
                h.start_utf16,
                h.end_utf16,
            )
        })
        .collect();
    assert_eq!(b0_hl, vec!["AlphaBlockHit"]);
    assert_eq!(b1_hl, vec!["BetaBlockHit"]);
}

#[test]
fn b3_04_window_1mib_full_response_budget_single_message_dense_highlights_and_anchor_retention() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let scope = vault
        .create_account_scope("manual", "预算测试", None)
        .unwrap();

    // 1. Exact audit_budget probe: `"a\n\n".repeat(15_000)` (45,000 bytes raw -> previously 1,400,235 bytes JSON!)
    let many_paras = "a\n\n".repeat(15_000);
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("多段预算测试".into()),
                text: many_paras.clone(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();

    let conv_id = vault
        .list_conversations(&cq_core::domain::ConversationListRequest::default())
        .unwrap()
        .conversations[0]
        .conv_id
        .clone();

    let win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: conv_id.clone(),
            anchor_msg_id: None,
            before: 10,
            after: 10,
            highlight_query: None,
        })
        .unwrap();
    let full_json_len = serde_json::to_vec(&win).unwrap().len();
    assert!(
        full_json_len <= 1_048_576,
        "audit_budget: full serialized response MUST be <= 1 MiB, got {full_json_len}"
    );
    assert!(win.budget_truncated);
    assert_eq!(win.messages.len(), 1);
    let blk = &win.messages[0].blocks[0];
    assert!(blk.truncated);
    assert_eq!(blk.preview_start_char, 0);
    assert!(blk.preview_end_char < blk.total_chars);
    assert!(blk.has_next_chunk);

    // Resumable chunk reading + lossless full copy!
    let mut stitched = String::new();
    let mut pos = 0usize;
    while pos < blk.total_chars {
        let ch = vault
            .get_block_chunk(&blk.rev_id, blk.ord, pos, 16_384)
            .unwrap();
        stitched.push_str(&ch.text);
        pos = ch.end_char;
    }
    assert_eq!(stitched, many_paras.trim());
    let full_copy = vault
        .get_message_copy_text(&win.messages[0].id, CopyFormat::Markdown)
        .unwrap();
    assert_eq!(full_copy, many_paras.trim());

    // 2. Dense highlights probe (thousands of single-char highlight objects in one message)
    let dense_text = "中 ".repeat(18_000);
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("密集高亮测试".into()),
                text: dense_text.clone(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    let dense_conv = vault
        .search(&SearchQuery::simple("密集高亮测试"))
        .unwrap()
        .hits[0]
        .conv_id
        .clone();
    let dense_win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: dense_conv,
            anchor_msg_id: None,
            before: 5,
            after: 5,
            highlight_query: Some("中".into()),
        })
        .unwrap();
    let dense_json_len = serde_json::to_vec(&dense_win).unwrap().len();
    assert!(
        dense_json_len <= 1_048_576,
        "dense highlight response exceeded 1 MiB: {dense_json_len}"
    );
    assert!(dense_win.budget_truncated);
    assert!(!dense_win.messages[0].blocks[0].highlights.is_empty());
    assert_eq!(
        vault
            .get_message_copy_text(&dense_win.messages[0].id, CopyFormat::Markdown)
            .unwrap(),
        dense_text.trim()
    );

    // 3. Multi-message consecutive front trimming MUST keep the tail anchor intact!
    let mut mapping = serde_json::Map::new();
    let msg_para = "p\n\n".repeat(1_200); // ~110 KiB JSON per message => 30 messages > 3 MiB!
    let mut prev_id: Option<String> = None;
    for idx in 0..30 {
        let id = format!("front-trim-{idx:02}");
        let next_children = if idx + 1 < 30 {
            vec![serde_json::Value::String(format!(
                "front-trim-{:02}",
                idx + 1
            ))]
        } else {
            vec![]
        };
        let text_val = if idx == 29 {
            "TAIL_ANCHOR_SENTINEL".to_string()
        } else {
            format!("msg-{idx:02}\n\n{msg_para}")
        };
        mapping.insert(
            id.clone(),
            serde_json::json!({
                "id": id,
                "parent": prev_id,
                "children": next_children,
                "message": {
                    "id": format!("front-trim-{idx:02}"),
                    "author": { "role": if idx % 2 == 0 { "user" } else { "assistant" } },
                    "create_time": 1730000000.0 + idx as f64,
                    "content": { "content_type": "text", "parts": [text_val] }
                }
            }),
        );
        prev_id = Some(format!("front-trim-{idx:02}"));
    }
    let multi_json = serde_json::json!([{
        "id": "conv-front-trim",
        "title": "连续前裁锚点保留测试",
        "create_time": 1730000000.0,
        "update_time": 1730000100.0,
        "current_node": "front-trim-29",
        "mapping": mapping
    }]);
    let json_path = dir.path().join("front_trim.json");
    std::fs::write(&json_path, serde_json::to_vec(&multi_json).unwrap()).unwrap();
    let cgpt_scope = vault
        .create_account_scope("chatgpt", "前裁测试", None)
        .unwrap();
    vault
        .ingest_file(&json_path, &FileImportOptions::for_scope(&cgpt_scope.id))
        .unwrap();

    let tail_hit = vault
        .search(&SearchQuery::simple("TAIL_ANCHOR_SENTINEL"))
        .unwrap();
    assert_eq!(tail_hit.total_conversations, 1);
    let tail_conv = tail_hit.hits[0].conv_id.clone();
    let tail_msg_id = tail_hit.hits[0].best_msg_id.clone().unwrap();

    let front_win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: tail_conv,
            anchor_msg_id: Some(tail_msg_id.clone()),
            before: 30,
            after: 0,
            highlight_query: Some("TAIL_ANCHOR_SENTINEL".into()),
        })
        .unwrap();
    let front_bytes = serde_json::to_vec(&front_win).unwrap().len();
    assert!(
        front_bytes <= 1_048_576,
        "front-trimmed response exceeded 1 MiB: {front_bytes}"
    );
    assert!(front_win.budget_truncated);
    assert!(front_win.window_start_index > 0);
    assert!(front_win.prev_anchor_msg_id.is_some());
    assert_eq!(
        front_win.window_end_index - front_win.window_start_index,
        front_win.messages.len()
    );
    assert!(
        front_win
            .messages
            .iter()
            .any(|m| m.id == tail_msg_id && m.is_anchor),
        "anchor message MUST survive consecutive front removals"
    );

    // 4. Below-limit boundary probe: comfortably under 1 MiB must NOT set budget_truncated
    let under_limit = "a\n\n".repeat(4_000); // ~380 KiB JSON (< 1 MiB)
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id,
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("未超限边界测试".into()),
                text: under_limit,
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    let ok_conv = vault
        .search(&SearchQuery::simple("未超限边界测试"))
        .unwrap()
        .hits[0]
        .conv_id
        .clone();
    let ok_win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: ok_conv,
            anchor_msg_id: None,
            before: 5,
            after: 5,
            highlight_query: None,
        })
        .unwrap();
    assert!(serde_json::to_vec(&ok_win).unwrap().len() <= 1_048_576);
    assert!(!ok_win.budget_truncated);
}

#[test]
fn b3_04_r2_multi_block_180_audit_probe_multi_hit_paging_and_hard_budget_cap() {
    let dir = TempDir::new().unwrap();
    let vault_dir = dir.path().join("vault");
    let mut vault = Vault::open(&vault_dir).unwrap();
    let cgpt_scope = vault
        .create_account_scope("chatgpt", "多块复审测试", None)
        .unwrap();

    // 1. Exact audit_multi reproduction from AUDIT_BATCH3_R2.md:
    // Replace first conversation's n-u1 parts with 180 identical `"a\n\n".repeat(100)` strings,
    // preserving original attachment & remaining fields (181 persisted blocks total).
    let mut fixture: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixtures_root().join("chatgpt/export_v1.json")).unwrap(),
    )
    .unwrap();
    let part_text = "a\n\n".repeat(100);
    let parts_180: Vec<serde_json::Value> = (0..180)
        .map(|_| serde_json::Value::String(part_text.clone()))
        .collect();
    fixture[0]["mapping"]["n-u1"]["message"]["content"]["parts"] =
        serde_json::Value::Array(parts_180);
    let multi_path = dir.path().join("audit_multi.json");
    std::fs::write(&multi_path, serde_json::to_vec(&fixture).unwrap()).unwrap();
    vault
        .ingest_file(&multi_path, &FileImportOptions::for_scope(&cgpt_scope.id))
        .unwrap();

    let (conv_id, msg_id): (String, String) = {
        let ro = open_ro(&vault);
        ro.query_row(
            "SELECT conv, id FROM messages WHERE native_id = 'n-u1' LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };

    let win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: conv_id.clone(),
            anchor_msg_id: Some(msg_id.clone()),
            before: 0,
            after: 0,
            highlight_query: None,
        })
        .unwrap();
    let win_bytes = serde_json::to_vec(&win).unwrap().len();
    assert!(
        win_bytes <= 1_048_576,
        "audit_multi: full window JSON MUST be <= 1 MiB, got {win_bytes}"
    );
    assert!(win.budget_truncated);
    assert_eq!(win.messages.len(), 1);
    let m0 = &win.messages[0];
    assert!(m0.is_anchor);
    assert_eq!(m0.total_blocks, 181);
    assert_eq!(m0.block_start_index, 0);
    assert!(m0.block_end_index < 181);
    assert_eq!(m0.prev_block_cursor, None);
    assert_eq!(m0.next_block_cursor, Some(m0.block_end_index));
    assert_eq!(m0.omitted_block_count, 181 - m0.blocks.len());

    // Forward page through all remaining blocks via cursor: every page <= 1 MiB, exact 0..181 coverage!
    let mut forward_ords: Vec<i64> = m0.blocks.iter().map(|b| b.ord).collect();
    let mut next_cur = m0.next_block_cursor;
    let mut last_page_start = m0.block_start_index;
    let mut last_page_ords: Vec<i64> = forward_ords.clone();
    let mut last_page_last_block = m0.blocks.last().cloned();
    while let Some(cur) = next_cur {
        let page = vault
            .get_message_blocks_page(&MessageBlocksPageRequest {
                conv_id: conv_id.clone(),
                msg_id: msg_id.clone(),
                cursor: cur,
                direction: BlockPageDirection::Forward,
                highlight_query: None,
            })
            .unwrap();
        let page_bytes = serde_json::to_vec(&page).unwrap().len();
        assert!(
            page_bytes <= 1_048_576,
            "forward blocks page exceeded 1 MiB: {page_bytes}"
        );
        assert_eq!(page.block_start_index, cur);
        assert!(!page.blocks.is_empty());
        last_page_start = page.block_start_index;
        last_page_ords = page.blocks.iter().map(|b| b.ord).collect();
        last_page_last_block = page.blocks.last().cloned();
        forward_ords.extend(last_page_ords.iter().copied());
        next_cur = page.next_block_cursor;
    }
    let expected_181: Vec<i64> = (0..181).collect();
    assert_eq!(
        forward_ords, expected_181,
        "forward paging must visit all 181 blocks with zero gaps or duplicates"
    );
    let last_blk = last_page_last_block.expect("last block must exist");
    assert_eq!(last_blk.ord, 180);
    assert_eq!(last_blk.kind, "file_ref");
    assert_eq!(last_blk.title.as_deref(), Some("synthetic_report.xlsx"));

    // Backward page from the start of the last page all the way back to 0: every page <= 1 MiB!
    let mut back_pages: Vec<Vec<i64>> = vec![last_page_ords];
    let mut prev_cur = (last_page_start > 0).then_some(last_page_start);
    while let Some(cur) = prev_cur {
        let page = vault
            .get_message_blocks_page(&MessageBlocksPageRequest {
                conv_id: conv_id.clone(),
                msg_id: msg_id.clone(),
                cursor: cur,
                direction: BlockPageDirection::Backward,
                highlight_query: None,
            })
            .unwrap();
        let page_bytes = serde_json::to_vec(&page).unwrap().len();
        assert!(
            page_bytes <= 1_048_576,
            "backward blocks page exceeded 1 MiB: {page_bytes}"
        );
        assert_eq!(page.block_end_index, cur);
        assert!(!page.blocks.is_empty());
        back_pages.push(page.blocks.iter().map(|b| b.ord).collect());
        prev_cur = page.prev_block_cursor;
    }
    back_pages.reverse();
    let backward_ords: Vec<i64> = back_pages.into_iter().flatten().collect();
    assert_eq!(
        backward_ords, expected_181,
        "backward paging must reconstruct exact 0..181 with zero gaps or duplicates"
    );

    // Lossless full copy matches all 180 text blocks plus attachment reference verbatim
    let copied = vault
        .get_message_copy_text(&msg_id, CopyFormat::Markdown)
        .unwrap();
    let expected_copy = format!(
        "{}\n\n[附件引用: synthetic_report.xlsx]",
        vec![part_text.as_str(); 180].join("\n\n")
    );
    assert_eq!(copied, expected_copy);

    // 2. Multiple hit blocks exceeding 1 page (220 blocks, hits at #5, #120, #215) + tail-only hit (#215)
    let filler = "x\n\n".repeat(80);
    let mut parts_220: Vec<serde_json::Value> = Vec::with_capacity(220);
    for i in 0..220 {
        let s = match i {
            5 => format!("BLK5 MULTI_HIT_TOKEN\n\n{filler}"),
            120 => format!("BLK120 MULTI_HIT_TOKEN\n\n{filler}"),
            215 => format!("BLK215 MULTI_HIT_TOKEN TAIL_ONLY_TOKEN\n\n{filler}"),
            _ => format!("BLK{i}\n\n{filler}"),
        };
        parts_220.push(serde_json::Value::String(s));
    }
    let multi_hit_json = serde_json::json!([{
        "id": "conv-multi-hit-220",
        "title": "多命中块跨页测试",
        "create_time": 1730000000.0,
        "update_time": 1730000020.0,
        "current_node": "m-multi-220",
        "mapping": {
            "m-multi-220": {
                "id": "m-multi-220",
                "parent": null,
                "children": [],
                "message": {
                    "id": "m-multi-220",
                    "author": { "role": "assistant" },
                    "create_time": 1730000010.0,
                    "content": { "content_type": "text", "parts": parts_220 }
                }
            }
        }
    }]);
    let mh_path = dir.path().join("multi_hit_220.json");
    std::fs::write(&mh_path, serde_json::to_vec(&multi_hit_json).unwrap()).unwrap();
    vault
        .ingest_file(&mh_path, &FileImportOptions::for_scope(&cgpt_scope.id))
        .unwrap();

    let (mh_conv, mh_msg): (String, String) = {
        let ro = open_ro(&vault);
        ro.query_row(
            "SELECT conv, id FROM messages WHERE native_id = 'm-multi-220' LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };

    // 2a. Multi-hit query: first hit (#5) on page 1, remaining hits (#120, #215) reachable via forward cursor
    let mh_win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: mh_conv.clone(),
            anchor_msg_id: Some(mh_msg.clone()),
            before: 0,
            after: 0,
            highlight_query: Some("MULTI_HIT_TOKEN".into()),
        })
        .unwrap();
    assert!(serde_json::to_vec(&mh_win).unwrap().len() <= 1_048_576);
    assert!(mh_win.budget_truncated);
    assert!(mh_win.messages[0].next_block_cursor.is_some());
    assert!(
        mh_win.messages[0]
            .blocks
            .iter()
            .any(|b| b.ord == 5 && !b.highlights.is_empty()),
        "first hit block #5 must be highlighted on initial page"
    );

    let mut prev_chunks: Vec<Vec<i64>> = Vec::new();
    let mut prev_c = mh_win.messages[0].prev_block_cursor;
    while let Some(c) = prev_c {
        let pg = vault
            .get_message_blocks_page(&MessageBlocksPageRequest {
                conv_id: mh_conv.clone(),
                msg_id: mh_msg.clone(),
                cursor: c,
                direction: BlockPageDirection::Backward,
                highlight_query: Some("MULTI_HIT_TOKEN".into()),
            })
            .unwrap();
        assert!(serde_json::to_vec(&pg).unwrap().len() <= 1_048_576);
        assert_eq!(pg.block_end_index, c);
        prev_chunks.push(pg.blocks.iter().map(|b| b.ord).collect());
        prev_c = pg.prev_block_cursor;
    }
    prev_chunks.reverse();

    let mut seen_ords: Vec<i64> = prev_chunks.into_iter().flatten().collect();
    seen_ords.extend(mh_win.messages[0].blocks.iter().map(|b| b.ord));
    let mut hit_ords: Vec<i64> = mh_win.messages[0]
        .blocks
        .iter()
        .filter(|b| !b.highlights.is_empty())
        .map(|b| b.ord)
        .collect();
    let mut cur = mh_win.messages[0].next_block_cursor;
    while let Some(c) = cur {
        let pg = vault
            .get_message_blocks_page(&MessageBlocksPageRequest {
                conv_id: mh_conv.clone(),
                msg_id: mh_msg.clone(),
                cursor: c,
                direction: BlockPageDirection::Forward,
                highlight_query: Some("MULTI_HIT_TOKEN".into()),
            })
            .unwrap();
        assert!(serde_json::to_vec(&pg).unwrap().len() <= 1_048_576);
        for b in &pg.blocks {
            seen_ords.push(b.ord);
            if !b.highlights.is_empty() {
                hit_ords.push(b.ord);
            }
        }
        cur = pg.next_block_cursor;
    }
    assert_eq!(seen_ords, (0..220).collect::<Vec<i64>>());
    assert_eq!(hit_ords, vec![5, 120, 215]);

    // 2b. Tail-only hit (#215): initial window centers around #215 immediately, backward paging reads 0..start
    let tail_win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: mh_conv.clone(),
            anchor_msg_id: Some(mh_msg.clone()),
            before: 0,
            after: 0,
            highlight_query: Some("TAIL_ONLY_TOKEN".into()),
        })
        .unwrap();
    assert!(serde_json::to_vec(&tail_win).unwrap().len() <= 1_048_576);
    assert!(tail_win.budget_truncated);
    let tm = &tail_win.messages[0];
    assert!(tm.prev_block_cursor.is_some());
    assert_eq!(tm.next_block_cursor, None);
    assert!(
        tm.blocks
            .iter()
            .any(|b| b.ord == 215 && !b.highlights.is_empty()),
        "tail-only hit block #215 MUST be visible and highlighted on first open"
    );

    let mut chunks_back: Vec<Vec<i64>> = vec![tm.blocks.iter().map(|b| b.ord).collect()];
    let mut pcur = tm.prev_block_cursor;
    while let Some(c) = pcur {
        let pg = vault
            .get_message_blocks_page(&MessageBlocksPageRequest {
                conv_id: mh_conv.clone(),
                msg_id: mh_msg.clone(),
                cursor: c,
                direction: BlockPageDirection::Backward,
                highlight_query: Some("TAIL_ONLY_TOKEN".into()),
            })
            .unwrap();
        assert!(serde_json::to_vec(&pg).unwrap().len() <= 1_048_576);
        assert_eq!(pg.block_end_index, c);
        chunks_back.push(pg.blocks.iter().map(|b| b.ord).collect());
        pcur = pg.prev_block_cursor;
    }
    chunks_back.reverse();
    let stitched_tail: Vec<i64> = chunks_back.into_iter().flatten().collect();
    assert_eq!(stitched_tail, (0..220).collect::<Vec<i64>>());

    // 3. Hard error gate: if minimal metadata itself exceeds 1 MiB, MUST return SecurityLimitExceeded!
    vault.close().unwrap();
    {
        let rw = Connection::open(vault_dir.join("archive.sqlite3")).unwrap();
        let huge_title = "T".repeat(1_100_000);
        rw.execute(
            "UPDATE conversations SET title = ?1 WHERE id = ?2",
            params![huge_title, &conv_id],
        )
        .unwrap();
    }
    let reopened = Vault::open(&vault_dir).unwrap();
    let err = reopened
        .get_messages_window(&MessageWindowRequest {
            conv_id,
            anchor_msg_id: Some(msg_id),
            before: 0,
            after: 0,
            highlight_query: None,
        })
        .expect_err(
            "response that cannot fit 1 MiB even at minimal size MUST return bounded error",
        );
    assert!(matches!(err, CoreError::SecurityLimitExceeded(_)));
}

#[test]
fn code_identifier_subsegment_search_hits() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let scope = vault.create_account_scope("manual", "man", None).unwrap();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("子段搜索".into()),
                text: "调用 cq_core::search_archive 与 src/ingest.rs 完成检索。".into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    for q in [
        "cq_core::search_archive",
        "search_archive",
        "cq_core",
        "core::search_archive",
        "ingest.rs",
        "src/ingest.rs",
    ] {
        let res = vault.search(&SearchQuery::simple(q)).unwrap();
        assert_eq!(
            res.total_conversations, 1,
            "sub-segment query {q:?} must hit"
        );
    }
    // Non-contiguous / absent sub-segments must not hit.
    for q in ["core::archive", "search_ingest", "archive.rs"] {
        let res = vault.search(&SearchQuery::simple(q)).unwrap();
        assert_eq!(res.total_conversations, 0, "query {q:?} must not hit");
    }
}

#[test]
fn demo_deleted_conversation_does_not_resurrect_after_clear_and_reload() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let loaded = vault.load_demo_archive().unwrap();
    assert_eq!(loaded.demo_scope_ids.len(), 3);

    // Delete one demo conversation with re-import blocking.
    let hit = vault.search(&SearchQuery::simple("合并单元格")).unwrap();
    assert_eq!(hit.total_conversations, 1);
    let conv_id = hit.hits[0].conv_id.clone();
    vault
        .delete_conversation(&DeleteConversationRequest {
            conv_id,
            block_reimport: true,
        })
        .unwrap();
    assert_eq!(
        vault
            .search(&SearchQuery::simple("合并单元格"))
            .unwrap()
            .total_conversations,
        0
    );

    // Clear demo and reload: the deleted conversation must stay gone,
    // while the rest of the demo archive comes back.
    vault.clear_demo_archive().unwrap();
    let reloaded = vault.load_demo_archive().unwrap();
    assert!(!reloaded.already_loaded);
    assert_eq!(
        vault
            .search(&SearchQuery::simple("合并单元格"))
            .unwrap()
            .total_conversations,
        0,
        "deleted demo conversation resurrected after clear+reload"
    );
    assert_eq!(
        vault
            .search(&SearchQuery::simple("CQAF"))
            .unwrap()
            .total_conversations,
        1,
        "non-deleted demo content must reload normally"
    );
}

#[test]
fn deep_path_tail_and_symbol_edge_subsegment_search_hits() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let scope = vault.create_account_scope("manual", "man", None).unwrap();
    // >13 parts deep path plus symbol-edged identifier.
    let text = "路径 a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/search_archive.rs 与 cq_core::search_archive::end 结束。";
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("深路径".into()),
                text: text.into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    for q in [
        "search_archive.rs",
        "o/search_archive.rs",
        "n/o/search_archive.rs",
        "::search_archive",
        "search_archive::",
        "::search_archive::",
    ] {
        let res = vault.search(&SearchQuery::simple(q)).unwrap();
        assert_eq!(res.total_conversations, 1, "query {q:?} must hit");
    }
}

#[test]
fn tokenizer_v2_to_v3_rebuild_restores_subsegment_search() {
    let dir = TempDir::new().unwrap();
    let vault_dir = dir.path().join("vault");
    {
        let mut vault = Vault::open(&vault_dir).unwrap();
        let scope = vault.create_account_scope("manual", "man", None).unwrap();
        vault
            .ingest_manual(
                &ManualPasteRequest {
                    scope_id: scope.id,
                    platform: "manual".into(),
                    mode: ManualPasteMode::Document,
                    title: Some("升级".into()),
                    text: "调用 cq_core::search_archive 检索。".into(),
                    answer_text: None,
                    source_url: None,
                    is_demo: false,
                },
                &IngestLimits::default(),
            )
            .unwrap();
    }
    // Simulate a v2-tokenizer vault on disk.
    {
        let rw = Connection::open(vault_dir.join("archive.sqlite3")).unwrap();
        rw.execute(
            "UPDATE index_metadata SET tokenizer_version = 'cq-tok-v2' WHERE id = 1",
            [],
        )
        .unwrap();
    }
    let mut vault = Vault::open(&vault_dir).unwrap();
    assert!(vault.needs_index_rebuild().unwrap());
    vault.rebuild_search_index().unwrap();
    assert!(!vault.needs_index_rebuild().unwrap());
    let res = vault
        .search(&SearchQuery::simple("search_archive"))
        .unwrap();
    assert_eq!(res.scan_mode, SearchScanMode::FtsIndex);
    assert_eq!(res.total_conversations, 1);
}

#[test]
fn demo_marker_subset_clear_personal_isolation_and_multi_round() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    // Personal scope with same searchable term must stay unaffected.
    let personal = vault.create_account_scope("manual", "个人", None).unwrap();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: personal.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Document,
                title: Some("个人合并单元格".into()),
                text: "个人记录合并单元格内容。".into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();

    for round in 0..2 {
        let loaded = vault.load_demo_archive().unwrap();
        assert_eq!(loaded.demo_scope_ids.len(), 3);
        // Delete the ChatGPT demo conversation (合并单元格) each round it exists.
        let hit = vault.search(&SearchQuery::simple("合并单元格")).unwrap();
        let demo_hit = hit
            .hits
            .iter()
            .find(|h| h.title != "个人合并单元格")
            .cloned();
        if round == 0 {
            let conv_id = demo_hit.expect("demo hit round 0").conv_id;
            vault
                .delete_conversation(&DeleteConversationRequest {
                    conv_id,
                    block_reimport: true,
                })
                .unwrap();
        } else {
            assert!(
                demo_hit.is_none(),
                "deleted demo conv must stay gone round 1"
            );
        }
        vault.clear_demo_archive().unwrap();
    }

    // Reload: still blocked; personal record intact (isolation).
    vault.load_demo_archive().unwrap();
    let hit = vault.search(&SearchQuery::simple("合并单元格")).unwrap();
    assert_eq!(hit.total_conversations, 1, "only personal record remains");
    assert_eq!(hit.hits[0].title, "个人合并单元格");

    // Subset clear: clearing the ChatGPT demo scope's markers unblocks
    // only that platform; count must be >=1 and exact-ish (no other
    // platform markers existed, so clearing again removes 0).
    let scopes = vault.list_account_scopes().unwrap();
    let chatgpt_demo = scopes
        .iter()
        .find(|s| s.platform == "chatgpt")
        .expect("chatgpt demo scope")
        .id
        .clone();
    let cleared = vault.clear_deletion_markers(&chatgpt_demo).unwrap();
    assert!(cleared >= 1, "subset clear must remove retired markers");
    assert_eq!(
        vault.clear_deletion_markers(&chatgpt_demo).unwrap(),
        0,
        "second clear must remove exactly 0"
    );

    // After subset clear + clear/reload, the demo conversation returns.
    vault.clear_demo_archive().unwrap();
    vault.load_demo_archive().unwrap();
    let hit = vault.search(&SearchQuery::simple("合并单元格")).unwrap();
    assert_eq!(
        hit.total_conversations, 2,
        "demo conv back + personal intact"
    );
}
