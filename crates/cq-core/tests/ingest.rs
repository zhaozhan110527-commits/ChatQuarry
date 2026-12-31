use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use cq_core::domain::{
    CoreError, FileImportOptions, IdentityKeySource, ImportRunStatus, IngestLimits,
    ManualPasteMode, ManualPasteRequest, EXPERIMENTAL_NOTICE_EN, EXPERIMENTAL_NOTICE_ZH,
};
use cq_core::ingest::compute_legacy_unkeyed_account_tag;
use cq_core::storage::Vault;
use rusqlite::{params, Connection, OpenFlags};
use serde_json::Value;
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests")
        .join("fixtures")
}

fn open_ro_conn(vault: &Vault) -> Connection {
    Connection::open_with_flags(
        vault.vault_dir().join("archive.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open readonly sqlite")
}

fn open_rw_conn(vault: &Vault) -> Connection {
    Connection::open(vault.vault_dir().join("archive.sqlite3")).expect("open rw sqlite")
}

fn count_table(conn: &Connection, table: &str) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM {table}");
    conn.query_row(&sql, [], |r| r.get(0)).expect("count table")
}

fn assert_no_pii_anywhere_in_db(conn: &Connection, forbidden_substrings: &[&str]) {
    let text_queries = [
        "SELECT value FROM vault_meta",
        "SELECT display_name FROM account_scopes",
        "SELECT title FROM conversations",
        "SELECT COALESCE(source_url, '') FROM conversations",
        "SELECT source_id FROM source_refs",
        "SELECT COALESCE(body, '') FROM content_blocks",
        "SELECT metadata_json FROM content_blocks",
    ];
    for sql in text_queries {
        let mut stmt = conn.prepare(sql).expect("prepare pii scan");
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .expect("query pii scan");
        for row in rows {
            let val = row.expect("read pii scan");
            for needle in forbidden_substrings {
                assert!(
                    !val.contains(needle),
                    "forbidden string {needle:?} leaked in query {sql}"
                );
            }
        }
    }
}

fn build_zip_bytes(entries: &[(&str, &[u8], CompressionMethod, Option<u32>)]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        for &(name, data, method, unix_mode) in entries {
            let mut opts = SimpleFileOptions::default().compression_method(method);
            if let Some(mode) = unix_mode {
                opts = opts.unix_permissions(mode);
            }
            writer.start_file(name, opts).expect("start zip entry");
            writer.write_all(data).expect("write zip entry");
        }
        writer.finish().expect("finish zip");
    }
    cursor.into_inner()
}

fn assert_experimental_synthetic_disclosure(
    disclosure: &cq_core::domain::ExperimentalDisclosure,
    expected_demo: bool,
) {
    assert_eq!(disclosure.status, "experimental");
    assert_eq!(disclosure.evidence, "synthetic_only");
    assert!(!disclosure.real_export_verified);
    assert!(disclosure.synthetic_tested);
    assert_eq!(disclosure.is_demo, expected_demo);
    assert_eq!(disclosure.notice_zh, EXPERIMENTAL_NOTICE_ZH);
    assert_eq!(disclosure.notice_en, EXPERIMENTAL_NOTICE_EN);
}

fn assert_chatgpt_real_disclosure(
    disclosure: &cq_core::domain::ExperimentalDisclosure,
    expected_demo: bool,
) {
    if expected_demo {
        // Demo archive is synthetic fixtures, never a real export.
        assert_experimental_synthetic_disclosure(disclosure, true);
        return;
    }
    assert_eq!(disclosure.status, "experimental");
    assert_eq!(disclosure.evidence, "real_export_verified");
    assert!(disclosure.real_export_verified);
    assert!(disclosure.synthetic_tested);
    assert!(!disclosure.is_demo);
}

#[test]
fn manual_paste_three_modes_and_never_merges_identical_pastes() {
    let dir = TempDir::new().expect("tempdir");
    let mut vault = Vault::open(dir.path().join("vault")).expect("open vault");
    let scope = vault
        .create_account_scope("manual", "本地手动归档", None)
        .expect("create manual scope");
    let limits = IngestLimits::default();

    // 1. Fragment mode
    let frag_req = ManualPasteRequest {
        scope_id: scope.id.clone(),
        platform: "manual".to_string(),
        mode: ManualPasteMode::Fragment,
        title: Some("单条提示词片段".to_string()),
        text: "请总结这篇论文的核心方法与实验结论。".to_string(),
        answer_text: None,
        source_url: Some("https://example.invalid/chat/123".to_string()),
        is_demo: false,
    };
    let r1 = vault
        .ingest_manual(&frag_req, &limits)
        .expect("ingest fragment");
    assert_eq!(r1.status, ImportRunStatus::Committed);
    assert_eq!(r1.source_kind, "manual_fragment");
    assert!(r1.disclosure.is_none());
    assert_eq!(r1.inserted_conversations, 1);
    assert_eq!(r1.inserted_messages, 1);

    // Identical second paste MUST create a second independent record (never silently merged).
    let r1_dup = vault
        .ingest_manual(&frag_req, &limits)
        .expect("ingest second identical fragment");
    assert_eq!(r1_dup.inserted_conversations, 1);
    assert_eq!(r1_dup.inserted_messages, 1);

    // 2. Q&A mode (explicit user question + assistant answer)
    let qa_req = ManualPasteRequest {
        scope_id: scope.id.clone(),
        platform: "kimi".to_string(),
        mode: ManualPasteMode::Qa,
        title: Some("Kimi 论文摘要问答".to_string()),
        text: "中文两字词搜索为什么容易漏召回？".to_string(),
        answer_text: Some("因为默认 trigram 或空白分词器无法正确切分中文双字词。".to_string()),
        source_url: Some("https://user:secret@example.invalid/bad".to_string()),
        is_demo: false,
    };
    let r2 = vault.ingest_manual(&qa_req, &limits).expect("ingest qa");
    assert_eq!(r2.source_kind, "manual_qa");
    assert!(r2.disclosure.is_none());
    assert_eq!(r2.inserted_conversations, 1);
    assert_eq!(r2.inserted_messages, 2);

    // Missing answer_text in Q&A mode must fail.
    let mut bad_qa = qa_req.clone();
    bad_qa.answer_text = None;
    assert!(matches!(
        vault.ingest_manual(&bad_qa, &limits),
        Err(CoreError::InvalidInput(_))
    ));

    // 3. Document mode (raw text, role unknown, completeness unknown)
    let doc_req = ManualPasteRequest {
        scope_id: scope.id.clone(),
        platform: "manual".to_string(),
        mode: ManualPasteMode::Document,
        title: None,
        text: "# 会议记录\n未标注角色的大段文本\nUser: 即使出现前缀也不强行拆角色".to_string(),
        answer_text: None,
        source_url: Some("javascript:alert(1)".to_string()),
        is_demo: false,
    };
    let r3 = vault
        .ingest_manual(&doc_req, &limits)
        .expect("ingest document");
    assert_eq!(r3.source_kind, "manual_document");
    assert!(r3.disclosure.is_none());
    assert_eq!(r3.inserted_conversations, 1);
    assert_eq!(r3.inserted_messages, 1);

    let ro = open_ro_conn(&vault);
    assert_eq!(count_table(&ro, "conversations"), 4);
    assert_eq!(count_table(&ro, "messages"), 5);

    // Verify URLs with credentials or javascript: were sanitized to NULL.
    let valid_urls: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM conversations WHERE source_url = 'https://example.invalid/chat/123'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(valid_urls, 2);
    let unsafe_urls: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM conversations WHERE source_url LIKE '%secret%' OR source_url LIKE 'javascript:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(unsafe_urls, 0);

    // Verify fragment & document roles are 'unknown' and QA roles are 'user' + 'assistant'.
    let unknown_role_count: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE role = 'unknown'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(unknown_role_count, 3);
    let qa_roles: Vec<String> = {
        let mut stmt = ro
            .prepare("SELECT role FROM messages WHERE role IN ('user', 'assistant') ORDER BY position, role")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(qa_roles, vec!["assistant".to_string(), "user".to_string()]);
}

#[test]
fn text_and_markdown_file_imports_strip_bom_and_dedupe_retry() {
    let dir = TempDir::new().expect("tempdir");
    let mut vault = Vault::open(dir.path().join("vault")).expect("open vault");
    let scope = vault
        .create_account_scope("manual", "文档导入空间", None)
        .expect("create manual scope");

    let plain_path = fixtures_root().join("manual/sample_plain.txt");
    let md_path = fixtures_root().join("manual/sample_note.md");

    let opts = FileImportOptions::for_scope(&scope.id);
    let preview = vault
        .preview_file_import(&plain_path, &opts)
        .expect("preview txt");
    assert_eq!(preview.detected_platform, "manual");
    assert_eq!(preview.source_kind, "text_file");
    assert!(preview.disclosure.is_none());
    assert_eq!(preview.conversation_count, 1);
    assert_eq!(preview.message_count, 1);

    let r_txt = vault.ingest_file(&plain_path, &opts).expect("import txt");
    assert_eq!(r_txt.inserted_conversations, 1);
    assert_eq!(r_txt.inserted_messages, 1);
    assert!(r_txt.disclosure.is_none());

    // Retry same TXT file with fast-skip disabled AND enabled -> 0 duplicates.
    let mut no_skip = opts.clone();
    no_skip.allow_fast_skip = false;
    let r_txt_retry = vault.ingest_file(&plain_path, &no_skip).expect("retry txt");
    assert!(!r_txt_retry.fast_skipped);
    assert_eq!(r_txt_retry.inserted_conversations, 0);
    assert_eq!(r_txt_retry.inserted_messages, 0);
    assert_eq!(r_txt_retry.skipped_conversations, 1);

    let r_txt_fast = vault
        .ingest_file(&plain_path, &opts)
        .expect("fast skip txt");
    assert!(r_txt_fast.fast_skipped);
    assert_eq!(r_txt_fast.inserted_conversations, 0);

    // Import Markdown note
    let r_md = vault.ingest_file(&md_path, &opts).expect("import md");
    assert_eq!(r_md.source_kind, "markdown_file");
    assert_eq!(r_md.inserted_conversations, 1);
    assert_eq!(r_md.inserted_messages, 1);

    let ro = open_ro_conn(&vault);
    assert_eq!(count_table(&ro, "conversations"), 2);
    assert_eq!(count_table(&ro, "messages"), 2);

    // Verify BOM was stripped from sample_plain.txt body and Markdown code fence preserved.
    let txt_body: String = ro
        .query_row(
            "SELECT cb.body FROM content_blocks cb
             JOIN message_revisions r ON r.id = cb.rev
             JOIN messages m ON m.id = r.msg
             JOIN conversations c ON c.id = m.conv
             WHERE c.title = 'sample_plain'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!txt_body.starts_with('\u{FEFF}'));
    assert!(txt_body.starts_with("普通纯文本记录（含 UTF-8 BOM）"));

    let md_body: String = ro
        .query_row(
            "SELECT cb.body FROM content_blocks cb
             JOIN message_revisions r ON r.id = cb.rev
             JOIN messages m ON m.id = r.msg
             JOIN conversations c ON c.id = m.conv
             WHERE c.title = 'sample_note'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(md_body.contains("```rust"));
    assert!(md_body.contains("println!(\"ChatQuarry local-first archive\");"));
}

#[test]
fn chatgpt_synthetic_sharded_zip_10x_reimport_incremental_and_older_protection() {
    let dir = TempDir::new().expect("tempdir");
    let mut vault = Vault::open(dir.path().join("vault")).expect("open vault");
    let scope = vault
        .create_account_scope("chatgpt", "ChatGPT 合成账号", None)
        .expect("create scope");

    let zip_path = fixtures_root().join("chatgpt/export_sharded.zip");
    let v1_json = fixtures_root().join("chatgpt/export_v1.json");
    let v2_json = fixtures_root().join("chatgpt/export_v2_incremental.json");
    let v0_json = fixtures_root().join("chatgpt/export_v0_older.json");

    let opts = FileImportOptions::for_scope(&scope.id);

    // 1. Non-mutating preview
    let preview = vault
        .preview_file_import(&zip_path, &opts)
        .expect("preview zip");
    assert_eq!(preview.detected_platform, "chatgpt");
    assert_eq!(preview.source_kind, "official_export_zip");
    assert_eq!(preview.conversation_count, 2);
    assert_eq!(preview.message_count, 7);
    assert!(preview.has_strong_account_tag);
    assert!(!preview.scope_conflict);
    assert_chatgpt_real_disclosure(preview.disclosure.as_ref().expect("disclosure"), false);
    assert_eq!(count_table(&open_ro_conn(&vault), "conversations"), 0);

    // 2. Import sharded ZIP
    let r1 = vault
        .ingest_file(&zip_path, &opts)
        .expect("import chatgpt zip");
    assert_eq!(r1.status, ImportRunStatus::Committed);
    assert!(!r1.fast_skipped);
    assert_eq!(r1.inserted_conversations, 2);
    assert_eq!(r1.inserted_messages, 7);
    assert_chatgpt_real_disclosure(r1.disclosure.as_ref().expect("disclosure"), false);

    {
        let ro = open_ro_conn(&vault);
        assert_eq!(count_table(&ro, "conversations"), 2);
        // 7 visible messages + 2 structural root nodes (`n-root`, `n2-root`) = 9
        assert_eq!(count_table(&ro, "messages"), 9);

        // Verify sibling branches & consecutive "继续" messages
        let sibling_v1_active: i64 = ro
            .query_row(
                "SELECT active FROM messages WHERE native_id = 'n-a1-v1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let sibling_v2_active: i64 = ro
            .query_row(
                "SELECT active FROM messages WHERE native_id = 'n-a1-v2'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sibling_v1_active, 0);
        assert_eq!(sibling_v2_active, 1);

        let continue_count: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM content_blocks WHERE body = '继续'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(continue_count, 2);

        // Verify missing image + file attachment blocks preserved
        let missing_media: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM content_blocks WHERE availability = 'missing' AND kind IN ('image_ref', 'file_ref')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(missing_media, 2);

        // Strong account_tag bound, while raw email & user id never persisted in plaintext
        let has_tag: bool = ro
            .query_row(
                "SELECT account_tag IS NOT NULL FROM account_scopes WHERE id = ?1",
                params![&scope.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(has_tag);
        assert_no_pii_anywhere_in_db(
            &ro,
            &[
                "redacted@example.invalid",
                "synth-cgpt-acct-1",
                "Synthetic User",
            ],
        );
    }

    // 3. 10x duplicate re-import (5x fast-skip on ZIP, 5x full item-level on JSON/ZIP) -> 0 new rows!
    for i in 0..10 {
        let mut re_opts = FileImportOptions::for_scope(&scope.id);
        re_opts.allow_fast_skip = i < 5;
        let path = if i % 2 == 0 { &zip_path } else { &v1_json };
        let r = vault
            .ingest_file(path, &re_opts)
            .expect("re-import chatgpt");
        assert_eq!(r.inserted_conversations, 0);
        assert_eq!(r.inserted_messages, 0);
        assert_eq!(r.updated_messages, 0);
        assert_eq!(r.conflict_revisions, 0);
    }
    assert_eq!(count_table(&open_ro_conn(&vault), "conversations"), 2);
    assert_eq!(count_table(&open_ro_conn(&vault), "messages"), 9);

    // 4. Mutate conversation_user_state before incremental import -> MUST NOT be overwritten!
    {
        let rw = open_rw_conn(&vault);
        rw.execute(
            "UPDATE conversation_user_state
             SET favorite = 1, local_title = '用户自定义标题-不可覆盖'
             WHERE conv = (SELECT id FROM conversations WHERE native_id = 'conv-cgpt-001')",
            [],
        )
        .unwrap();
    }

    // 5. Incremental v2 import
    let r2 = vault
        .ingest_file(&v2_json, &opts)
        .expect("import chatgpt v2");
    assert_eq!(r2.inserted_conversations, 1); // conv-cgpt-003
    assert_eq!(r2.updated_conversations, 1); // conv-cgpt-001
    assert_eq!(r2.skipped_conversations, 1); // conv-cgpt-002
    assert_eq!(r2.inserted_messages, 3); // n-a3 + n3-u1 + n3-a1
    assert_eq!(r2.updated_messages, 1); // n-a1-v2 newer revision
    assert_eq!(r2.conflict_revisions, 0);

    {
        let ro = open_ro_conn(&vault);
        assert_eq!(count_table(&ro, "conversations"), 3);
        assert_eq!(count_table(&ro, "messages"), 12);

        // User state untouched
        let (fav, local_title): (i64, Option<String>) = ro
            .query_row(
                "SELECT favorite, local_title FROM conversation_user_state
                 WHERE conv = (SELECT id FROM conversations WHERE native_id = 'conv-cgpt-001')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(fav, 1);
        assert_eq!(local_title.as_deref(), Some("用户自定义标题-不可覆盖"));

        // n-a1-v2 has history + current revisions
        let rev_states: Vec<(i64, String)> = {
            let mut stmt = ro
                .prepare(
                    "SELECT r.seq, r.state FROM message_revisions r
                     JOIN messages m ON m.id = r.msg
                     WHERE m.native_id = 'n-a1-v2'
                     ORDER BY r.seq",
                )
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert_eq!(
            rev_states,
            vec![(1, "history".to_string()), (2, "current".to_string())]
        );

        // Active node moved to n-a3
        let active_native: String = ro
            .query_row(
                "SELECT m.native_id FROM conversations c
                 JOIN messages m ON m.id = c.active_node
                 WHERE c.native_id = 'conv-cgpt-001'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(active_native, "n-a3");
    }

    // 6. Older v0 snapshot MUST NOT roll back current revision, title, updated_at, or active_node
    let r0 = vault
        .ingest_file(&v0_json, &opts)
        .expect("import chatgpt v0");
    assert_eq!(r0.updated_messages, 0);
    assert_eq!(r0.conflict_revisions, 0);
    assert!(r0
        .warning_codes
        .iter()
        .any(|w| w == "older_snapshot_preserved_as_history"));

    // Re-importing older v0 without fast-skip does not duplicate history revision
    let mut no_skip = opts.clone();
    no_skip.allow_fast_skip = false;
    let _ = vault
        .ingest_file(&v0_json, &no_skip)
        .expect("re-import chatgpt v0");

    {
        let ro = open_ro_conn(&vault);
        let (title, active_native): (String, String) = ro
            .query_row(
                "SELECT c.title, m.native_id FROM conversations c
                 JOIN messages m ON m.id = c.active_node
                 WHERE c.native_id = 'conv-cgpt-001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(title, "Python 处理 Excel 合并单元格（修订标题）");
        assert_eq!(active_native, "n-a3");

        let current_body: String = ro
            .query_row(
                "SELECT cb.body FROM content_blocks cb
                 JOIN message_revisions r ON r.id = cb.rev
                 JOIN messages m ON m.id = r.msg
                 WHERE m.native_id = 'n-a1-v2' AND r.state = 'current'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(current_body.contains("更新后修订版本"));

        let total_revs: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM message_revisions r
                 JOIN messages m ON m.id = r.msg
                 WHERE m.native_id = 'n-a1-v2'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(total_revs, 3); // v1 history + v2 current + v0 history (no duplicates)
    }
}

#[test]
fn deepseek_synthetic_zip_think_visibility_conflict_and_older_protection() {
    let dir = TempDir::new().expect("tempdir");
    let mut vault = Vault::open(dir.path().join("vault")).expect("open vault");
    let scope = vault
        .create_account_scope("deepseek", "DeepSeek 合成账号", None)
        .expect("create scope");

    let zip_path = fixtures_root().join("deepseek/export_v1.zip");
    let v1_json = fixtures_root().join("deepseek/export_v1.json");
    let v2_json = fixtures_root().join("deepseek/export_v2_incremental.json");
    let v0_json = fixtures_root().join("deepseek/export_v0_older.json");
    let opts = FileImportOptions::for_scope(&scope.id);

    let preview = vault
        .preview_file_import(&zip_path, &opts)
        .expect("preview ds");
    assert_eq!(preview.detected_platform, "deepseek");
    assert_eq!(preview.conversation_count, 2);
    assert_eq!(preview.message_count, 7);
    assert!(preview.has_strong_account_tag);
    assert_experimental_synthetic_disclosure(
        preview.disclosure.as_ref().expect("disclosure"),
        false,
    );

    let r1 = vault.ingest_file(&zip_path, &opts).expect("import ds zip");
    assert_eq!(r1.inserted_conversations, 2);
    assert_eq!(r1.inserted_messages, 7);

    {
        let ro = open_ro_conn(&vault);
        // 7 visible messages + 1 structural root (`ds-root`) = 8
        assert_eq!(count_table(&ro, "messages"), 8);

        // THINK blocks are collapsed and NOT default searchable
        let think_ok: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM content_blocks
                 WHERE kind = 'reasoning' AND visibility = 'collapsed' AND searchable = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(think_ok, 2);

        // SEARCH citation + missing PDF file_ref + LaTeX preserved
        let citation_count: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM content_blocks WHERE kind = 'citation'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(citation_count, 1);

        let pdf_missing: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM content_blocks WHERE kind = 'file_ref' AND availability = 'missing' AND body = 'synthetic_ir_notes.pdf'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pdf_missing, 1);

        let latex_preserved: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM content_blocks WHERE body LIKE '%\\text{IDF}%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(latex_preserved, 1);

        assert_no_pii_anywhere_in_db(&ro, &["ds-redacted@example.invalid", "synth-ds-acct-1"]);
    }

    // 10x duplicate re-import -> 0 new rows
    for i in 0..10 {
        let mut re_opts = FileImportOptions::for_scope(&scope.id);
        re_opts.allow_fast_skip = i < 5;
        let path = if i % 2 == 0 { &zip_path } else { &v1_json };
        let r = vault.ingest_file(path, &re_opts).expect("re-import ds");
        assert_eq!(r.inserted_conversations, 0);
        assert_eq!(r.inserted_messages, 0);
        assert_eq!(r.conflict_revisions, 0);
    }

    // Incremental v2: conv-ds-003 new, ds-a1-v2 upgraded, ds2-a1 same-timestamp conflict
    let r2 = vault.ingest_file(&v2_json, &opts).expect("import ds v2");
    assert_eq!(r2.inserted_conversations, 1);
    assert_eq!(r2.updated_conversations, 2); // conv-ds-001 updated + conv-ds-002 conflict
    assert_eq!(r2.inserted_messages, 3); // ds-a3 + ds3-u1 + ds3-a1
    assert_eq!(r2.updated_messages, 1); // ds-a1-v2
    assert_eq!(r2.conflict_revisions, 1); // ds2-a1
    assert!(r2
        .warning_codes
        .iter()
        .any(|w| w == "revision_timestamp_conflict"));

    // Re-importing v2 without fast-skip MUST NOT duplicate the conflict revision!
    let mut no_skip = opts.clone();
    no_skip.allow_fast_skip = false;
    let r2_again = vault
        .ingest_file(&v2_json, &no_skip)
        .expect("re-import ds v2");
    assert_eq!(r2_again.conflict_revisions, 0);
    assert_eq!(r2_again.inserted_messages, 0);

    {
        let ro = open_ro_conn(&vault);
        let conflict_rows: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM message_revisions r
                 JOIN messages m ON m.id = r.msg
                 WHERE m.native_id = 'ds2-a1' AND r.state = 'conflict'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(conflict_rows, 1);

        // Original current revision of ds2-a1 must NOT be overwritten on timestamp tie
        let ds2_current: String = ro
            .query_row(
                "SELECT cb.body FROM content_blocks cb
                 JOIN message_revisions r ON r.id = cb.rev
                 JOIN messages m ON m.id = r.msg
                 WHERE m.native_id = 'ds2-a1' AND r.state = 'current'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(ds2_current.contains("因为 SQLite 同一时刻只允许一个写事务"));
    }

    // Older v0 snapshot does not roll back conv-ds-001
    let r0 = vault.ingest_file(&v0_json, &opts).expect("import ds v0");
    assert_eq!(r0.updated_messages, 0);
    assert!(r0
        .warning_codes
        .iter()
        .any(|w| w == "older_snapshot_preserved_as_history"));

    let ro = open_ro_conn(&vault);
    let ds1_active: String = ro
        .query_row(
            "SELECT m.native_id FROM conversations c
             JOIN messages m ON m.id = c.active_node
             WHERE c.native_id = 'conv-ds-001'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ds1_active, "ds-a3");
}

#[test]
fn claude_synthetic_zip_artifacts_partial_export_10x_reimport_and_older_protection() {
    let dir = TempDir::new().expect("tempdir");
    let mut vault = Vault::open(dir.path().join("vault")).expect("open vault");
    let scope = vault
        .create_account_scope("claude", "Claude 合成账号", None)
        .expect("create scope");

    let zip_path = fixtures_root().join("claude/export_v1.zip");
    let v1_json = fixtures_root().join("claude/export_v1.json");
    let v2_json = fixtures_root().join("claude/export_v2_incremental.json");
    let v0_json = fixtures_root().join("claude/export_v0_older.json");
    let opts = FileImportOptions::for_scope(&scope.id);

    let preview = vault
        .preview_file_import(&zip_path, &opts)
        .expect("preview claude");
    assert_eq!(preview.detected_platform, "claude");
    assert_eq!(preview.conversation_count, 2);
    assert_eq!(preview.message_count, 7);
    assert!(preview.has_strong_account_tag);
    assert_experimental_synthetic_disclosure(
        preview.disclosure.as_ref().expect("disclosure"),
        false,
    );

    let r1 = vault
        .ingest_file(&zip_path, &opts)
        .expect("import claude zip");
    assert_eq!(r1.inserted_conversations, 2);
    assert_eq!(r1.inserted_messages, 7);

    {
        let ro = open_ro_conn(&vault);
        assert_eq!(count_table(&ro, "conversations"), 2);
        assert_eq!(count_table(&ro, "messages"), 7);

        // Verify artifact, thinking, attachments, files, partial flag, and project source_ref
        let artifact_count: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM content_blocks WHERE kind = 'artifact' AND language = 'json' AND searchable = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(artifact_count, 1);

        let thinking_collapsed: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM content_blocks WHERE kind = 'reasoning' AND visibility = 'collapsed' AND searchable = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(thinking_collapsed, 1);

        let partial_conv: String = ro
            .query_row(
                "SELECT completeness FROM conversations WHERE native_id = 'conv-claude-002'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(partial_conv, "partial");

        let proj_ref: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM source_refs WHERE namespace = 'claude_project' AND source_id = 'proj-sec-001'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(proj_ref, 1);

        assert_no_pii_anywhere_in_db(
            &ro,
            &[
                "claude-redacted@example.invalid",
                "synth-claude-acct-1",
                "Synthetic Claude User",
                "Ignored Synthetic Project",
            ],
        );
    }

    // 10x duplicate re-import -> 0 new rows
    for i in 0..10 {
        let mut re_opts = FileImportOptions::for_scope(&scope.id);
        re_opts.allow_fast_skip = i < 5;
        let path = if i % 2 == 0 { &zip_path } else { &v1_json };
        let r = vault.ingest_file(path, &re_opts).expect("re-import claude");
        assert_eq!(r.inserted_conversations, 0);
        assert_eq!(r.inserted_messages, 0);
    }

    // Incremental v2
    let r2 = vault
        .ingest_file(&v2_json, &opts)
        .expect("import claude v2");
    assert_eq!(r2.inserted_conversations, 1); // conv-claude-003
    assert_eq!(r2.updated_conversations, 1); // conv-claude-001
    assert_eq!(r2.inserted_messages, 3); // cl-a3 + cl3-u1 + cl3-a1
    assert_eq!(r2.updated_messages, 1); // cl-a1-v2

    // Older v0 must not roll back conv-claude-001
    let r0 = vault
        .ingest_file(&v0_json, &opts)
        .expect("import claude v0");
    assert_eq!(r0.updated_messages, 0);
    assert!(r0
        .warning_codes
        .iter()
        .any(|w| w == "older_snapshot_preserved_as_history"));

    let ro = open_ro_conn(&vault);
    let active_native: String = ro
        .query_row(
            "SELECT m.native_id FROM conversations c
             JOIN messages m ON m.id = c.active_node
             WHERE c.native_id = 'conv-claude-001'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(active_native, "cl-a3");
}

#[test]
fn cross_account_isolation_platform_ownership_and_demo_marker() {
    let dir = TempDir::new().expect("tempdir");
    let mut vault = Vault::open(dir.path().join("vault")).expect("open vault");

    let cgpt_personal = vault
        .create_account_scope("chatgpt", "个人 ChatGPT", None)
        .expect("personal scope");
    let cgpt_work = vault
        .create_account_scope("chatgpt", "工作 ChatGPT", None)
        .expect("work scope");
    let ds_scope = vault
        .create_account_scope("deepseek", "个人 DeepSeek", None)
        .expect("ds scope");

    let cgpt_json = fixtures_root().join("chatgpt/export_v1.json");
    let cgpt_zip = fixtures_root().join("chatgpt/export_sharded.zip");

    // 1. Same JSON imported into two ChatGPT scopes stays completely isolated (2 + 2 = 4 convs)
    let r_p = vault
        .ingest_file(&cgpt_json, &FileImportOptions::for_scope(&cgpt_personal.id))
        .expect("personal import");
    let r_w = vault
        .ingest_file(&cgpt_json, &FileImportOptions::for_scope(&cgpt_work.id))
        .expect("work import");
    assert_eq!(r_p.inserted_conversations, 2);
    assert_eq!(r_w.inserted_conversations, 2);
    assert_eq!(count_table(&open_ro_conn(&vault), "conversations"), 4);

    // 2. Wrong platform scope rejected with OwnershipViolation
    let wrong_platform = vault.ingest_file(&cgpt_json, &FileImportOptions::for_scope(&ds_scope.id));
    assert!(matches!(
        wrong_platform,
        Err(CoreError::OwnershipViolation(_))
    ));

    // 3. Strong account tag binds to personal scope; same tag rejected on work scope
    vault
        .ingest_file(&cgpt_zip, &FileImportOptions::for_scope(&cgpt_personal.id))
        .expect("bind tag on personal");

    let work_preview = vault
        .preview_file_import(&cgpt_zip, &FileImportOptions::for_scope(&cgpt_work.id))
        .expect("preview conflict");
    assert!(work_preview.scope_conflict);

    let same_tag_other_scope =
        vault.ingest_file(&cgpt_zip, &FileImportOptions::for_scope(&cgpt_work.id));
    assert!(matches!(
        same_tag_other_scope,
        Err(CoreError::AccountScopeConflict)
    ));

    // Different strong account ID into already-bound personal scope -> AccountScopeConflict
    let acct2_zip_path = dir.path().join("cgpt_acct2.zip");
    let conv_bytes = fs::read(&cgpt_json).unwrap();
    let acct2_zip = build_zip_bytes(&[
        (
            "conversations.json",
            &conv_bytes,
            CompressionMethod::Deflated,
            None,
        ),
        (
            "user.json",
            br#"{"id":"synth-cgpt-acct-OTHER","email":"other@example.invalid"}"#,
            CompressionMethod::Deflated,
            None,
        ),
    ]);
    fs::write(&acct2_zip_path, acct2_zip).unwrap();
    let diff_tag_same_scope = vault.ingest_file(
        &acct2_zip_path,
        &FileImportOptions::for_scope(&cgpt_personal.id),
    );
    assert!(matches!(
        diff_tag_same_scope,
        Err(CoreError::AccountScopeConflict)
    ));

    // 4. Demo flag isolation check
    let demo_scope = vault
        .create_account_scope("chatgpt", "演示档案", None)
        .expect("demo scope");
    let mut demo_opts = FileImportOptions::for_scope(&demo_scope.id);
    demo_opts.is_demo = true;
    let demo_report = vault
        .ingest_file(&cgpt_json, &demo_opts)
        .expect("demo import");
    assert!(demo_report.is_demo);
    assert_experimental_synthetic_disclosure(
        demo_report.disclosure.as_ref().expect("disclosure"),
        true,
    );
}

#[test]
fn malformed_unknown_cycle_and_combined_db_cycle_rejected_atomically() {
    let dir = TempDir::new().expect("tempdir");
    let mut vault = Vault::open(dir.path().join("vault")).expect("open vault");
    let cgpt_scope = vault
        .create_account_scope("chatgpt", "异常回归空间", None)
        .expect("scope");
    let manual_scope = vault
        .create_account_scope("manual", "文本异常空间", None)
        .expect("manual scope");

    let inv = fixtures_root().join("invalid");
    let opts = FileImportOptions::for_scope(&cgpt_scope.id);

    // 1. Truncated malformed JSON
    let err_malformed = vault.ingest_file(inv.join("malformed.json"), &opts);
    assert!(matches!(err_malformed, Err(CoreError::MalformedInput(_))));

    // 2. Unknown valid JSON format MUST reject (never silent 0-row import!)
    let err_unknown = vault.ingest_file(inv.join("unknown_format.json"), &opts);
    assert!(matches!(err_unknown, Err(CoreError::UnsupportedFormat(_))));

    // 3. 3-node cycle tree rejected before any write
    let err_cycle = vault.ingest_file(inv.join("cycle_tree.json"), &opts);
    assert!(matches!(err_cycle, Err(CoreError::CycleDetected)));

    // 4. Invalid UTF-8 text file rejected
    let err_utf8 = vault.ingest_file(
        inv.join("invalid_utf8.txt"),
        &FileImportOptions::for_scope(&manual_scope.id),
    );
    assert!(matches!(err_utf8, Err(CoreError::MalformedInput(_))));

    // Verify 0 rows written on all rejected inputs
    assert_eq!(count_table(&open_ro_conn(&vault), "conversations"), 0);
    assert_eq!(count_table(&open_ro_conn(&vault), "messages"), 0);

    // 5. Combined DB + incoming incremental cycle (`A -> B` in DB, incoming tries `B -> C -> A` / `A -> C`)
    let base_path = dir.path().join("base.json");
    fs::write(
        &base_path,
        r#"[{
            "conversation_id": "comb-cycle-1",
            "title": "组合环路基础",
            "create_time": 1735689600.0,
            "update_time": 1735689650.0,
            "current_node": "m-b",
            "mapping": {
                "m-a": { "id": "m-a", "parent": null, "children": ["m-b"], "message": { "id": "m-a", "author": {"role":"user"}, "content": {"content_type":"text","parts":["A"]} } },
                "m-b": { "id": "m-b", "parent": "m-a", "children": [], "message": { "id": "m-b", "author": {"role":"assistant"}, "content": {"content_type":"text","parts":["B"]} } }
            }
        }]"#,
    )
    .unwrap();
    vault.ingest_file(&base_path, &opts).expect("ingest base");
    assert_eq!(count_table(&open_ro_conn(&vault), "messages"), 2);

    // Incoming tries to re-parent existing `m-a` under new `m-c`, where `m-c` is child of existing `m-b`
    // (incoming alone is acyclic: `m-b -> m-c -> m-a`, but combined with DB `m-a -> m-b` forms a cycle!)
    let inc_cycle_path = dir.path().join("inc_cycle.json");
    fs::write(
        &inc_cycle_path,
        r#"[{
            "conversation_id": "comb-cycle-1",
            "title": "组合环路增量",
            "create_time": 1735689600.0,
            "update_time": 1735689700.0,
            "current_node": "m-c",
            "mapping": {
                "m-b": { "id": "m-b", "parent": null, "children": ["m-c"], "message": { "id": "m-b", "author": {"role":"assistant"}, "content": {"content_type":"text","parts":["B"]} } },
                "m-c": { "id": "m-c", "parent": "m-b", "children": ["m-a"], "message": { "id": "m-c", "author": {"role":"user"}, "content": {"content_type":"text","parts":["C"]} } },
                "m-a": { "id": "m-a", "parent": "m-c", "children": [], "message": { "id": "m-a", "author": {"role":"user"}, "content": {"content_type":"text","parts":["A"]} } }
            }
        }]"#,
    )
    .unwrap();
    let combined_err = vault.ingest_file(&inc_cycle_path, &opts);
    assert!(matches!(combined_err, Err(CoreError::CycleDetected)));
    // Batch rolled back cleanly: m-c was NOT persisted!
    assert_eq!(count_table(&open_ro_conn(&vault), "messages"), 2);
}

#[test]
fn hostile_zips_and_exact_security_boundaries() {
    let dir = TempDir::new().expect("tempdir");
    let mut vault = Vault::open(dir.path().join("vault")).expect("open vault");
    let scope = vault
        .create_account_scope("chatgpt", "安全边界测试", None)
        .expect("scope");
    let valid_conv = fs::read(fixtures_root().join("chatgpt/export_v1.json")).unwrap();
    let opts = FileImportOptions::for_scope(&scope.id);

    // 1. Zip Slip traversal
    let slip_path = dir.path().join("slip.zip");
    fs::write(
        &slip_path,
        build_zip_bytes(&[(
            "../../evil.json",
            &valid_conv,
            CompressionMethod::Deflated,
            None,
        )]),
    )
    .unwrap();
    assert!(matches!(
        vault.ingest_file(&slip_path, &opts),
        Err(CoreError::SecurityLimitExceeded(_))
    ));

    // 2. Absolute path in ZIP
    let abs_path = dir.path().join("abs.zip");
    fs::write(
        &abs_path,
        build_zip_bytes(&[(
            "/etc/conversations.json",
            &valid_conv,
            CompressionMethod::Deflated,
            None,
        )]),
    )
    .unwrap();
    assert!(matches!(
        vault.ingest_file(&abs_path, &opts),
        Err(CoreError::SecurityLimitExceeded(_))
    ));

    // 3. Windows drive prefix in ZIP
    let drive_path = dir.path().join("drive.zip");
    fs::write(
        &drive_path,
        build_zip_bytes(&[(
            "C:\\conversations.json",
            &valid_conv,
            CompressionMethod::Deflated,
            None,
        )]),
    )
    .unwrap();
    assert!(matches!(
        vault.ingest_file(&drive_path, &opts),
        Err(CoreError::SecurityLimitExceeded(_))
    ));

    // 4. POSIX symlink entry in ZIP (true S_IFLNK = 0o120000 via add_symlink)
    let symlink_zip_path = dir.path().join("symlink_entry.zip");
    {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut cursor);
            writer
                .add_symlink(
                    "conversations.json",
                    "/etc/passwd",
                    SimpleFileOptions::default(),
                )
                .expect("write symlink zip entry");
            writer.finish().expect("finish symlink zip");
        }
        fs::write(&symlink_zip_path, cursor.into_inner()).unwrap();
    }
    assert!(matches!(
        vault.ingest_file(&symlink_zip_path, &opts),
        Err(CoreError::SymlinkRejected)
    ));

    // 5. Duplicate case-insensitive ZIP entries
    let dup_path = dir.path().join("dup.zip");
    fs::write(
        &dup_path,
        build_zip_bytes(&[
            (
                "conversations.json",
                &valid_conv,
                CompressionMethod::Deflated,
                None,
            ),
            (
                "Conversations.json",
                &valid_conv,
                CompressionMethod::Deflated,
                None,
            ),
        ]),
    )
    .unwrap();
    assert!(matches!(
        vault.ingest_file(&dup_path, &opts),
        Err(CoreError::SecurityLimitExceeded(_))
    ));

    // 6. Recursive archive inside ZIP
    let nested_path = dir.path().join("nested.zip");
    fs::write(
        &nested_path,
        build_zip_bytes(&[
            (
                "conversations.json",
                &valid_conv,
                CompressionMethod::Deflated,
                None,
            ),
            ("inner.zip", b"PK\x05\x06", CompressionMethod::Stored, None),
        ]),
    )
    .unwrap();
    assert!(matches!(
        vault.ingest_file(&nested_path, &opts),
        Err(CoreError::SecurityLimitExceeded(_))
    ));

    // 7. Encrypted entry (general purpose bit 0 set in local + central directory header)
    let mut enc_bytes = build_zip_bytes(&[(
        "conversations.json",
        &valid_conv,
        CompressionMethod::Deflated,
        None,
    )]);
    // Flip bit 0 of general purpose bit flag in Local File Header (offset 6)
    enc_bytes[6] |= 0x01;
    // Flip bit 0 of general purpose bit flag in Central Directory Header (PK\x01\x02 + 8)
    let cd_pos = enc_bytes
        .windows(4)
        .position(|w| w == b"PK\x01\x02")
        .expect("find central dir");
    enc_bytes[cd_pos + 8] |= 0x01;
    let enc_path = dir.path().join("encrypted.zip");
    fs::write(&enc_path, &enc_bytes).unwrap();
    assert!(matches!(
        vault.ingest_file(&enc_path, &opts),
        Err(CoreError::SecurityLimitExceeded(_))
    ));

    // 8. Declared ZIP bomb (256 KiB of spaces compresses > 200:1 -> exceeds 100:1 limit)
    let mut bomb_payload = Vec::with_capacity(260_000);
    bomb_payload.extend_from_slice(b"[");
    bomb_payload.extend(std::iter::repeat_n(b' ', 256 * 1024));
    bomb_payload.extend_from_slice(b"]");
    let bomb_zip = build_zip_bytes(&[(
        "conversations.json",
        &bomb_payload,
        CompressionMethod::Deflated,
        None,
    )]);
    let bomb_path = dir.path().join("bomb_declared.zip");
    fs::write(&bomb_path, &bomb_zip).unwrap();
    assert!(matches!(
        vault.ingest_file(&bomb_path, &opts),
        Err(CoreError::SecurityLimitExceeded(_))
    ));

    // 9. Spoofed-header streaming ZIP bomb (central directory lies about small uncompressed size,
    //    so pre-check passes, and BudgetedReader catches the real >100:1 stream!)
    let mut spoofed_bomb = bomb_zip.clone();
    let b_cd = spoofed_bomb
        .windows(4)
        .position(|w| w == b"PK\x01\x02")
        .expect("find bomb cd");
    // Overwrite declared uncompressed size (LFH offset 22..26, CD offset 24..28) with 16 bytes
    let fake_size = 16u32.to_le_bytes();
    spoofed_bomb[22..26].copy_from_slice(&fake_size);
    spoofed_bomb[b_cd + 24..b_cd + 28].copy_from_slice(&fake_size);
    let spoofed_path = dir.path().join("bomb_spoofed.zip");
    fs::write(&spoofed_path, &spoofed_bomb).unwrap();
    assert!(matches!(
        vault.ingest_file(&spoofed_path, &opts),
        Err(CoreError::SecurityLimitExceeded(_))
    ));

    // 10. Zero-compressed-size header tamper
    let mut zero_comp = build_zip_bytes(&[(
        "conversations.json",
        &valid_conv,
        CompressionMethod::Deflated,
        None,
    )]);
    let z_cd = zero_comp
        .windows(4)
        .position(|w| w == b"PK\x01\x02")
        .expect("find zero cd");
    zero_comp[18..22].copy_from_slice(&0u32.to_le_bytes());
    zero_comp[z_cd + 20..z_cd + 24].copy_from_slice(&0u32.to_le_bytes());
    let zero_path = dir.path().join("zero_comp.zip");
    fs::write(&zero_path, &zero_comp).unwrap();
    assert!(matches!(
        vault.ingest_file(&zero_path, &opts),
        Err(CoreError::SecurityLimitExceeded(_))
    ));

    // 11. Exact boundary: max_zip_entries = 3 (2 pass, 3 pass, 4 fail)
    let mut entry_opts = FileImportOptions::for_scope(&scope.id);
    entry_opts.limits.max_zip_entries = 3;
    let z2 = dir.path().join("entries_2.zip");
    let z3 = dir.path().join("entries_3.zip");
    let z4 = dir.path().join("entries_4.zip");
    fs::write(
        &z2,
        build_zip_bytes(&[
            (
                "conversations.json",
                &valid_conv,
                CompressionMethod::Deflated,
                None,
            ),
            ("note1.txt", b"a", CompressionMethod::Stored, None),
        ]),
    )
    .unwrap();
    fs::write(
        &z3,
        build_zip_bytes(&[
            (
                "conversations.json",
                &valid_conv,
                CompressionMethod::Deflated,
                None,
            ),
            ("note1.txt", b"a", CompressionMethod::Stored, None),
            ("note2.txt", b"b", CompressionMethod::Stored, None),
        ]),
    )
    .unwrap();
    fs::write(
        &z4,
        build_zip_bytes(&[
            (
                "conversations.json",
                &valid_conv,
                CompressionMethod::Deflated,
                None,
            ),
            ("note1.txt", b"a", CompressionMethod::Stored, None),
            ("note2.txt", b"b", CompressionMethod::Stored, None),
            ("note3.txt", b"c", CompressionMethod::Stored, None),
        ]),
    )
    .unwrap();
    assert!(vault.preview_file_import(&z2, &entry_opts).is_ok());
    assert!(vault.preview_file_import(&z3, &entry_opts).is_ok());
    assert!(matches!(
        vault.preview_file_import(&z4, &entry_opts),
        Err(CoreError::SecurityLimitExceeded(_))
    ));

    // 12. Exact boundary: max_json_depth = 8 (depth 7 pass, depth 8 pass, depth 9 fail)
    let make_nested_chatgpt = |extra_nesting: usize| -> String {
        let open = "[".repeat(extra_nesting);
        let close = "]".repeat(extra_nesting);
        // Base depth of this JSON: `[`(1) -> `{`(2) -> `mapping:{`(3) -> `n1:{`(4) -> `message:{`(5) -> `content:{`(6) -> `parts:[`(7)
        // Plus `extra` field at depth 2 -> `extra: [[[...]]]` has depth 2 + extra_nesting.
        format!(
            r#"[{{"conversation_id":"depth-{extra_nesting}","title":"depth","extra":{open}1{close},"mapping":{{"n1":{{"id":"n1","parent":null,"children":[],"message":{{"id":"n1","author":{{"role":"user"}},"content":{{"content_type":"text","parts":["ok"]}}}}}}}}}}]"#
        )
    };
    let mut depth_opts = FileImportOptions::for_scope(&scope.id);
    depth_opts.limits.max_json_depth = 8;
    let d7 = dir.path().join("depth7.json");
    let d8 = dir.path().join("depth8.json");
    let d9 = dir.path().join("depth9.json");
    fs::write(&d7, make_nested_chatgpt(5)).unwrap(); // max depth 7
    fs::write(&d8, make_nested_chatgpt(6)).unwrap(); // max depth 8
    fs::write(&d9, make_nested_chatgpt(7)).unwrap(); // max depth 9
    assert!(vault.preview_file_import(&d7, &depth_opts).is_ok());
    assert!(vault.preview_file_import(&d8, &depth_opts).is_ok());
    assert!(matches!(
        vault.preview_file_import(&d9, &depth_opts),
        Err(CoreError::SecurityLimitExceeded(_))
    ));

    // 13. Exact boundary: max_block_bytes = 64 (63 pass, 64 pass, 65 fail)
    let manual_scope = vault
        .create_account_scope("manual", "块边界空间", None)
        .expect("manual scope");
    let blk_limits = IngestLimits {
        max_block_bytes: 64,
        ..Default::default()
    };
    for (len, expect_ok) in [(63usize, true), (64, true), (65, false)] {
        let req = ManualPasteRequest {
            scope_id: manual_scope.id.clone(),
            platform: "manual".to_string(),
            mode: ManualPasteMode::Fragment,
            title: Some("blk".to_string()),
            text: "a".repeat(len),
            answer_text: None,
            source_url: None,
            is_demo: false,
        };
        let res = vault.ingest_manual(&req, &blk_limits);
        if expect_ok {
            assert!(res.is_ok(), "len {len} should pass");
        } else {
            assert!(
                matches!(res, Err(CoreError::SecurityLimitExceeded(_))),
                "len {len} should fail"
            );
        }
    }

    // 14. Oversized inline Base64 (>16 KiB) stripped to missing image_ref + warning
    let big_b64 = "A".repeat(20 * 1024);
    let b64_req = ManualPasteRequest {
        scope_id: manual_scope.id.clone(),
        platform: "manual".to_string(),
        mode: ManualPasteMode::Fragment,
        title: Some("内联图片剥离".to_string()),
        text: format!("前缀 data:image/png;base64,{big_b64} 后缀"),
        answer_text: None,
        source_url: None,
        is_demo: false,
    };
    let b64_rep = vault
        .ingest_manual(&b64_req, &IngestLimits::default())
        .expect("strip oversized base64");
    assert!(b64_rep
        .warning_codes
        .iter()
        .any(|w| w == "oversized_base64_skipped"));
    {
        let ro = open_ro_conn(&vault);
        let stripped_refs: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM content_blocks WHERE kind = 'image_ref' AND availability = 'missing' AND source_type = 'inline_base64'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stripped_refs, 1);
    }

    // 15. Symlink input file rejected on Unix
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link_path = dir.path().join("linked_export.json");
        symlink(fixtures_root().join("chatgpt/export_v1.json"), &link_path).unwrap();
        assert!(matches!(
            vault.ingest_file(&link_path, &opts),
            Err(CoreError::SymlinkRejected)
        ));
    }
}

#[test]
fn mid_import_interruption_rolls_back_batch_and_resumes_cleanly() {
    let dir = TempDir::new().expect("tempdir");
    let mut vault = Vault::open(dir.path().join("vault")).expect("open vault");
    let scope = vault
        .create_account_scope("chatgpt", "中断恢复测试", None)
        .expect("scope");

    // First test interrupting at batch 0 on a ZIP with strong account_tag: 0 rows & tag stays unbound.
    let zip_path = fixtures_root().join("chatgpt/export_sharded.zip");
    let mut abort0_opts = FileImportOptions::for_scope(&scope.id);
    abort0_opts.limits.max_batch_conversations = 1;
    abort0_opts.interrupt_after_batches = Some(0);
    let err0 = vault.ingest_file(&zip_path, &abort0_opts);
    match err0 {
        Err(CoreError::Interrupted {
            run_id,
            committed_conversations,
        }) => {
            assert_eq!(committed_conversations, 0);
            let ro = open_ro_conn(&vault);
            assert_eq!(count_table(&ro, "conversations"), 0);
            assert_eq!(count_table(&ro, "messages"), 0);
            let (status, checkpoint): (String, i64) = ro
                .query_row(
                    "SELECT status, checkpoint FROM import_runs WHERE id = ?1",
                    params![&run_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(status, "interrupted");
            assert_eq!(checkpoint, 0);
            let tag_still_null: bool = ro
                .query_row(
                    "SELECT account_tag IS NULL FROM account_scopes WHERE id = ?1",
                    params![&scope.id],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(tag_still_null);
        }
        other => panic!("expected Interrupted at batch 0, got {other:?}"),
    }

    // Now import 3-conversation export_v2_incremental.json with batch size 1, interrupting at batch 1:
    // batch 0 commits conv 1; batch 1 rolls back conv 2 completely; conv 3 never starts.
    let v2_path = fixtures_root().join("chatgpt/export_v2_incremental.json");
    let mut abort1_opts = FileImportOptions::for_scope(&scope.id);
    abort1_opts.limits.max_batch_conversations = 1;
    abort1_opts.interrupt_after_batches = Some(1);
    let err1 = vault.ingest_file(&v2_path, &abort1_opts);
    match err1 {
        Err(CoreError::Interrupted {
            run_id,
            committed_conversations,
        }) => {
            assert_eq!(committed_conversations, 1);
            let ro = open_ro_conn(&vault);
            assert_eq!(count_table(&ro, "conversations"), 1);
            // Only conv-cgpt-001 (1 structural + 6 visible = 7 messages) exists; zero partial rows from conv 2!
            assert_eq!(count_table(&ro, "messages"), 7);
            let conv_native: String = ro
                .query_row("SELECT native_id FROM conversations", [], |r| r.get(0))
                .unwrap();
            assert_eq!(conv_native, "conv-cgpt-001");
            let (status, checkpoint): (String, i64) = ro
                .query_row(
                    "SELECT status, checkpoint FROM import_runs WHERE id = ?1",
                    params![&run_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(status, "interrupted");
            assert_eq!(checkpoint, 1);
        }
        other => panic!("expected Interrupted at batch 1, got {other:?}"),
    }

    // Resume import cleanly (allow_fast_skip=true must NOT skip because previous run was 'interrupted')
    let resume_opts = FileImportOptions::for_scope(&scope.id);
    let resumed = vault
        .ingest_file(&v2_path, &resume_opts)
        .expect("resume import");
    assert_eq!(resumed.status, ImportRunStatus::Committed);
    assert!(!resumed.fast_skipped);
    assert_eq!(resumed.committed_conversations, 3);
    assert_eq!(resumed.skipped_conversations, 1); // conv-cgpt-001 already committed
    assert_eq!(resumed.inserted_conversations, 2); // conv-cgpt-002 + conv-cgpt-003
    assert_eq!(resumed.inserted_messages, 4); // n2-u1, n2-a1, n3-u1, n3-a1

    let ro = open_ro_conn(&vault);
    assert_eq!(count_table(&ro, "conversations"), 3);
    assert_eq!(count_table(&ro, "messages"), 12); // 7 + 3 + 2

    // Subsequent re-import of same file now safely fast-skips
    let fast = vault
        .ingest_file(&v2_path, &resume_opts)
        .expect("fast skip after resume");
    assert!(fast.fast_skipped);
    assert_eq!(fast.inserted_conversations, 0);
}

#[test]
fn missing_parent_placeholder_and_sanitized_error_messages() {
    let dir = TempDir::new().expect("tempdir");
    let mut vault = Vault::open(dir.path().join("vault")).expect("open vault");
    let scope = vault
        .create_account_scope("chatgpt", "缺失父节点与脱敏错误测试", None)
        .expect("scope");

    // 1. Missing parent node produces structural placeholder & warning without losing children
    let orphan_path = dir.path().join("secret_user_folder_name_orphan.json");
    fs::write(
        &orphan_path,
        r#"[{
            "conversation_id": "orphan-conv-1",
            "title": "缺失父节点测试",
            "create_time": 1735689600.0,
            "update_time": 1735689660.0,
            "current_node": "child-1",
            "mapping": {
                "child-1": {
                    "id": "child-1",
                    "parent": "missing-parent-999",
                    "children": [],
                    "message": {
                        "id": "child-1",
                        "author": {"role": "assistant"},
                        "content": {"content_type": "text", "parts": ["保留孤儿子节点正文"]}
                    }
                }
            }
        }]"#,
    )
    .unwrap();
    let rep = vault
        .ingest_file(&orphan_path, &FileImportOptions::for_scope(&scope.id))
        .expect("ingest missing parent");
    assert!(rep
        .warning_codes
        .iter()
        .any(|w| w == "missing_parent_placeholder_created"));
    assert_eq!(rep.inserted_conversations, 1);
    assert_eq!(rep.inserted_messages, 1);

    let ro = open_ro_conn(&vault);
    let placeholder_count: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE native_id = 'missing-parent-999' AND structural = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(placeholder_count, 1);

    // 2. Sanitized error messages never leak filesystem paths, titles, or raw content
    let bad_path = dir.path().join("private_personal_path_leak_check.json");
    fs::write(&bad_path, r#"[{"secret_title": "绝密私人正文不得泄露"}]"#).unwrap();
    let err = vault
        .ingest_file(&bad_path, &FileImportOptions::for_scope(&scope.id))
        .expect_err("unknown schema must fail");
    let rendered = err.to_string();
    assert!(!rendered.contains("private_personal_path_leak_check"));
    assert!(!rendered.contains("绝密私人正文不得泄露"));
    assert!(!rendered.contains(&dir.path().display().to_string()));
}

// ============================================================================
// Batch 2 Audit Regression Tests (B2-01 through B2-07 + 5 Audit Probes r2_*)
// ============================================================================

fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cur = Cursor::new(Vec::new());
    {
        let mut w = ZipWriter::new(&mut cur);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(name, data) in entries {
            w.start_file(name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
    }
    cur.into_inner()
}

/// Audit Probe 1 (B2-01): mixed multi-account ZIP rejected without binding account or writing rows.
#[test]
fn r2_mixed() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let scope = vault
        .create_account_scope("chatgpt", "probe", None)
        .unwrap();
    let base_txt = fs::read_to_string(fixtures_root().join("chatgpt/export_v1.json")).unwrap();
    let second_txt = base_txt.replace("conv-cgpt", "second-cgpt");

    let zip_bytes = build_stored_zip(&[
        ("a/user.json", br#"{"id":"first"}"#),
        ("a/conversations.json", base_txt.as_bytes()),
        ("b/user.json", br#"{"id":"second"}"#),
        ("b/conversations.json", second_txt.as_bytes()),
    ]);
    let zip_path = dir.path().join("mixed.zip");
    fs::write(&zip_path, zip_bytes).unwrap();

    let opts = FileImportOptions::for_scope(&scope.id);
    assert!(matches!(
        vault.preview_file_import(&zip_path, &opts),
        Err(CoreError::AccountScopeConflict)
    ));
    assert!(matches!(
        vault.ingest_file(&zip_path, &opts),
        Err(CoreError::AccountScopeConflict)
    ));

    let ro = open_ro_conn(&vault);
    assert_eq!(count_table(&ro, "conversations"), 0);
    assert_eq!(count_table(&ro, "messages"), 0);
    let tag_null: bool = ro
        .query_row(
            "SELECT account_tag IS NULL FROM account_scopes WHERE id = ?1",
            params![&scope.id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(tag_null);
}

/// Extended B2-01 regression across ChatGPT, DeepSeek, and Claude:
/// dual roots, swapped entry order, identity conflicts, multi-user array, and legal single-root shards.
#[test]
fn b2_01_three_platforms_mixed_roots_order_swap_identity_conflict_and_valid_single_root() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();

    let cases = [
        (
            "chatgpt",
            "chatgpt/export_v1.json",
            "conv-cgpt",
            "user.json",
            r#"{"id":"acct-1"}"#,
            r#"{"id":"acct-2"}"#,
        ),
        (
            "deepseek",
            "deepseek/export_v1.json",
            "conv-ds",
            "user.json",
            r#"{"id":"acct-1"}"#,
            r#"{"id":"acct-2"}"#,
        ),
        (
            "claude",
            "claude/export_v1.json",
            "conv-claude",
            "users.json",
            r#"[{"uuid":"acct-1"}]"#,
            r#"[{"uuid":"acct-2"}]"#,
        ),
    ];

    for (platform, rel_json, id_prefix, id_file, id_body_1, id_body_2) in cases {
        let scope = vault
            .create_account_scope(platform, &format!("{platform}-b201"), None)
            .unwrap();
        let opts = FileImportOptions::for_scope(&scope.id);
        let raw_txt = fs::read_to_string(fixtures_root().join(rel_json)).unwrap();
        let second_txt = raw_txt.replace(id_prefix, &format!("{id_prefix}-other"));

        // 1. Dual roots with dual identity files (a/ then b/) -> rejected
        let dual_ab = dir.path().join(format!("{platform}_dual_ab.zip"));
        fs::write(
            &dual_ab,
            build_stored_zip(&[
                (&format!("a/{id_file}"), id_body_1.as_bytes()),
                ("a/conversations.json", raw_txt.as_bytes()),
                (&format!("b/{id_file}"), id_body_2.as_bytes()),
                ("b/conversations.json", second_txt.as_bytes()),
            ]),
        )
        .unwrap();
        assert!(matches!(
            vault.preview_file_import(&dual_ab, &opts),
            Err(CoreError::AccountScopeConflict)
        ));
        assert!(matches!(
            vault.ingest_file(&dual_ab, &opts),
            Err(CoreError::AccountScopeConflict)
        ));

        // 2. Swapped order (b/ before a/) -> identically rejected
        let dual_ba = dir.path().join(format!("{platform}_dual_ba.zip"));
        fs::write(
            &dual_ba,
            build_stored_zip(&[
                (&format!("b/{id_file}"), id_body_2.as_bytes()),
                ("b/conversations.json", second_txt.as_bytes()),
                (&format!("a/{id_file}"), id_body_1.as_bytes()),
                ("a/conversations.json", raw_txt.as_bytes()),
            ]),
        )
        .unwrap();
        assert!(matches!(
            vault.ingest_file(&dual_ba, &opts),
            Err(CoreError::AccountScopeConflict)
        ));

        // 3. Dual roots WITHOUT any identity files -> rejected (ambiguous roots)
        let dual_no_id = dir.path().join(format!("{platform}_dual_noid.zip"));
        fs::write(
            &dual_no_id,
            build_stored_zip(&[
                ("a/conversations.json", raw_txt.as_bytes()),
                ("b/conversations.json", second_txt.as_bytes()),
            ]),
        )
        .unwrap();
        assert!(matches!(
            vault.ingest_file(&dual_no_id, &opts),
            Err(CoreError::OwnershipViolation(_))
        ));

        // 4. Identity file under different directory from conversations -> rejected
        let mismatched_root = dir.path().join(format!("{platform}_mismatch_root.zip"));
        fs::write(
            &mismatched_root,
            build_stored_zip(&[
                (&format!("a/{id_file}"), id_body_1.as_bytes()),
                ("b/conversations.json", raw_txt.as_bytes()),
            ]),
        )
        .unwrap();
        assert!(matches!(
            vault.ingest_file(&mismatched_root, &opts),
            Err(CoreError::OwnershipViolation(_))
        ));

        // 5. Multi-user array inside single identity file -> rejected
        let multi_user = dir.path().join(format!("{platform}_multi_user.zip"));
        fs::write(
            &multi_user,
            build_stored_zip(&[
                (
                    &format!("export_root/{id_file}"),
                    br#"[{"id":"u1","uuid":"u1"},{"id":"u2","uuid":"u2"}]"#,
                ),
                ("export_root/conversations.json", raw_txt.as_bytes()),
            ]),
        )
        .unwrap();
        assert!(matches!(
            vault.preview_file_import(&multi_user, &opts),
            Err(CoreError::AccountScopeConflict)
        ));
        assert!(matches!(
            vault.ingest_file(&multi_user, &opts),
            Err(CoreError::AccountScopeConflict)
        ));

        // Verify ZERO rows and ZERO account binding after all rejections above
        {
            let ro = open_ro_conn(&vault);
            let scope_convs: i64 = ro
                .query_row(
                    "SELECT COUNT(*) FROM conversations WHERE scope = ?1",
                    params![&scope.id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(scope_convs, 0);
            let tag_null: bool = ro
                .query_row(
                    "SELECT account_tag IS NULL FROM account_scopes WHERE id = ?1",
                    params![&scope.id],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(tag_null);
        }

        // 6. Legal single-root sharded archive under `export_root/` -> succeeds & binds tag!
        let parsed_arr: Vec<Value> = serde_json::from_str(&raw_txt).unwrap();
        let shard0 = serde_json::to_vec(&vec![parsed_arr[0].clone()]).unwrap();
        let shard1 = serde_json::to_vec(&vec![parsed_arr[1].clone()]).unwrap();
        let legal_zip = dir.path().join(format!("{platform}_single_root.zip"));
        fs::write(
            &legal_zip,
            build_stored_zip(&[
                ("export_root/conversations-001.json", &shard1),
                (&format!("export_root/{id_file}"), id_body_1.as_bytes()),
                ("export_root/conversations-000.json", &shard0),
            ]),
        )
        .unwrap();
        let rep = vault
            .ingest_file(&legal_zip, &opts)
            .expect("legal single-root sharded zip should succeed");
        assert_eq!(rep.inserted_conversations, 2);
        let ro = open_ro_conn(&vault);
        let tag_bound: bool = ro
            .query_row(
                "SELECT account_tag IS NOT NULL FROM account_scopes WHERE id = ?1",
                params![&scope.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(tag_bound);
    }
}

/// Audit Probe 2 (B2-02): explicitly hidden non-empty node, hidden parent with attachment,
/// visible child, and normal visible messages.
#[test]
fn r2_hidden() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let scope = vault
        .create_account_scope("chatgpt", "probe", None)
        .unwrap();
    let mut json: Value = serde_json::from_str(
        &fs::read_to_string(fixtures_root().join("chatgpt/export_v1.json")).unwrap(),
    )
    .unwrap();

    // Case A (exact probe): non-empty hidden leaf node with model & body
    let leaf_msg = &mut json[0]["mapping"]["n-a1-v1"]["message"];
    leaf_msg["author"]["role"] = Value::String("system".into());
    leaf_msg["metadata"]["is_visually_hidden_from_conversation"] = Value::Bool(true);
    leaf_msg["metadata"]["model_slug"] = Value::String("PROBE_HIDDEN_MODEL".into());
    leaf_msg["content"]["parts"][0] = Value::String("PROBE_HIDDEN".into());

    // Case B: hidden parent node WITH attachments and visible child `n-a1-v2`
    let parent_msg = &mut json[0]["mapping"]["n-u1"]["message"];
    parent_msg["metadata"]["is_visually_hidden_from_conversation"] = Value::Bool(true);
    parent_msg["metadata"]["attachments"] = serde_json::json!([
        { "name": "PROBE_HIDDEN_ATTACH.xlsx", "mime_type": "application/octet-stream" }
    ]);
    parent_msg["content"]["parts"][0] = Value::String("PROBE_HIDDEN_PARENT_BODY".into());

    let p = dir.path().join("hidden.json");
    fs::write(&p, serde_json::to_vec(&json).unwrap()).unwrap();
    let rep = vault
        .ingest_file(&p, &FileImportOptions::for_scope(&scope.id))
        .unwrap();
    assert!(rep
        .warning_codes
        .iter()
        .any(|w| w == "visually_hidden_node_omitted"));

    let ro = open_ro_conn(&vault);
    // Zero probe strings anywhere in content_blocks, metadata_json, or messages.model!
    assert_no_pii_anywhere_in_db(
        &ro,
        &[
            "PROBE_HIDDEN",
            "PROBE_HIDDEN_MODEL",
            "PROBE_HIDDEN_ATTACH.xlsx",
            "PROBE_HIDDEN_PARENT_BODY",
        ],
    );
    let hidden_models: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE model LIKE '%PROBE_HIDDEN%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(hidden_models, 0);

    // Hidden nodes preserved strictly as structural topology nodes with 0 revisions
    let hidden_revs: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM message_revisions r
             JOIN messages m ON m.id = r.msg
             WHERE m.native_id IN ('n-a1-v1', 'n-u1')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(hidden_revs, 0);

    let structural_hidden: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM messages
             WHERE native_id IN ('n-a1-v1', 'n-u1') AND structural = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(structural_hidden, 2);

    // Visible child `n-a1-v2` and normal visible conversation 2 remain intact & active!
    let child_active_and_visible: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM content_blocks cb
             JOIN message_revisions r ON r.id = cb.rev AND r.state = 'current'
             JOIN messages m ON m.id = r.msg
             WHERE m.native_id = 'n-a1-v2' AND m.active = 1 AND cb.body LIKE '%重新生成版本%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(child_active_and_visible, 1);

    let conv2_visible: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM content_blocks cb
             JOIN message_revisions r ON r.id = cb.rev AND r.state = 'current'
             JOIN messages m ON m.id = r.msg
             WHERE m.native_id = 'n2-a1' AND cb.body LIKE '%contentless FTS5%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(conv2_visible, 1);
}

/// Audit Probe 3 (B2-03): same content with newer reliable message timestamp advances confirmed
/// timestamp in-place so stale B only enters history, never overtakes A; genuinely newer B still
/// upgrades; conversation update_time from other messages never fabricates message revision evidence.
#[test]
fn r2_order() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let scope = vault
        .create_account_scope("chatgpt", "probe", None)
        .unwrap();
    let base: Value = serde_json::from_str(
        &fs::read_to_string(fixtures_root().join("chatgpt/export_v1.json")).unwrap(),
    )
    .unwrap();

    let write_variant = |name: &str, conv_ts: f64, msg_ts: Option<f64>, body: &str| -> PathBuf {
        let mut j = base.clone();
        j[0]["update_time"] = serde_json::json!(conv_ts);
        j[0]["mapping"]["n-a1-v1"]["message"]["update_time"] = match msg_ts {
            Some(t) => serde_json::json!(t),
            None => Value::Null,
        };
        j[0]["mapping"]["n-a1-v1"]["message"]["content"]["parts"][0] = Value::String(body.into());
        let p = dir.path().join(name);
        fs::write(&p, serde_json::to_vec(&j).unwrap()).unwrap();
        p
    };

    let p1 = write_variant("v1.json", 1735700000.0, Some(1735700000.0), "PROBE_A");
    let p2 = write_variant("v2.json", 1735900000.0, Some(1735900000.0), "PROBE_A");
    let p3 = write_variant("v3.json", 1735800000.0, Some(1735800000.0), "PROBE_B");
    let p4 = write_variant("v4.json", 1736000000.0, Some(1736000000.0), "PROBE_B");

    let opts = FileImportOptions::for_scope(&scope.id);
    vault.ingest_file(&p1, &opts).unwrap();
    let r2 = vault.ingest_file(&p2, &opts).unwrap();
    assert_eq!(r2.inserted_messages, 0);
    assert_eq!(r2.updated_messages, 0);

    // Verify timestamp advanced to 1735900000000 without duplicating revisions or blocks
    {
        let ro = open_ro_conn(&vault);
        let (rev_count, cur_ts): (i64, i64) = ro
            .query_row(
                "SELECT COUNT(*), MAX(r.source_updated_at) FROM message_revisions r
                 JOIN messages m ON m.id = r.msg WHERE m.native_id = 'n-a1-v1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(rev_count, 1);
        assert_eq!(cur_ts, 1_735_900_000_000);
    }

    // Stale B (1735800000 < 1735900000) MUST go into history only; current stays PROBE_A!
    let r3 = vault.ingest_file(&p3, &opts).unwrap();
    assert!(r3
        .warning_codes
        .iter()
        .any(|w| w == "older_snapshot_preserved_as_history"));

    // Repeating stale B with fast-skip disabled MUST NOT duplicate history row!
    let mut no_skip = opts.clone();
    no_skip.allow_fast_skip = false;
    let _ = vault.ingest_file(&p3, &no_skip).unwrap();

    {
        let ro = open_ro_conn(&vault);
        let cur_body: String = ro
            .query_row(
                "SELECT cb.body FROM content_blocks cb
                 JOIN message_revisions r ON r.id = cb.rev
                 JOIN messages m ON m.id = r.msg
                 WHERE m.native_id = 'n-a1-v1' AND r.state = 'current'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cur_body, "PROBE_A");

        let hist_b_count: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM content_blocks cb
                 JOIN message_revisions r ON r.id = cb.rev
                 JOIN messages m ON m.id = r.msg
                 WHERE m.native_id = 'n-a1-v1' AND r.state = 'history' AND cb.body = 'PROBE_B'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hist_b_count, 1);
    }

    // Genuinely newer B (1736000000 > 1735900000) MUST upgrade current cleanly!
    let r4 = vault.ingest_file(&p4, &opts).unwrap();
    assert_eq!(r4.updated_messages, 1);
    {
        let ro = open_ro_conn(&vault);
        let cur_body: String = ro
            .query_row(
                "SELECT cb.body FROM content_blocks cb
                 JOIN message_revisions r ON r.id = cb.rev
                 JOIN messages m ON m.id = r.msg
                 WHERE m.native_id = 'n-a1-v1' AND r.state = 'current'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cur_body, "PROBE_B");
    }

    // Anti-conflation: conv.update_time jumping due to another message MUST NOT advance a
    // message whose own update_time/create_time did not advance!
    let scope2 = vault
        .create_account_scope("chatgpt", "probe-conv-ts", None)
        .unwrap();
    let opts2 = FileImportOptions::for_scope(&scope2.id);
    let mut m1 = base.clone();
    m1[0]["update_time"] = serde_json::json!(1735700000.0);
    m1[0]["mapping"]["n-a1-v1"]["message"]["create_time"] = serde_json::json!(1735700000.0);
    m1[0]["mapping"]["n-a1-v1"]["message"]["update_time"] = Value::Null;
    m1[0]["mapping"]["n-a1-v1"]["message"]["content"]["parts"][0] = Value::String("MSG_V1".into());
    let f1 = dir.path().join("conv_ts_1.json");
    fs::write(&f1, serde_json::to_vec(&m1).unwrap()).unwrap();
    vault.ingest_file(&f1, &opts2).unwrap();

    // Unrelated message bumps conv.update_time to 1739999999, while n-a1-v1 keeps create_time=1735700000
    let mut m2 = m1.clone();
    m2[0]["update_time"] = serde_json::json!(1739999999.0);
    let f2 = dir.path().join("conv_ts_2.json");
    fs::write(&f2, serde_json::to_vec(&m2).unwrap()).unwrap();
    vault.ingest_file(&f2, &opts2).unwrap();

    // Genuinely newer edit of n-a1-v1 at 1735800000 (< conv.update_time 1739999999, > msg 1735700000)
    // MUST still upgrade n-a1-v1!
    let mut m3 = m1.clone();
    m3[0]["update_time"] = serde_json::json!(1735800000.0);
    m3[0]["mapping"]["n-a1-v1"]["message"]["update_time"] = serde_json::json!(1735800000.0);
    m3[0]["mapping"]["n-a1-v1"]["message"]["content"]["parts"][0] = Value::String("MSG_V2".into());
    let f3 = dir.path().join("conv_ts_3.json");
    fs::write(&f3, serde_json::to_vec(&m3).unwrap()).unwrap();
    vault.ingest_file(&f3, &opts2).unwrap();

    let ro = open_ro_conn(&vault);
    let body2: String = ro
        .query_row(
            "SELECT cb.body FROM content_blocks cb
             JOIN message_revisions r ON r.id = cb.rev
             JOIN messages m ON m.id = r.msg
             JOIN conversations c ON c.id = m.conv
             WHERE c.scope = ?1 AND m.native_id = 'n-a1-v1' AND r.state = 'current'",
            params![&scope2.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(body2, "MSG_V2");
}

/// Audit Probe 4 (B2-04): missing or tied conversation timestamps MUST NOT overwrite trusted
/// non-empty title, active_node, or messages.active path; new siblings are still preserved;
/// empty fields can be filled; strictly newer packages still switch cleanly.
#[test]
fn r2_missing() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let scope = vault
        .create_account_scope("chatgpt", "probe", None)
        .unwrap();
    let base: Value = serde_json::from_str(
        &fs::read_to_string(fixtures_root().join("chatgpt/export_v1.json")).unwrap(),
    )
    .unwrap();

    // 1. Initial trusted import: T1735700000, update_time=1735700000, active=n-u3
    let mut j1 = base.clone();
    j1[0]["title"] = Value::String("T1735700000".into());
    j1[0]["update_time"] = serde_json::json!(1735700000.0);
    let p1 = dir.path().join("t1.json");
    fs::write(&p1, serde_json::to_vec(&j1).unwrap()).unwrap();

    // 2. Unknown-time input trying to overwrite title=T0 & active=n-a1-v1, while adding sibling n-a1-v3
    let mut j2 = base.clone();
    j2[0]["title"] = Value::String("T0".into());
    j2[0]["update_time"] = Value::Null;
    j2[0]["current_node"] = Value::String("n-a1-v1".into());
    j2[0]["mapping"]["n-u1"]["children"] = serde_json::json!(["n-a1-v1", "n-a1-v2", "n-a1-v3"]);
    j2[0]["mapping"]["n-a1-v3"] = serde_json::json!({
        "id": "n-a1-v3",
        "parent": "n-u1",
        "children": [],
        "message": {
            "id": "n-a1-v3",
            "author": { "role": "assistant" },
            "create_time": 1735700050.0,
            "content": { "content_type": "text", "parts": ["新增第三兄弟分支"] }
        }
    });
    let p2 = dir.path().join("t2.json");
    fs::write(&p2, serde_json::to_vec(&j2).unwrap()).unwrap();

    // 3. Tied-time input (equal 1735700000) trying to overwrite title & active_node
    let mut j3 = base.clone();
    j3[0]["title"] = Value::String("T_TIED".into());
    j3[0]["update_time"] = serde_json::json!(1735700000.0);
    j3[0]["current_node"] = Value::String("n-a1-v1".into());
    let p3 = dir.path().join("t3.json");
    fs::write(&p3, serde_json::to_vec(&j3).unwrap()).unwrap();

    // 4. Strictly newer input (1735800000) switching title & active_node to n-a1-v3
    let mut j4 = j2.clone();
    j4[0]["title"] = Value::String("T1735800000".into());
    j4[0]["update_time"] = serde_json::json!(1735800000.0);
    j4[0]["current_node"] = Value::String("n-a1-v3".into());
    let p4 = dir.path().join("t4.json");
    fs::write(&p4, serde_json::to_vec(&j4).unwrap()).unwrap();

    let opts = FileImportOptions::for_scope(&scope.id);
    vault.ingest_file(&p1, &opts).unwrap();
    let r2 = vault.ingest_file(&p2, &opts).unwrap();
    assert!(r2
        .warning_codes
        .iter()
        .any(|w| w == "conversation_title_preserved_without_newer_time"));
    assert!(r2
        .warning_codes
        .iter()
        .any(|w| w == "active_node_preserved_without_newer_time"));

    let r3 = vault.ingest_file(&p3, &opts).unwrap();
    assert!(r3
        .warning_codes
        .iter()
        .any(|w| w == "conversation_title_preserved_without_newer_time"));
    assert!(r3
        .warning_codes
        .iter()
        .any(|w| w == "active_node_preserved_without_newer_time"));

    {
        let ro = open_ro_conn(&vault);
        let (title, active_native): (String, String) = ro
            .query_row(
                "SELECT c.title, m.native_id FROM conversations c
                 JOIN messages m ON m.id = c.active_node
                 WHERE c.native_id = 'conv-cgpt-001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(title, "T1735700000");
        assert_eq!(active_native, "n-u3");

        // Verify full messages.active path preserved AND new sibling n-a1-v3 kept as inactive (0)
        let active_path: Vec<String> = {
            let mut stmt = ro
                .prepare(
                    "SELECT native_id FROM messages
                     WHERE conv = (SELECT id FROM conversations WHERE native_id = 'conv-cgpt-001')
                       AND active = 1
                     ORDER BY native_id",
                )
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert_eq!(
            active_path,
            vec!["n-a1-v2", "n-root", "n-u1", "n-u2", "n-u3"]
        );

        let sibling_v3_active: i64 = ro
            .query_row(
                "SELECT active FROM messages WHERE native_id = 'n-a1-v3'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sibling_v3_active, 0);
    }

    // Strictly newer package switches title, active_node, and full messages.active path cleanly
    vault.ingest_file(&p4, &opts).unwrap();
    {
        let ro = open_ro_conn(&vault);
        let (title, active_native): (String, String) = ro
            .query_row(
                "SELECT c.title, m.native_id FROM conversations c
                 JOIN messages m ON m.id = c.active_node
                 WHERE c.native_id = 'conv-cgpt-001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(title, "T1735800000");
        assert_eq!(active_native, "n-a1-v3");

        let active_path: Vec<String> = {
            let mut stmt = ro
                .prepare(
                    "SELECT native_id FROM messages
                     WHERE conv = (SELECT id FROM conversations WHERE native_id = 'conv-cgpt-001')
                       AND active = 1
                     ORDER BY native_id",
                )
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert_eq!(active_path, vec!["n-a1-v3", "n-root", "n-u1"]);
    }

    // Empty active_node fill is allowed even without newer timestamp
    let scope_fill = vault
        .create_account_scope("chatgpt", "fill-empty", None)
        .unwrap();
    let opts_fill = FileImportOptions::for_scope(&scope_fill.id);
    let mut e1 = base.clone();
    e1[0]["current_node"] = Value::Null;
    let pe1 = dir.path().join("empty_active_1.json");
    fs::write(&pe1, serde_json::to_vec(&e1).unwrap()).unwrap();
    vault.ingest_file(&pe1, &opts_fill).unwrap();

    let mut e2 = base.clone();
    e2[0]["update_time"] = Value::Null;
    e2[0]["current_node"] = Value::String("n-a1-v2".into());
    let pe2 = dir.path().join("empty_active_2.json");
    fs::write(&pe2, serde_json::to_vec(&e2).unwrap()).unwrap();
    vault.ingest_file(&pe2, &opts_fill).unwrap();

    let ro = open_ro_conn(&vault);
    let filled_active: String = ro
        .query_row(
            "SELECT m.native_id FROM conversations c
             JOIN messages m ON m.id = c.active_node
             WHERE c.scope = ?1 AND c.native_id = 'conv-cgpt-001'",
            params![&scope_fill.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(filled_active, "n-a1-v2");
}

/// Audit Probe 5 (B2-05): ordinary DB error on batch 0 vs batch 1 reports consistent persisted
/// status, structured run_id / committed_conversations / failed_at_conversation / sanitized reason,
/// rolls back the failing batch completely, and retries cleanly without duplicates.
#[test]
fn r2_partial() {
    let dir = TempDir::new().unwrap();
    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let scope = vault
        .create_account_scope("chatgpt", "probe", None)
        .unwrap();

    // Part A: Batch 0 fails immediately -> status='failed', checkpoint=0, 0 rows written
    {
        let rw = open_rw_conn(&vault);
        rw.execute_batch(
            "CREATE TRIGGER fail_first_conv
             BEFORE INSERT ON conversations
             BEGIN
                 SELECT RAISE(ABORT, 'injected_first_batch_failure');
             END;",
        )
        .unwrap();
    }
    let mut opts = FileImportOptions::for_scope(&scope.id);
    opts.limits.max_batch_conversations = 1;
    let err_b0 = vault
        .ingest_file(fixtures_root().join("chatgpt/export_v1.json"), &opts)
        .expect_err("first batch must fail");
    assert!(matches!(
        err_b0,
        CoreError::Database {
            code: Some(1811),
            ..
        }
    ));
    {
        let ro = open_ro_conn(&vault);
        assert_eq!(count_table(&ro, "conversations"), 0);
        let (st, cp): (String, i64) = ro
            .query_row(
                "SELECT status, checkpoint FROM import_runs ORDER BY started_at DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(st, "failed");
        assert_eq!(cp, 0);
    }

    // Part B (exact audit probe): drop first trigger, add trigger failing on 2nd conversation
    {
        let rw = open_rw_conn(&vault);
        rw.execute_batch(
            "DROP TRIGGER fail_first_conv;
             CREATE TRIGGER fail_second_conv
             BEFORE INSERT ON conversations
             WHEN (SELECT COUNT(*) FROM conversations) >= 1
             BEGIN
                 SELECT RAISE(ABORT, 'injected_second_batch_failure');
             END;",
        )
        .unwrap();
    }

    let err_b1 = vault
        .ingest_file(fixtures_root().join("chatgpt/export_v1.json"), &opts)
        .expect_err("second batch must fail");

    match err_b1 {
        CoreError::PartialImportFailure {
            run_id,
            status,
            committed_conversations,
            failed_at_conversation,
            reason,
        } => {
            assert_eq!(status, ImportRunStatus::Partial);
            assert_eq!(committed_conversations, 1);
            assert_eq!(failed_at_conversation, 1);
            assert!(matches!(
                *reason,
                CoreError::Database {
                    code: Some(1811),
                    ..
                }
            ));

            let ro = open_ro_conn(&vault);
            let (db_st, db_cp): (String, i64) = ro
                .query_row(
                    "SELECT status, checkpoint FROM import_runs WHERE id = ?1",
                    params![&run_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(db_st, "partial");
            assert_eq!(db_cp, 1);
            // Batch 0 preserved (conv-cgpt-001 = 6 messages), zero residual rows from conv-cgpt-002!
            assert_eq!(count_table(&ro, "conversations"), 1);
            assert_eq!(count_table(&ro, "messages"), 6);
        }
        other => panic!("expected PartialImportFailure, got {other:?}"),
    }

    // Part C: Drop trigger and retry -> completes cleanly without duplicating batch 0!
    {
        let rw = open_rw_conn(&vault);
        rw.execute_batch("DROP TRIGGER fail_second_conv;").unwrap();
    }
    let retry = vault
        .ingest_file(fixtures_root().join("chatgpt/export_v1.json"), &opts)
        .expect("retry after partial failure");
    assert_eq!(retry.status, ImportRunStatus::Committed);
    assert!(!retry.fast_skipped);
    assert_eq!(retry.skipped_conversations, 1);
    assert_eq!(retry.inserted_conversations, 1);
    assert_eq!(count_table(&open_ro_conn(&vault), "conversations"), 2);
    assert_eq!(count_table(&open_ro_conn(&vault), "messages"), 9);
}

/// B2-06 regression: bounded retained batch memory across 10x total archive sizes, oversized legal
/// single conversation exclusive transaction, bad-tail zero-write preflight, and 20,000-node deep
/// linear parent chain via iterative DFS (zero stack overflow).
#[test]
fn b2_06_streaming_bounded_memory_oversized_conv_bad_tail_and_deep_chain() {
    let dir = TempDir::new().unwrap();

    let make_synthetic_export = |count: usize, body_bytes: usize, bad_tail: bool| -> Vec<u8> {
        let payload = "x".repeat(body_bytes);
        let mut arr = Vec::with_capacity(count + usize::from(bad_tail));
        for i in 0..count {
            arr.push(serde_json::json!({
                "conversation_id": format!("stream-conv-{i:04}"),
                "title": format!("流式测试会话 {i}"),
                "create_time": 1735689600.0 + (i as f64),
                "update_time": 1735689650.0 + (i as f64),
                "current_node": format!("m-{i}-a"),
                "mapping": {
                    format!("m-{i}-u"): {
                        "id": format!("m-{i}-u"),
                        "parent": null,
                        "children": [format!("m-{i}-a")],
                        "message": {
                            "id": format!("m-{i}-u"),
                            "author": { "role": "user" },
                            "content": { "content_type": "text", "parts": ["问题"] }
                        }
                    },
                    format!("m-{i}-a"): {
                        "id": format!("m-{i}-a"),
                        "parent": format!("m-{i}-u"),
                        "children": [],
                        "message": {
                            "id": format!("m-{i}-a"),
                            "author": { "role": "assistant" },
                            "content": { "content_type": "text", "parts": [payload] }
                        }
                    }
                }
            }));
        }
        if bad_tail {
            arr.push(serde_json::json!({
                "conversation_id": "bad-tail-cycle",
                "title": "坏尾部环路",
                "current_node": "c1",
                "mapping": {
                    "c1": {
                        "id": "c1", "parent": "c2", "children": ["c2"],
                        "message": { "id": "c1", "author": {"role":"user"}, "content": {"content_type":"text","parts":["A"]} }
                    },
                    "c2": {
                        "id": "c2", "parent": "c1", "children": ["c1"],
                        "message": { "id": "c2", "author": {"role":"assistant"}, "content": {"content_type":"text","parts":["B"]} }
                    }
                }
            }));
        }
        serde_json::to_vec(&arr).unwrap()
    };

    // 1. Same per-conversation size (~32 KiB), 10x total size (4 convs vs 40 convs),
    //    with max_batch_payload_bytes = 96 KiB -> peak_retained_batch_bytes stays bounded!
    let small_path = dir.path().join("stream_small.json");
    let large_path = dir.path().join("stream_large.json");
    fs::write(&small_path, make_synthetic_export(4, 32 * 1024, false)).unwrap();
    fs::write(&large_path, make_synthetic_export(40, 32 * 1024, false)).unwrap();

    let mut v_small = Vault::open(dir.path().join("v_small")).unwrap();
    let s_small = v_small.create_account_scope("chatgpt", "s", None).unwrap();
    let mut opts_small = FileImportOptions::for_scope(&s_small.id);
    opts_small.limits.max_batch_payload_bytes = 96 * 1024;
    let rep_small = v_small.ingest_file(&small_path, &opts_small).unwrap();

    let mut v_large = Vault::open(dir.path().join("v_large")).unwrap();
    let s_large = v_large.create_account_scope("chatgpt", "l", None).unwrap();
    let mut opts_large = FileImportOptions::for_scope(&s_large.id);
    opts_large.limits.max_batch_payload_bytes = 96 * 1024;
    let rep_large = v_large.ingest_file(&large_path, &opts_large).unwrap();

    assert_eq!(rep_small.inserted_conversations, 4);
    assert_eq!(rep_large.inserted_conversations, 40);
    assert!(rep_small.peak_retained_batch_bytes <= 96 * 1024);
    assert!(rep_large.peak_retained_batch_bytes <= 96 * 1024);
    // 10x archive has same O(batch) retained bytes, NOT 10x!
    assert!(rep_large.peak_retained_batch_bytes <= rep_small.peak_retained_batch_bytes * 2);

    // 2. Oversized legal single conversation (> max_batch_payload_bytes, <= max_conversation_bytes)
    //    commits in its own exclusive transaction without dropping surrounding conversations.
    let mut v_over = Vault::open(dir.path().join("v_over")).unwrap();
    let s_over = v_over
        .create_account_scope("chatgpt", "over", None)
        .unwrap();
    let over_path = dir.path().join("oversized_legal.json");
    let over_json = serde_json::json!([
        {
            "conversation_id": "small-before",
            "title": "前小会话",
            "current_node": "sb-1",
            "mapping": {
                "sb-1": { "id": "sb-1", "parent": null, "children": [], "message": { "id": "sb-1", "author": {"role":"user"}, "content": {"content_type":"text","parts":["a".repeat(4096)]} } }
            }
        },
        {
            "conversation_id": "huge-single",
            "title": "超批合法单会话",
            "current_node": "hs-1",
            "mapping": {
                "hs-1": { "id": "hs-1", "parent": null, "children": [], "message": { "id": "hs-1", "author": {"role":"assistant"}, "content": {"content_type":"text","parts":["b".repeat(80 * 1024)]} } }
            }
        },
        {
            "conversation_id": "small-after",
            "title": "后小会话",
            "current_node": "sa-1",
            "mapping": {
                "sa-1": { "id": "sa-1", "parent": null, "children": [], "message": { "id": "sa-1", "author": {"role":"user"}, "content": {"content_type":"text","parts":["c".repeat(4096)]} } }
            }
        }
    ]);
    fs::write(&over_path, serde_json::to_vec(&over_json).unwrap()).unwrap();
    let mut opts_over = FileImportOptions::for_scope(&s_over.id);
    opts_over.limits.max_batch_payload_bytes = 32 * 1024;
    let rep_over = v_over.ingest_file(&over_path, &opts_over).unwrap();
    assert_eq!(rep_over.inserted_conversations, 3);
    assert!(rep_over.peak_retained_batch_bytes >= 80 * 1024);
    assert!(rep_over.peak_retained_batch_bytes < 84 * 1024); // exclusive batch: did not combine with siblings

    // 3. Bad tail (20 valid conversations + cyclic 21st) -> Pass 1 preflight fails with ZERO DB writes!
    let mut v_tail = Vault::open(dir.path().join("v_tail")).unwrap();
    let s_tail = v_tail
        .create_account_scope("chatgpt", "tail", None)
        .unwrap();
    let bad_tail_path = dir.path().join("bad_tail.json");
    fs::write(&bad_tail_path, make_synthetic_export(20, 1024, true)).unwrap();
    let mut opts_tail = FileImportOptions::for_scope(&s_tail.id);
    opts_tail.limits.max_batch_conversations = 2;
    assert!(matches!(
        v_tail.ingest_file(&bad_tail_path, &opts_tail),
        Err(CoreError::CycleDetected)
    ));
    let ro_tail = open_ro_conn(&v_tail);
    assert_eq!(count_table(&ro_tail, "conversations"), 0);
    assert_eq!(count_table(&ro_tail, "messages"), 0);
    assert_eq!(count_table(&ro_tail, "import_runs"), 0);

    // 4. Deep linear parent chain (20,000 flat nodes) -> iterative DFS succeeds without stack overflow!
    let mut v_deep = Vault::open(dir.path().join("v_deep")).unwrap();
    let s_deep = v_deep
        .create_account_scope("chatgpt", "deep", None)
        .unwrap();
    let chain_len = 20_000usize;
    let mut mapping = serde_json::Map::with_capacity(chain_len);
    for i in 0..chain_len {
        let id = format!("n{i}");
        let parent = if i == 0 {
            Value::Null
        } else {
            Value::String(format!("n{}", i - 1))
        };
        let children = if i + 1 < chain_len {
            serde_json::json!([format!("n{}", i + 1)])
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
                    "id": format!("n{i}"),
                    "author": { "role": if i % 2 == 0 { "user" } else { "assistant" } },
                    "content": { "content_type": "text", "parts": ["ok"] }
                }
            }),
        );
    }
    let deep_conv = serde_json::json!([{
        "conversation_id": "deep-chain-20k",
        "title": "两万层长链",
        "current_node": format!("n{}", chain_len - 1),
        "mapping": Value::Object(mapping)
    }]);
    let deep_path = dir.path().join("deep_20k.json");
    fs::write(&deep_path, serde_json::to_vec(&deep_conv).unwrap()).unwrap();
    let rep_deep = v_deep
        .ingest_file(&deep_path, &FileImportOptions::for_scope(&s_deep.id))
        .expect("20k linear chain should pass iterative DFS");
    assert_eq!(rep_deep.inserted_messages, chain_len);

    // Re-import adding node 20,000 so `verify_combined_graph_acyclic` ALSO runs iteratively over 20,001 nodes!
    let deep_inc = serde_json::json!([{
        "conversation_id": "deep-chain-20k",
        "title": "两万层长链",
        "current_node": format!("n{chain_len}"),
        "mapping": {
            format!("n{}", chain_len - 1): {
                "id": format!("n{}", chain_len - 1),
                "parent": null,
                "children": [format!("n{chain_len}")],
                "message": {
                    "id": format!("n{}", chain_len - 1),
                    "author": { "role": "assistant" },
                    "content": { "content_type": "text", "parts": ["ok"] }
                }
            },
            format!("n{chain_len}"): {
                "id": format!("n{chain_len}"),
                "parent": format!("n{}", chain_len - 1),
                "children": [],
                "message": {
                    "id": format!("n{chain_len}"),
                    "author": { "role": "user" },
                    "content": { "content_type": "text", "parts": ["追加第20001条"] }
                }
            }
        }
    }]);
    let deep_inc_path = dir.path().join("deep_20k_inc.json");
    fs::write(&deep_inc_path, serde_json::to_vec(&deep_inc).unwrap()).unwrap();
    let rep_inc = v_deep
        .ingest_file(&deep_inc_path, &FileImportOptions::for_scope(&s_deep.id))
        .expect("combined iterative DFS over 20,001 nodes should pass");
    assert_eq!(rep_inc.inserted_messages, 1);
    assert_eq!(
        count_table(&open_ro_conn(&v_deep), "messages"),
        (chain_len + 1) as i64
    );
}

fn run_b2_06_rss_probe(conv_count: usize, body_bytes: usize, batch_limit: usize) -> usize {
    let dir = TempDir::new().unwrap();
    let payload = "m".repeat(body_bytes);
    let path = dir.path().join(format!("rss_{conv_count}.json"));
    {
        let mut f = fs::File::create(&path).unwrap();
        f.write_all(b"[").unwrap();
        for i in 0..conv_count {
            if i > 0 {
                f.write_all(b",").unwrap();
            }
            let item = serde_json::json!({
                "conversation_id": format!("rss-conv-{i:04}"),
                "title": format!("RSS 探针 {i}"),
                "create_time": 1735689600.0 + (i as f64),
                "update_time": 1735689650.0 + (i as f64),
                "current_node": format!("r-{i}-a"),
                "mapping": {
                    format!("r-{i}-u"): {
                        "id": format!("r-{i}-u"),
                        "parent": null,
                        "children": [format!("r-{i}-a")],
                        "message": {
                            "id": format!("r-{i}-u"),
                            "author": { "role": "user" },
                            "content": { "content_type": "text", "parts": ["q"] }
                        }
                    },
                    format!("r-{i}-a"): {
                        "id": format!("r-{i}-a"),
                        "parent": format!("r-{i}-u"),
                        "children": [],
                        "message": {
                            "id": format!("r-{i}-a"),
                            "author": { "role": "assistant" },
                            "content": { "content_type": "text", "parts": [payload] }
                        }
                    }
                }
            });
            serde_json::to_writer(&mut f, &item).unwrap();
        }
        f.write_all(b"]").unwrap();
    }

    let mut vault = Vault::open(dir.path().join("vault")).unwrap();
    let scope = vault.create_account_scope("chatgpt", "rss", None).unwrap();
    let mut opts = FileImportOptions::for_scope(&scope.id);
    opts.limits.max_batch_payload_bytes = batch_limit;
    let rep = vault.ingest_file(&path, &opts).unwrap();
    assert_eq!(rep.inserted_conversations, conv_count);
    assert!(rep.peak_retained_batch_bytes <= batch_limit);
    println!(
        "b2_06_rss conv_count={conv_count} total_body_bytes={} peak_retained_batch_bytes={}",
        conv_count * body_bytes,
        rep.peak_retained_batch_bytes
    );
    rep.peak_retained_batch_bytes
}

#[test]
fn b2_06_rss_small_archive() {
    let retained = run_b2_06_rss_probe(4, 64 * 1024, 128 * 1024);
    assert!(retained <= 128 * 1024);
}

#[test]
fn b2_06_rss_large_archive() {
    let retained = run_b2_06_rss_probe(200, 64 * 1024, 128 * 1024);
    assert!(retained <= 128 * 1024);
}

/// B2-07 regression: independent external random secret key + domain-separated HMAC-SHA256 tags,
/// restart consistency, cross-vault isolation, unavailable/mismatched key refusal (no silent regen),
/// and legacy unkeyed tag detection + explicit user reconfirmation (no silent rebind).
#[test]
fn b2_07_keyed_hmac_account_tags_isolation_missing_key_and_legacy_reconfirmation() {
    let dir = TempDir::new().unwrap();
    let zip_path = fixtures_root().join("chatgpt/export_sharded.zip");

    // 1. Vault A binds 36-byte CQK1 keyed HMAC tag; secret is NOT stored inside SQLite!
    let vault_a_dir = dir.path().join("vault_a");
    let keys_a_dir = dir.path().join("keys_a");
    let mut vault_a = Vault::open_with_key_source(
        &vault_a_dir,
        IdentityKeySource::PrivateKeyDir(keys_a_dir.clone()),
    )
    .unwrap();
    assert!(vault_a.identity_key_available());
    assert!(vault_a.health().unwrap().identity_key_available);

    let scope_a = vault_a.create_account_scope("chatgpt", "A", None).unwrap();
    vault_a
        .ingest_file(&zip_path, &FileImportOptions::for_scope(&scope_a.id))
        .unwrap();

    let vault_a_id = vault_a.vault_id().to_string();
    let key_file_a = keys_a_dir.join(format!("{vault_a_id}.key"));
    let raw_key_bytes = fs::read(&key_file_a).expect("external key file must exist");
    assert_eq!(raw_key_bytes.len(), 32);

    let tag_a: Vec<u8> = open_ro_conn(&vault_a)
        .query_row(
            "SELECT account_tag FROM account_scopes WHERE id = ?1",
            params![&scope_a.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tag_a.len(), 36);
    assert_eq!(&tag_a[..4], b"CQK1");
    assert_ne!(
        tag_a,
        compute_legacy_unkeyed_account_tag(&vault_a_id, "chatgpt", "synth-cgpt-acct-1")
    );
    // Verify raw secret bytes never appear inside SQLite database file!
    let raw_db_bytes = fs::read(vault_a_dir.join("archive.sqlite3")).unwrap();
    assert!(
        !raw_db_bytes
            .windows(32)
            .any(|w| w == raw_key_bytes.as_slice()),
        "secret key must never be stored in sqlite database"
    );
    vault_a.close().unwrap();

    // 2. Same vault restart consistency: reopening verifies same key and matches bound tag
    let mut vault_a_reopen = Vault::open_with_key_source(
        &vault_a_dir,
        IdentityKeySource::PrivateKeyDir(keys_a_dir.clone()),
    )
    .unwrap();
    assert!(vault_a_reopen.identity_key_available());
    let mut no_skip = FileImportOptions::for_scope(&scope_a.id);
    no_skip.allow_fast_skip = false;
    let re = vault_a_reopen.ingest_file(&zip_path, &no_skip).unwrap();
    assert_eq!(re.inserted_conversations, 0);
    vault_a_reopen.close().unwrap();

    // 3. Cross-vault isolation: Vault B produces a completely different keyed tag for same account
    let mut vault_b = Vault::open_with_key_source(
        dir.path().join("vault_b"),
        IdentityKeySource::PrivateKeyDir(dir.path().join("keys_b")),
    )
    .unwrap();
    let scope_b = vault_b.create_account_scope("chatgpt", "B", None).unwrap();
    vault_b
        .ingest_file(&zip_path, &FileImportOptions::for_scope(&scope_b.id))
        .unwrap();
    let tag_b: Vec<u8> = open_ro_conn(&vault_b)
        .query_row(
            "SELECT account_tag FROM account_scopes WHERE id = ?1",
            params![&scope_b.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tag_b.len(), 36);
    assert_ne!(tag_a, tag_b);
    vault_b.close().unwrap();

    // 4. Key unavailable (missing key file): NEVER silently regenerates key or binds tag!
    fs::remove_file(&key_file_a).unwrap();
    let mut vault_a_nokey = Vault::open_with_key_source(
        &vault_a_dir,
        IdentityKeySource::PrivateKeyDir(keys_a_dir.clone()),
    )
    .unwrap();
    assert!(!vault_a_nokey.identity_key_available());
    assert!(
        !key_file_a.exists(),
        "must never silently regenerate missing key"
    );
    let unbound_scope = vault_a_nokey
        .create_account_scope("chatgpt", "unbound-nokey", None)
        .unwrap();
    assert!(matches!(
        vault_a_nokey.ingest_file(&zip_path, &FileImportOptions::for_scope(&unbound_scope.id)),
        Err(CoreError::IdentityKeyUnavailable)
    ));
    assert!(matches!(
        vault_a_nokey.ingest_file(&zip_path, &FileImportOptions::for_scope(&scope_a.id)),
        Err(CoreError::IdentityKeyUnavailable)
    ));
    // Verify unbound scope stayed unbound
    let still_null: bool = open_ro_conn(&vault_a_nokey)
        .query_row(
            "SELECT account_tag IS NULL FROM account_scopes WHERE id = ?1",
            params![&unbound_scope.id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(still_null);
    // Manual paste still works when identity key is unavailable
    let manual_scope = vault_a_nokey
        .create_account_scope("manual", "manual-nokey", None)
        .unwrap();
    let manual_res = vault_a_nokey.ingest_manual(
        &ManualPasteRequest {
            scope_id: manual_scope.id,
            platform: "manual".to_string(),
            mode: ManualPasteMode::Fragment,
            title: Some("无密钥可读可手动保存".to_string()),
            text: "手动粘贴不依赖强账号绑定密钥".to_string(),
            answer_text: None,
            source_url: None,
            is_demo: false,
        },
        &IngestLimits::default(),
    );
    assert!(manual_res.is_ok());
    vault_a_nokey.close().unwrap();

    // 5. Wrong/substituted key detected via identity_key_check mismatch -> IdentityKeyUnavailable!
    fs::write(&key_file_a, [0x42u8; 32]).unwrap();
    let mut vault_a_wrong = Vault::open_with_key_source(
        &vault_a_dir,
        IdentityKeySource::PrivateKeyDir(keys_a_dir.clone()),
    )
    .unwrap();
    assert!(!vault_a_wrong.identity_key_available());
    assert!(matches!(
        vault_a_wrong.ingest_file(&zip_path, &FileImportOptions::for_scope(&scope_a.id)),
        Err(CoreError::IdentityKeyUnavailable)
    ));
    vault_a_wrong.close().unwrap();

    // 6. Legacy unkeyed 32-byte tag recognition & explicit user reconfirmation (no silent rebind!)
    let mut vault_leg = Vault::open_with_key_source(
        dir.path().join("vault_legacy"),
        IdentityKeySource::PrivateKeyDir(dir.path().join("keys_legacy")),
    )
    .unwrap();
    let legacy_tag =
        compute_legacy_unkeyed_account_tag(vault_leg.vault_id(), "chatgpt", "synth-cgpt-acct-1");
    let legacy_scope = vault_leg
        .create_account_scope("chatgpt", "Legacy Scope", Some(&legacy_tag))
        .unwrap();

    // Preview detects legacy tag and marks reconfirmation required
    let prev = vault_leg
        .preview_file_import(&zip_path, &FileImportOptions::for_scope(&legacy_scope.id))
        .unwrap();
    assert!(prev.scope_conflict);
    assert!(prev
        .warning_codes
        .iter()
        .any(|w| w == "legacy_account_tag_reconfirmation_required"));

    // Normal ingest refuses silent rebind!
    assert!(matches!(
        vault_leg.ingest_file(&zip_path, &FileImportOptions::for_scope(&legacy_scope.id)),
        Err(CoreError::LegacyAccountTagReconfirmationRequired)
    ));
    let still_legacy: Vec<u8> = open_ro_conn(&vault_leg)
        .query_row(
            "SELECT account_tag FROM account_scopes WHERE id = ?1",
            params![&legacy_scope.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(still_legacy, legacy_tag);

    // Different account cannot upgrade legacy tag even if confirm_legacy_tag_upgrade = true!
    let other_zip = dir.path().join("legacy_other.zip");
    let conv_bytes = fs::read(fixtures_root().join("chatgpt/export_v1.json")).unwrap();
    fs::write(
        &other_zip,
        build_stored_zip(&[
            ("conversations.json", &conv_bytes),
            ("user.json", br#"{"id":"different-user"}"#),
        ]),
    )
    .unwrap();
    let mut confirm_opts = FileImportOptions::for_scope(&legacy_scope.id);
    confirm_opts.confirm_legacy_tag_upgrade = true;
    assert!(matches!(
        vault_leg.ingest_file(&other_zip, &confirm_opts),
        Err(CoreError::AccountScopeConflict)
    ));

    // Matching account WITH explicit confirm_legacy_tag_upgrade = true upgrades to CQK1 HMAC tag!
    let upgraded = vault_leg.ingest_file(&zip_path, &confirm_opts).unwrap();
    assert_eq!(upgraded.inserted_conversations, 2);
    let new_tag: Vec<u8> = open_ro_conn(&vault_leg)
        .query_row(
            "SELECT account_tag FROM account_scopes WHERE id = ?1",
            params![&legacy_scope.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(new_tag.len(), 36);
    assert_eq!(&new_tag[..4], b"CQK1");

    // Subsequent normal imports (without confirm flag) succeed cleanly
    let follow_up = vault_leg
        .ingest_file(&zip_path, &FileImportOptions::for_scope(&legacy_scope.id))
        .unwrap();
    assert_eq!(follow_up.inserted_conversations, 0);
}
