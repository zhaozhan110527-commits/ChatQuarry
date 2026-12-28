//! Batch 4 core integration tests: single-conversation Markdown/Obsidian export,
//! single-conversation permanent deletion with FTS/WAL scrub and keyed re-import blocking,
//! and manual consistent plaintext backup & isolated verified restore with rollback
//! (FRAMEWORK_V2 §8–§9, CONFIRM_V01 §2/§4/§5, AUDIT_BATCH3_R3 handoff).

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use cq_core::domain::{
    CoreError, DeleteConversationRequest, ExportFormat, ExportMarkdownRequest, FileImportOptions,
    IdentityKeySource, IngestLimits, ManualPasteMode, ManualPasteRequest, MessageWindowRequest,
    RestoreOptions, SearchQuery,
};
use cq_core::export::build_safe_export_filename;
use cq_core::storage::Vault;
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests")
        .join("fixtures")
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn sha256_hex_file(path: &Path) -> String {
    let bytes = fs::read(path).expect("read file for sha256");
    let digest = Sha256::digest(&bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn write_backup_zip(zip_path: &Path, manifest_json: &[u8], db_bytes: &[u8]) {
    let f = File::create(zip_path).expect("create custom zip");
    let mut zw = ZipWriter::new(f);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zw.start_file("manifest.json", opts).unwrap();
    zw.write_all(manifest_json).unwrap();
    zw.start_file("archive.sqlite3", opts).unwrap();
    zw.write_all(db_bytes).unwrap();
    zw.finish().unwrap();
}

fn extract_backup_zip_parts(zip_path: &Path) -> (serde_json::Value, Vec<u8>) {
    let f = File::open(zip_path).expect("open zip");
    let mut za = ZipArchive::new(f).expect("read zip");
    let mut m_buf = Vec::new();
    za.by_name("manifest.json")
        .unwrap()
        .read_to_end(&mut m_buf)
        .unwrap();
    let mut db_buf = Vec::new();
    za.by_name("archive.sqlite3")
        .unwrap()
        .read_to_end(&mut db_buf)
        .unwrap();
    (serde_json::from_slice(&m_buf).unwrap(), db_buf)
}

#[test]
fn export_safe_filename_normalization_reserved_names_utf8_limit_and_non_overwrite() {
    // 1. NFD -> NFC normalization
    let nfd_title = "Cafe\u{0301} Re\u{0301}sume\u{0301}";
    let fn_nfc = build_safe_export_filename(nfd_title, "12345678-abcd", "md", None);
    assert!(fn_nfc.contains("Café"), "expected NFC Café in {fn_nfc}");
    assert!(fn_nfc.len() <= 160);

    // 2. Illegal chars, control chars, BiDi overrides, trailing dots/spaces
    let nasty = "\u{202E}bad<>:\"/\\|?*\x00\x1F title...   ";
    let fn_clean = build_safe_export_filename(nasty, "abcd1234", "md", None);
    for ch in [
        '<', '>', ':', '"', '/', '\\', '|', '?', '*', '\0', '\u{202E}',
    ] {
        assert!(
            !fn_clean.contains(ch),
            "forbidden char {ch:?} leaked into {fn_clean}"
        );
    }
    assert!(fn_clean.ends_with(".md"));
    assert!(fn_clean.len() <= 160);

    // 3. Dot-only names and Windows reserved device names
    for reserved in [
        "CON", "prn", "AUX", "nul", "COM1", "COM9.txt", "LPT1", "lpt9.md",
    ] {
        let name = build_safe_export_filename(reserved, "deadbeef", "md", None);
        assert!(
            name.starts_with("conv_"),
            "reserved device name {reserved} must be prefixed, got {name}"
        );
    }
    let dots_only = build_safe_export_filename("...", "deadbeef", "md", None);
    assert!(dots_only.starts_with("conversation-"));

    // 4. Long CJK title strictly bounded to <= 160 UTF-8 bytes even with max collision suffix
    let long_cjk = "研究笔记与跨平台检索实验记录".repeat(12);
    assert!(long_cjk.len() > 400);
    let fn_long = build_safe_export_filename(&long_cjk, "abcdef0123456789", "md", Some(9999));
    assert!(
        fn_long.len() <= 160,
        "filename {} bytes exceeds 160-byte cap",
        fn_long.len()
    );
    assert!(fn_long.ends_with("-abcdef01-9999.md"));

    // 5. Atomic non-overwriting creation + symlink rejection
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path().join("vault")).unwrap();
    let scope = vault
        .create_account_scope("manual", "导出测试", None)
        .unwrap();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Fragment,
                title: Some("CON".into()),
                text: "导出测试正文内容".into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    let conv_id = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations[0]
        .conv_id
        .clone();

    let out_dir = tmp.path().join("exports");
    fs::create_dir_all(&out_dir).unwrap();

    let r1 = vault
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id: conv_id.clone(),
            format: ExportFormat::Markdown,
            output_dir: out_dir.display().to_string(),
            include_reasoning: false,
            branch_leaf_msg_id: None,
        })
        .unwrap();
    let r2 = vault
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id: conv_id.clone(),
            format: ExportFormat::Markdown,
            output_dir: out_dir.display().to_string(),
            include_reasoning: false,
            branch_leaf_msg_id: None,
        })
        .unwrap();
    let r3 = vault
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id: conv_id.clone(),
            format: ExportFormat::ObsidianMarkdown,
            output_dir: out_dir.display().to_string(),
            include_reasoning: false,
            branch_leaf_msg_id: None,
        })
        .unwrap();

    assert_ne!(r1.file_name, r2.file_name);
    assert_ne!(r2.file_name, r3.file_name);
    assert_ne!(r1.file_name, r3.file_name);
    assert!(r1.file_name.starts_with("conv_CON-"));
    assert!(Path::new(&r1.output_path).is_file());
    assert!(Path::new(&r2.output_path).is_file());
    assert!(Path::new(&r3.output_path).is_file());
    assert!(r1.plaintext_export_notice);

    #[cfg(unix)]
    {
        let link_dir = tmp.path().join("exports_symlink");
        std::os::unix::fs::symlink(&out_dir, &link_dir).unwrap();
        let err = vault
            .export_conversation_markdown(&ExportMarkdownRequest {
                conv_id,
                format: ExportFormat::Markdown,
                output_dir: link_dir.display().to_string(),
                include_reasoning: false,
                branch_leaf_msg_id: None,
            })
            .expect_err("symlink output_dir must be rejected");
        assert!(matches!(err, CoreError::SymlinkRejected));
    }
}

#[test]
fn export_complete_multi_page_181_block_message_and_obsidian_sanitization() {
    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    let mut vault = Vault::open(&vault_dir).unwrap();
    let scope = vault
        .create_account_scope("chatgpt", "多块导出验证", None)
        .unwrap();

    // 1. AUDIT_BATCH3_R3 handoff verification: 180 text blocks + 1 missing attachment (181 blocks)
    //    spanning multiple reader pages in `get_messages_window`, MUST export 100% completely!
    let mut parts: Vec<serde_json::Value> = Vec::with_capacity(181);
    for i in 0..180usize {
        let pad = "x".repeat(6000);
        parts.push(serde_json::Value::String(format!(
            "PART_{i:03}_SENTINEL {pad}"
        )));
    }
    parts.push(serde_json::json!({
        "content_type": "image_asset_pointer",
        "asset_pointer": "file-service://file-synthetic-001"
    }));

    let cgpt_181 = serde_json::json!([
        {
            "id": "conv-181-export",
            "title": "181块完整导出验证",
            "create_time": 1730000000.0,
            "update_time": 1730000500.0,
            "current_node": "m-asst",
            "mapping": {
                "root": {
                    "id": "root",
                    "parent": null,
                    "children": ["m-user"],
                    "message": null
                },
                "m-user": {
                    "id": "m-user",
                    "parent": "root",
                    "children": ["m-asst"],
                    "message": {
                        "id": "m-user",
                        "author": {"role": "user"},
                        "create_time": 1730000010.0,
                        "content": {"content_type": "text", "parts": ["请生成全部 181 块内容和附件。"]}
                    }
                },
                "m-asst": {
                    "id": "m-asst",
                    "parent": "m-user",
                    "children": [],
                    "message": {
                        "id": "m-asst",
                        "author": {"role": "assistant"},
                        "create_time": 1730000100.0,
                        "metadata": {
                            "model_slug": "gpt-4o-synthetic",
                            "attachments": [
                                {"name": "synthetic_report.xlsx", "mime_type": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"}
                            ]
                        },
                        "content": {"content_type": "multimodal_text", "parts": parts}
                    }
                }
            }
        }
    ]);
    let json_181_path = tmp.path().join("chatgpt_181.json");
    fs::write(&json_181_path, serde_json::to_vec(&cgpt_181).unwrap()).unwrap();
    vault
        .ingest_file(&json_181_path, &FileImportOptions::for_scope(&scope.id))
        .unwrap();

    let conv_181_id = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations[0]
        .conv_id
        .clone();

    // Confirm reader window genuinely paginates the 181-block assistant message (omitted_block_count > 0),
    // proving export reads canonical SQLite directly rather than the reader preview!
    let first_win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: conv_181_id.clone(),
            anchor_msg_id: None,
            before: 5,
            after: 5,
            highlight_query: None,
        })
        .unwrap();
    let asst_msg_id = first_win
        .next_anchor_msg_id
        .clone()
        .expect("181-block assistant message should exceed first window budget");
    let reader_win = vault
        .get_messages_window(&MessageWindowRequest {
            conv_id: conv_181_id.clone(),
            anchor_msg_id: Some(asst_msg_id),
            before: 5,
            after: 5,
            highlight_query: None,
        })
        .unwrap();
    assert!(
        reader_win
            .messages
            .iter()
            .any(|m| m.omitted_block_count > 0),
        "expected 181-block message to paginate in reader window"
    );

    let out_dir = tmp.path().join("exports");
    fs::create_dir_all(&out_dir).unwrap();
    let exp_181 = vault
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id: conv_181_id.clone(),
            format: ExportFormat::Markdown,
            output_dir: out_dir.display().to_string(),
            include_reasoning: false,
            branch_leaf_msg_id: None,
        })
        .unwrap();
    // 1 user text block + 180 assistant text blocks + 1 missing image_ref + 1 missing attachment = 183 blocks!
    assert_eq!(exp_181.message_count, 2);
    assert_eq!(exp_181.block_count, 183);
    assert!(
        exp_181
            .omissions
            .iter()
            .any(|o| o == "missing_attachments:2"),
        "expected missing_attachments:2 in {:?}",
        exp_181.omissions
    );
    let md_181 = fs::read_to_string(&exp_181.output_path).unwrap();
    assert!(md_181.contains("PART_000_SENTINEL"));
    assert!(md_181.contains("PART_090_SENTINEL"));
    assert!(md_181.contains("PART_179_SENTINEL"));
    assert!(md_181.contains("synthetic_report.xlsx"));

    // 2. Hostile title, branches, reasoning, code fence containing ```, raw HTML, remote image, bad links
    let hostile_cgpt = serde_json::json!([
        {
            "id": "conv-hostile-md",
            "title": "标题: !!str \"quoted\"\n<script>alert(1)</script>",
            "create_time": 1730001000.0,
            "update_time": 1730002000.0,
            "current_node": "m-branch-active",
            "mapping": {
                "root": {
                    "id": "root",
                    "parent": null,
                    "children": ["m-u"],
                    "message": null
                },
                "m-u": {
                    "id": "m-u",
                    "parent": "root",
                    "children": ["m-branch-active", "m-branch-other"],
                    "message": {
                        "id": "m-u",
                        "author": {"role": "user"},
                        "create_time": 1730001010.0,
                        "content": {
                            "content_type": "text",
                            "parts": [
                                "请检查 <script>xss()</script> 与 <img src=x onerror=alert(1)>，还有远程图 ![跟踪图](https://tracker.example/p.png) 和坏链接 [点我](javascript:alert(1)) 与正常链接 [文档](https://example.org/doc)。\n```python\nprint('unclosed fence')"
                            ]
                        }
                    }
                },
                "m-branch-active": {
                    "id": "m-branch-active",
                    "parent": "m-u",
                    "children": [],
                    "message": {
                        "id": "m-branch-active",
                        "author": {"role": "assistant"},
                        "create_time": 1730001100.0,
                        "content": {
                            "content_type": "code",
                            "language": "markdown",
                            "text": "示例嵌套围栏：\n```rust\nfn main() {}\n```"
                        }
                    }
                },
                "m-branch-other": {
                    "id": "m-branch-other",
                    "parent": "m-u",
                    "children": [],
                    "message": {
                        "id": "m-branch-other",
                        "author": {"role": "assistant"},
                        "create_time": 1730001050.0,
                        "content": {"content_type": "text", "parts": ["非当前分支内容"]}
                    }
                }
            }
        }
    ]);
    let hostile_path = tmp.path().join("hostile.json");
    fs::write(&hostile_path, serde_json::to_vec(&hostile_cgpt).unwrap()).unwrap();
    vault
        .ingest_file(&hostile_path, &FileImportOptions::for_scope(&scope.id))
        .unwrap();

    let hostile_conv_id = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations
        .into_iter()
        .find(|c| c.conv_id != conv_181_id)
        .unwrap()
        .conv_id;

    let exp_obs = vault
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id: hostile_conv_id,
            format: ExportFormat::ObsidianMarkdown,
            output_dir: out_dir.display().to_string(),
            include_reasoning: false,
            branch_leaf_msg_id: None,
        })
        .unwrap();
    let obs_md = fs::read_to_string(&exp_obs.output_path).unwrap();

    // YAML Frontmatter safely double-quoted without raw unescaped newlines breaking frontmatter
    assert!(obs_md.starts_with("---\nformat: \"chatquarry-obsidian-v1\"\n"));
    assert!(obs_md.contains("title: \"标题: !!str \\\"quoted\\\"\\n<script>alert(1)</script>\"\n"));
    // Body & H1 escaped raw HTML, neutralized remote image, stripped javascript:, kept https://, closed fence
    assert!(!obs_md.contains("\n# 标题: !!str \"quoted\"\n<script>"));
    assert!(obs_md.contains("&lt;script>xss()&lt;/script>"));
    assert!(obs_md.contains("&lt;img src=x onerror=alert(1)>"));
    assert!(!obs_md.contains("![跟踪图](https://tracker.example/p.png)"));
    assert!(obs_md.contains("[远程图片占位: 跟踪图 (tracker.example)]"));
    assert!(!obs_md.contains("javascript:alert(1)"));
    assert!(obs_md.contains("[文档](https://example.org/doc)"));
    // Code block containing ``` must use a 4-backtick fence!
    assert!(obs_md.contains("````markdown\n"));
    assert!(obs_md.contains("\n````\n"));
    // Omission disclosure for non-active sibling branch
    assert!(exp_obs
        .omissions
        .iter()
        .any(|o| o == "other_branches_omitted:1"));
    assert!(!obs_md.contains("非当前分支内容"));
    // Zero internal vault paths leaked
    assert!(!obs_md.contains(&vault_dir.display().to_string()));
    assert!(!obs_md.contains("archive.sqlite3"));

    // DeepSeek reasoning omission vs opt-in inclusion
    let ds_scope = vault
        .create_account_scope("deepseek", "DeepSeek推理导出", None)
        .unwrap();
    vault
        .ingest_file(
            fixtures_root().join("deepseek/export_v1.json"),
            &FileImportOptions::for_scope(&ds_scope.id),
        )
        .unwrap();
    let ds_convs = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations;
    let ds_conv = ds_convs
        .into_iter()
        .find(|c| c.platform == "deepseek" && c.title.contains("DeepSeek R1"))
        .unwrap();
    let ds_default = vault
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id: ds_conv.conv_id.clone(),
            format: ExportFormat::Markdown,
            output_dir: out_dir.display().to_string(),
            include_reasoning: false,
            branch_leaf_msg_id: None,
        })
        .unwrap();
    assert!(
        ds_default
            .omissions
            .iter()
            .any(|o| o.starts_with("collapsed_reasoning_omitted:")),
        "expected collapsed_reasoning_omitted in {:?}",
        ds_default.omissions
    );
    let ds_with_reason = vault
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id: ds_conv.conv_id,
            format: ExportFormat::Markdown,
            output_dir: out_dir.display().to_string(),
            include_reasoning: true,
            branch_leaf_msg_id: None,
        })
        .unwrap();
    assert!(!ds_with_reason
        .omissions
        .iter()
        .any(|o| o.starts_with("collapsed_reasoning_omitted:")));
    let ds_md = fs::read_to_string(&ds_with_reason.output_path).unwrap();
    assert!(ds_md.contains("**[Visible Reasoning]**"));
}

#[test]
fn delete_conversation_scrubs_fts_and_wal_blocks_reimport_and_allows_explicit_clear() {
    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    let mut vault = Vault::open(&vault_dir).unwrap();
    let scope = vault
        .create_account_scope("chatgpt", "删除测试账号", None)
        .unwrap();

    let secret_native_id = "conv-secret-native-99887766";
    let secret_title = "DELETE_SECRET_TITLE_XYZ987";
    let secret_body = "DELETE_SECRET_BODY_QWE654_UNIQUE_SENTINEL";
    let surviving_body = "SURVIVING_CONV_BODY_ABC123_STAYS_INTACT";

    let export_json = serde_json::json!([
        {
            "id": secret_native_id,
            "title": secret_title,
            "create_time": 1730100000.0,
            "update_time": 1730100100.0,
            "current_node": "m-a1",
            "mapping": {
                "root": {"id": "root", "parent": null, "children": ["m-u1"], "message": null},
                "m-u1": {
                    "id": "m-u1", "parent": "root", "children": ["m-a1"],
                    "message": {
                        "id": "m-u1", "author": {"role": "user"}, "create_time": 1730100010.0,
                        "content": {"content_type": "text", "parts": ["秘密问题测试"]}
                    }
                },
                "m-a1": {
                    "id": "m-a1", "parent": "m-u1", "children": [],
                    "message": {
                        "id": "m-a1", "author": {"role": "assistant"}, "create_time": 1730100020.0,
                        "content": {"content_type": "text", "parts": [secret_body]}
                    }
                }
            }
        },
        {
            "id": "conv-surviving-002",
            "title": "保留的正常会话",
            "create_time": 1730200000.0,
            "update_time": 1730200100.0,
            "current_node": "m-u2",
            "mapping": {
                "root": {"id": "root", "parent": null, "children": ["m-u2"], "message": null},
                "m-u2": {
                    "id": "m-u2", "parent": "root", "children": [],
                    "message": {
                        "id": "m-u2", "author": {"role": "user"}, "create_time": 1730200010.0,
                        "content": {"content_type": "text", "parts": [surviving_body]}
                    }
                }
            }
        }
    ]);
    let export_path = tmp.path().join("two_convs.json");
    fs::write(&export_path, serde_json::to_vec(&export_json).unwrap()).unwrap();

    let first_imp = vault
        .ingest_file(&export_path, &FileImportOptions::for_scope(&scope.id))
        .unwrap();
    assert_eq!(first_imp.inserted_conversations, 2);

    // Find Conv 1 ID
    let hit = vault.search(&SearchQuery::simple(secret_body)).unwrap();
    assert_eq!(hit.total_conversations, 1);
    let del_conv_id = hit.hits[0].conv_id.clone();

    // 1. Preview deletion accuracy
    let preview = vault.preview_delete_conversation(&del_conv_id).unwrap();
    assert_eq!(preview.message_count, 2);
    assert_eq!(preview.revision_count, 2);
    assert!(preview.block_count >= 2);
    assert!(preview.has_reliable_source_id);
    assert!(preview.identity_key_available);
    assert!(preview.can_block_reimport);

    // 2. Permanent delete WITH block_reimport = true
    let del_rep = vault
        .delete_conversation(&DeleteConversationRequest {
            conv_id: del_conv_id.clone(),
            block_reimport: true,
        })
        .unwrap();
    assert!(del_rep.reimport_blocked);
    assert!(del_rep.markers_written >= 1);
    assert!(del_rep.wal_truncated);
    assert!(!del_rep.wal_cleanup_pending);

    // Immediately unsearchable & unlisted; surviving conversation untouched
    assert_eq!(
        vault
            .search(&SearchQuery::simple(secret_body))
            .unwrap()
            .total_conversations,
        0
    );
    assert_eq!(
        vault
            .search(&SearchQuery::simple(secret_title))
            .unwrap()
            .total_conversations,
        0
    );
    assert_eq!(
        vault
            .search(&SearchQuery::simple(surviving_body))
            .unwrap()
            .total_conversations,
        1
    );
    assert_eq!(
        vault
            .list_conversations(&Default::default())
            .unwrap()
            .total_count,
        1
    );

    // 3. Close vault and verify PRAGMA integrity_check == "ok" AND RAW SQLite & WAL files contain ZERO residual secret bytes!
    vault.close().unwrap();
    {
        let check_conn = Connection::open(vault_dir.join("archive.sqlite3")).unwrap();
        let ic: String = check_conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            ic, "ok",
            "PRAGMA integrity_check must stay ok after FTS5 secure-delete"
        );
    }
    let db_bytes = fs::read(vault_dir.join("archive.sqlite3")).unwrap();
    assert!(
        !contains_bytes(&db_bytes, secret_body.as_bytes()),
        "deleted body sentinel remained in archive.sqlite3!"
    );
    assert!(
        !contains_bytes(&db_bytes, secret_title.as_bytes()),
        "deleted title sentinel remained in archive.sqlite3!"
    );
    assert!(
        !contains_bytes(&db_bytes, secret_native_id.as_bytes()),
        "plaintext deleted native_id must NOT be stored in archive.sqlite3!"
    );
    let wal_path = vault_dir.join("archive.sqlite3-wal");
    if wal_path.exists() {
        let wal_bytes = fs::read(&wal_path).unwrap();
        assert!(
            !contains_bytes(&wal_bytes, secret_body.as_bytes()),
            "deleted body sentinel remained in WAL!"
        );
        assert!(
            !contains_bytes(&wal_bytes, secret_title.as_bytes()),
            "deleted title sentinel remained in WAL!"
        );
    }

    // 4. Reopen and re-import the exact same export file -> deleted conv MUST stay blocked!
    let mut vault = Vault::open(&vault_dir).unwrap();
    let reimp_1 = vault
        .ingest_file(&export_path, &FileImportOptions::for_scope(&scope.id))
        .unwrap();
    assert_eq!(reimp_1.inserted_conversations, 0);
    assert!(reimp_1.skipped_conversations >= 1);
    assert!(
        reimp_1
            .warning_codes
            .iter()
            .any(|w| w == "skipped_deleted_conversation"),
        "expected skipped_deleted_conversation in {:?}",
        reimp_1.warning_codes
    );
    assert_eq!(
        vault
            .list_conversations(&Default::default())
            .unwrap()
            .total_count,
        1
    );

    // Second repeated re-import also keeps it deleted
    let reimp_2 = vault
        .ingest_file(&export_path, &FileImportOptions::for_scope(&scope.id))
        .unwrap();
    assert_eq!(reimp_2.inserted_conversations, 0);
    assert_eq!(
        vault
            .list_conversations(&Default::default())
            .unwrap()
            .total_count,
        1
    );

    // 5. Inspect & explicitly clear deletion markers -> re-import NOW restores Conv 1!
    let summaries = vault.list_deletion_marker_summary().unwrap();
    let scope_sum = summaries
        .iter()
        .find(|s| s.scope_id == scope.id)
        .expect("scope marker summary");
    assert!(scope_sum.marker_count >= 1);

    let cleared = vault.clear_deletion_markers(&scope.id).unwrap();
    assert!(cleared >= 1);
    let after_clear_sum = vault
        .list_deletion_marker_summary()
        .unwrap()
        .into_iter()
        .find(|s| s.scope_id == scope.id)
        .unwrap();
    assert_eq!(after_clear_sum.marker_count, 0);

    let reimp_allowed = vault
        .ingest_file(&export_path, &FileImportOptions::for_scope(&scope.id))
        .unwrap();
    assert!(!reimp_allowed.fast_skipped);
    assert_eq!(reimp_allowed.inserted_conversations, 1);
    assert_eq!(
        vault
            .search(&SearchQuery::simple(secret_body))
            .unwrap()
            .total_conversations,
        1
    );
}

#[test]
fn delete_without_reimport_block_manual_limitation_and_missing_key_fail_closed() {
    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    let mut vault = Vault::open(&vault_dir).unwrap();

    // 1. Delete platform conv with block_reimport = false -> re-import restores it
    let cgpt_scope = vault
        .create_account_scope("chatgpt", "允许重导测试", None)
        .unwrap();
    let cgpt_file = fixtures_root().join("chatgpt/export_v1.json");
    vault
        .ingest_file(&cgpt_file, &FileImportOptions::for_scope(&cgpt_scope.id))
        .unwrap();
    let convs_before = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations;
    let first_id = convs_before[0].conv_id.clone();

    let del_noblock = vault
        .delete_conversation(&DeleteConversationRequest {
            conv_id: first_id,
            block_reimport: false,
        })
        .unwrap();
    assert!(!del_noblock.reimport_blocked);
    assert_eq!(del_noblock.markers_written, 0);

    let reimp = vault
        .ingest_file(&cgpt_file, &FileImportOptions::for_scope(&cgpt_scope.id))
        .unwrap();
    assert_eq!(reimp.inserted_conversations, 1);

    // 2. Manual paste without reliable ID: honest limitation, never globally blocks short text
    let manual_scope = vault
        .create_account_scope("manual", "手动粘贴删除测试", None)
        .unwrap();
    let paste_req = ManualPasteRequest {
        scope_id: manual_scope.id.clone(),
        platform: "manual".into(),
        mode: ManualPasteMode::Fragment,
        title: Some("短文本片段".into()),
        text: "谢谢".into(),
        answer_text: None,
        source_url: None,
        is_demo: false,
    };
    vault
        .ingest_manual(&paste_req, &IngestLimits::default())
        .unwrap();
    let manual_conv_id = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations
        .into_iter()
        .find(|c| c.scope_id == manual_scope.id)
        .unwrap()
        .conv_id;

    let m_prev = vault.preview_delete_conversation(&manual_conv_id).unwrap();
    assert!(!m_prev.has_reliable_source_id);
    assert!(!m_prev.can_block_reimport);

    let m_del = vault
        .delete_conversation(&DeleteConversationRequest {
            conv_id: manual_conv_id,
            block_reimport: true,
        })
        .unwrap();
    assert!(!m_del.reimport_blocked);
    assert_eq!(m_del.markers_written, 0);
    assert!(m_del
        .warning_codes
        .iter()
        .any(|w| w == "no_reliable_source_id_cannot_block_reimport"));

    // Another manual paste with the exact same short text is NOT globally blocked!
    let repaste = vault
        .ingest_manual(&paste_req, &IngestLimits::default())
        .unwrap();
    assert_eq!(repaste.inserted_conversations, 1);

    // 3. Delete one native-ID conv WITH marker while key IS available, then reopen WITHOUT key:
    //    (a) deleting another native-ID conv with block_reimport=true refuses with IdentityKeyUnavailable
    //    (b) importing into a scope with active deletion_markers refuses with IdentityKeyUnavailable
    let cgpt_items: Vec<_> = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations
        .into_iter()
        .filter(|c| c.scope_id == cgpt_scope.id)
        .collect();
    assert!(cgpt_items.len() >= 2);
    vault
        .delete_conversation(&DeleteConversationRequest {
            conv_id: cgpt_items[0].conv_id.clone(),
            block_reimport: true,
        })
        .unwrap();
    let remaining_cgpt_id = cgpt_items[1].conv_id.clone();
    vault.close().unwrap();

    let mut nokey_vault =
        Vault::open_with_key_source(&vault_dir, IdentityKeySource::Unavailable).unwrap();
    assert!(!nokey_vault.identity_key_available());

    let del_err = nokey_vault
        .delete_conversation(&DeleteConversationRequest {
            conv_id: remaining_cgpt_id.clone(),
            block_reimport: true,
        })
        .expect_err("must refuse writing deletion marker when identity key is unavailable");
    assert!(matches!(del_err, CoreError::IdentityKeyUnavailable));

    // Remaining conversation was NOT deleted when marker creation failed!
    assert!(nokey_vault
        .preview_delete_conversation(&remaining_cgpt_id)
        .is_ok());

    // Importing into scope with active deletion markers while key is unavailable MUST fail closed!
    let imp_err = nokey_vault
        .ingest_file(&cgpt_file, &FileImportOptions::for_scope(&cgpt_scope.id))
        .expect_err("must refuse bypassing active deletion markers without identity key");
    assert!(matches!(imp_err, CoreError::IdentityKeyUnavailable));
}

#[test]
fn backup_create_preview_restore_preserves_markers_rebuilds_fts_and_handles_failures() {
    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    let mut vault = Vault::open(&vault_dir).unwrap();
    let orig_vault_id = vault.vault_id().to_string();

    let cgpt_scope = vault
        .create_account_scope("chatgpt", "备份恢复测试", None)
        .unwrap();
    vault
        .ingest_file(
            fixtures_root().join("chatgpt/export_v1.json"),
            &FileImportOptions::for_scope(&cgpt_scope.id),
        )
        .unwrap();
    let initial_convs = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations;
    assert_eq!(initial_convs.len(), 2);
    let fav_conv_id = initial_convs[0].conv_id.clone();
    let del_later_conv_id = initial_convs[1].conv_id.clone();
    vault.set_conversation_favorite(&fav_conv_id, true).unwrap();

    // 1. Create consistent manual backup ZIP
    let backup_zip = tmp.path().join("my-backup.zip");
    let b_rep = vault.create_backup(&backup_zip).unwrap();
    assert_eq!(b_rep.manifest.format, "chatquarry-backup-v1");
    assert_eq!(b_rep.manifest.schema_version, 1);
    assert_eq!(b_rep.manifest.vault_id, orig_vault_id);
    assert!(b_rep.manifest.plaintext_backup);
    assert!(!b_rep.manifest.includes_identity_key);
    assert!(!b_rep.manifest.plaintext_warning_zh.is_empty());
    assert!(!b_rep.manifest.plaintext_warning_en.is_empty());
    assert_eq!(b_rep.manifest.counts.conversations, 2);
    assert_eq!(b_rep.manifest.counts.favorites, 1);
    assert_eq!(b_rep.manifest.counts.deletion_markers, 0);

    // Verify ZIP entries contain ONLY manifest.json + archive.sqlite3 (NO key file!)
    {
        let za = ZipArchive::new(File::open(&backup_zip).unwrap()).unwrap();
        assert_eq!(za.len(), 2);
        let mut names: Vec<String> = (0..za.len())
            .map(|i| za.name_for_index(i).unwrap().to_string())
            .collect();
        names.sort();
        assert_eq!(names, vec!["archive.sqlite3", "manifest.json"]);
    }

    // Refuses to silently overwrite existing backup file
    let overwrite_err = vault
        .create_backup(&backup_zip)
        .expect_err("create_backup must not overwrite existing file");
    assert!(matches!(overwrite_err, CoreError::FileAlreadyExists));

    // 2. Mutate live vault: delete one conversation with block_reimport=true + add manual note
    vault
        .delete_conversation(&DeleteConversationRequest {
            conv_id: del_later_conv_id,
            block_reimport: true,
        })
        .unwrap();
    let manual_scope = vault
        .create_account_scope("manual", "新笔记", None)
        .unwrap();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: manual_scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Fragment,
                title: Some("备份后新增笔记".into()),
                text: "AFTER_BACKUP_MUTATION_SENTINEL".into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();

    // 3. Preview restore detects deletion resurrection risk & accurate count diff
    let preview = vault.preview_restore_backup(&backup_zip).unwrap();
    assert!(preview.same_vault_id);
    assert!(!preview.identity_key_warning);
    assert!(preview.may_resurrect_deleted_conversations);
    assert_eq!(preview.current_deletion_markers_count, 1);
    assert_eq!(preview.manifest.counts.conversations, 2);
    assert_eq!(preview.current_counts.conversations, 2); // 1 surviving cgpt + 1 manual

    // 4. Hostile / corrupt / future-version backups NEVER touch live vault!
    let (base_manifest, base_db) = extract_backup_zip_parts(&backup_zip);

    // 4a. Truncated / non-ZIP file
    let bad_zip = tmp.path().join("corrupt.zip");
    fs::write(&bad_zip, b"not a zip file at all").unwrap();
    assert!(matches!(
        vault.preview_restore_backup(&bad_zip),
        Err(CoreError::BackupCorrupt(_))
    ));

    // 4b. Tampered DB byte inside ZIP (SHA-256 mismatch)
    let mut tampered_db = base_db.clone();
    let mid = tampered_db.len() / 2;
    tampered_db[mid] ^= 0xFF;
    let tampered_zip = tmp.path().join("tampered_sha.zip");
    write_backup_zip(
        &tampered_zip,
        &serde_json::to_vec(&base_manifest).unwrap(),
        &tampered_db,
    );
    assert!(matches!(
        vault.restore_from_backup(&tampered_zip, &RestoreOptions::default()),
        Err(CoreError::BackupCorrupt(_))
    ));

    // 4c. Future schema_version in manifest
    let mut future_manifest = base_manifest.clone();
    future_manifest["schema_version"] = serde_json::json!(99);
    let future_manifest_zip = tmp.path().join("future_manifest.zip");
    write_backup_zip(
        &future_manifest_zip,
        &serde_json::to_vec(&future_manifest).unwrap(),
        &base_db,
    );
    assert!(matches!(
        vault.restore_from_backup(&future_manifest_zip, &RestoreOptions::default()),
        Err(CoreError::UnsupportedFutureSchema {
            found: 99,
            supported: 1
        })
    ));

    // 4d. Manifest claims v1, but embedded SQLite has PRAGMA user_version = 99
    let future_db_path = tmp.path().join("future_sqlite.db");
    fs::write(&future_db_path, &base_db).unwrap();
    {
        let c = Connection::open(&future_db_path).unwrap();
        c.pragma_update(None, "user_version", 99u32).unwrap();
    }
    let future_db_bytes = fs::read(&future_db_path).unwrap();
    let mut future_db_manifest = base_manifest.clone();
    future_db_manifest["db_size_bytes"] = serde_json::json!(future_db_bytes.len());
    future_db_manifest["db_sha256"] = serde_json::json!(sha256_hex_file(&future_db_path));
    let future_sqlite_zip = tmp.path().join("future_sqlite.zip");
    write_backup_zip(
        &future_sqlite_zip,
        &serde_json::to_vec(&future_db_manifest).unwrap(),
        &future_db_bytes,
    );
    assert!(matches!(
        vault.restore_from_backup(&future_sqlite_zip, &RestoreOptions::default()),
        Err(CoreError::UnsupportedFutureSchema {
            found: 99,
            supported: 1
        })
    ));

    // 4e. Unexpected SQLite trigger (schema tamper with recomputed SHA-256)
    let trigger_db_path = tmp.path().join("trigger_sqlite.db");
    fs::write(&trigger_db_path, &base_db).unwrap();
    {
        let c = Connection::open(&trigger_db_path).unwrap();
        c.execute(
            "CREATE TRIGGER evil_trig AFTER INSERT ON conversations BEGIN SELECT 1; END;",
            [],
        )
        .unwrap();
    }
    let trigger_db_bytes = fs::read(&trigger_db_path).unwrap();
    let mut trigger_manifest = base_manifest.clone();
    trigger_manifest["db_size_bytes"] = serde_json::json!(trigger_db_bytes.len());
    trigger_manifest["db_sha256"] = serde_json::json!(sha256_hex_file(&trigger_db_path));
    let trigger_zip = tmp.path().join("trigger_tamper.zip");
    write_backup_zip(
        &trigger_zip,
        &serde_json::to_vec(&trigger_manifest).unwrap(),
        &trigger_db_bytes,
    );
    assert!(matches!(
        vault.restore_from_backup(&trigger_zip, &RestoreOptions::default()),
        Err(CoreError::SchemaIntegrityMismatch(_))
    ));

    // Verify live vault is 100% untouched after all 5 hostile restore rejections!
    assert_eq!(
        vault
            .search(&SearchQuery::simple("AFTER_BACKUP_MUTATION_SENTINEL"))
            .unwrap()
            .total_conversations,
        1
    );

    // 5. Simulated mid-swap failure rolls back cleanly without corrupting live vault!
    let pre_dir = tmp.path().join("pre-restore-backups");
    fs::create_dir_all(&pre_dir).unwrap();
    let mut fail_opts = RestoreOptions {
        pre_restore_backup_dir: Some(pre_dir.clone()),
        ..RestoreOptions::default()
    };
    fail_opts.fail_swap_for_test = true;
    let swap_err = vault
        .restore_from_backup(&backup_zip, &fail_opts)
        .expect_err("simulated swap failure must return Err");
    assert!(
        matches!(swap_err, CoreError::Io { .. }),
        "expected simulated CoreError::Io, got {swap_err:?}"
    );
    // Live vault still open, intact, and searchable after automatic rollback!
    assert_eq!(
        vault
            .search(&SearchQuery::simple("AFTER_BACKUP_MUTATION_SENTINEL"))
            .unwrap()
            .total_conversations,
        1
    );

    // 6. Real verified restore with default preserve_current_deletion_markers = true
    let restore_rep = vault
        .restore_from_backup(
            &backup_zip,
            &RestoreOptions {
                preserve_current_deletion_markers: true,
                pre_restore_backup_dir: Some(pre_dir.clone()),
                expected_backup_sha256: Some(preview.backup_sha256.clone()),
                ..RestoreOptions::default()
            },
        )
        .unwrap();
    assert_eq!(restore_rep.restored_vault_id, orig_vault_id);
    assert_eq!(restore_rep.counts.conversations, 2);
    assert_eq!(restore_rep.counts.favorites, 1);
    assert_eq!(restore_rep.preserved_deletion_markers, 1);
    assert!(restore_rep.identity_key_available);
    assert!(Path::new(&restore_rep.pre_restore_backup_path).is_file());
    // Automatic pre-restore backup is itself a valid backup containing the pre-restore mutation!
    let pre_preview = vault
        .preview_restore_backup(&restore_rep.pre_restore_backup_path)
        .unwrap();
    assert_eq!(pre_preview.manifest.counts.scopes, 2);
    // Restored vault no longer has the post-backup manual note, and restores favorite & FTS search!
    assert_eq!(
        vault
            .search(&SearchQuery::simple("AFTER_BACKUP_MUTATION_SENTINEL"))
            .unwrap()
            .total_conversations,
        0
    );
    assert_eq!(
        vault
            .search(&SearchQuery::simple("合并单元格"))
            .unwrap()
            .total_conversations,
        1
    );

    // 7. Backup with emptied/broken FTS5 postings -> staging rebuilds FTS5 cleanly before swap!
    let broken_fts_db_path = tmp.path().join("broken_fts.db");
    fs::write(&broken_fts_db_path, &base_db).unwrap();
    {
        let c = Connection::open(&broken_fts_db_path).unwrap();
        c.execute(
            "INSERT INTO search_fts(search_fts) VALUES('delete-all')",
            [],
        )
        .unwrap();
    }
    let broken_fts_bytes = fs::read(&broken_fts_db_path).unwrap();
    let mut broken_fts_manifest = base_manifest.clone();
    broken_fts_manifest["db_size_bytes"] = serde_json::json!(broken_fts_bytes.len());
    broken_fts_manifest["db_sha256"] = serde_json::json!(sha256_hex_file(&broken_fts_db_path));
    let broken_fts_zip = tmp.path().join("broken_fts_backup.zip");
    write_backup_zip(
        &broken_fts_zip,
        &serde_json::to_vec(&broken_fts_manifest).unwrap(),
        &broken_fts_bytes,
    );
    let broken_preview = vault.preview_restore_backup(&broken_fts_zip).unwrap();
    assert!(broken_preview.fts_rebuild_will_run);
    let broken_restore = vault
        .restore_from_backup(
            &broken_fts_zip,
            &RestoreOptions {
                preserve_current_deletion_markers: false,
                pre_restore_backup_dir: Some(pre_dir.clone()),
                expected_backup_sha256: Some(broken_preview.backup_sha256),
                ..RestoreOptions::default()
            },
        )
        .unwrap();
    assert!(broken_restore.fts_rebuilt);
    assert_eq!(broken_restore.counts.deletion_markers, 0);
    assert_eq!(
        vault
            .search(&SearchQuery::simple("合并单元格"))
            .unwrap()
            .total_conversations,
        1
    );
    vault.close().unwrap();

    // 8. Cross-machine plaintext backup restored into a fresh second vault (isolated key dir,
    //    no matching external key): restores cleanly for read/search/export without fabricating a key!
    let other_machine = TempDir::new().unwrap();
    let other_vault_dir = other_machine.path().join("vault_b");
    let mut vault_b = Vault::open(&other_vault_dir).unwrap();
    assert_ne!(vault_b.vault_id(), orig_vault_id);
    let cross_preview = vault_b.preview_restore_backup(&backup_zip).unwrap();
    assert!(!cross_preview.same_vault_id);
    assert!(cross_preview.identity_key_warning);

    let cross_rep = vault_b
        .restore_from_backup(
            &backup_zip,
            &RestoreOptions {
                preserve_current_deletion_markers: true,
                pre_restore_backup_dir: Some(pre_dir),
                expected_backup_sha256: Some(cross_preview.backup_sha256),
                ..RestoreOptions::default()
            },
        )
        .unwrap();
    assert_eq!(cross_rep.restored_vault_id, orig_vault_id);
    assert!(!cross_rep.identity_key_available);
    assert!(!vault_b.identity_key_available());
    assert_eq!(
        vault_b
            .search(&SearchQuery::simple("合并单元格"))
            .unwrap()
            .total_conversations,
        1
    );
}

// ============================================================================
// Batch 4 Audit Fix Regressions (B4-01 through B4-05)
// ============================================================================

#[test]
fn b4_01_restore_wal_busy_checkpoint_fail_crash_between_renames_and_swap_rollback() {
    use rusqlite::OpenFlags;

    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    let pre_dir = tmp.path().join("pre_backups");
    fs::create_dir_all(&pre_dir).unwrap();

    // 1. Exact `audit_wal` probe: empty vault -> backup -> close -> reopen -> external RO reader
    //    holds read tx -> write committed manual record + favorite -> restore fails safely without
    //    losing committed data or corrupting live Vault!
    let mut vault = Vault::open(&vault_dir).unwrap();
    let orig_vault_id = vault.vault_id().to_string();
    let empty_backup = tmp.path().join("empty_backup.zip");
    vault.create_backup(&empty_backup).unwrap();
    vault.close().unwrap();

    let mut vault = Vault::open(&vault_dir).unwrap();
    let reader = Connection::open_with_flags(
        vault_dir.join("archive.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    reader.execute_batch("BEGIN;").unwrap();
    let reader_cnt: i64 = reader
        .query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(reader_cnt, 0);

    let scope = vault
        .create_account_scope("manual", "WAL并发测试", None)
        .unwrap();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Fragment,
                title: Some("重要已提交记录".into()),
                text: "B4_01_COMMITTED_WAL_SENTINEL 不可丢失".into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    let conv_id = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations[0]
        .conv_id
        .clone();
    vault.set_conversation_favorite(&conv_id, true).unwrap();

    // Attempt restore while external reader pins WAL -> MUST fail BEFORE closing conn or deleting WAL!
    let busy_err = vault
        .restore_from_backup(
            &empty_backup,
            &RestoreOptions {
                pre_restore_backup_dir: Some(pre_dir.clone()),
                fail_swap_for_test: true,
                ..RestoreOptions::default()
            },
        )
        .expect_err("busy WAL must abort restore cleanly before swap");
    assert!(
        matches!(
            busy_err,
            CoreError::Database {
                context: "wal_checkpoint_busy_before_restore",
                ..
            }
        ),
        "expected wal_checkpoint_busy_before_restore, got {busy_err:?}"
    );

    // Release reader and verify LIVE vault instance is still 100% healthy (NO placeholder DB error!).
    reader.execute_batch("COMMIT;").unwrap();
    drop(reader);
    assert_eq!(vault.vault_id(), orig_vault_id);
    let live_list = vault.list_conversations(&Default::default()).unwrap();
    assert_eq!(live_list.total_count, 1);
    assert!(live_list.conversations[0].favorite);
    assert_eq!(
        vault
            .search(&SearchQuery::simple("B4_01_COMMITTED_WAL_SENTINEL"))
            .unwrap()
            .total_conversations,
        1
    );

    // Drop & reopen vault directory -> committed record MUST be 100% preserved!
    drop(vault);
    let mut vault = Vault::open(&vault_dir).unwrap();
    assert_eq!(vault.vault_id(), orig_vault_id);
    let reopened_list = vault.list_conversations(&Default::default()).unwrap();
    assert_eq!(reopened_list.total_count, 1);
    assert!(reopened_list.conversations[0].favorite);
    assert_eq!(
        vault
            .search(&SearchQuery::simple("B4_01_COMMITTED_WAL_SENTINEL"))
            .unwrap()
            .total_conversations,
        1
    );

    // 2. Simulated checkpoint failure (`fail_checkpoint_for_test`) preserves live & reopened DB
    let ckpt_err = vault
        .restore_from_backup(
            &empty_backup,
            &RestoreOptions {
                pre_restore_backup_dir: Some(pre_dir.clone()),
                fail_checkpoint_for_test: true,
                ..RestoreOptions::default()
            },
        )
        .expect_err("checkpoint failure must abort before swap");
    assert!(matches!(
        ckpt_err,
        CoreError::Database {
            context: "simulated_wal_checkpoint_failure",
            ..
        }
    ));
    assert_eq!(
        vault
            .list_conversations(&Default::default())
            .unwrap()
            .total_count,
        1
    );

    // 3. Simulated post-swap failure (`fail_swap_for_test`) rolls back in-place & after reopen
    let swap_err = vault
        .restore_from_backup(
            &empty_backup,
            &RestoreOptions {
                pre_restore_backup_dir: Some(pre_dir.clone()),
                fail_swap_for_test: true,
                ..RestoreOptions::default()
            },
        )
        .expect_err("post-swap failure must roll back");
    assert!(matches!(
        swap_err,
        CoreError::Io {
            context: "simulated_restore_swap_failure",
            ..
        }
    ));
    assert_eq!(vault.vault_id(), orig_vault_id);
    assert_eq!(
        vault
            .list_conversations(&Default::default())
            .unwrap()
            .total_count,
        1
    );
    assert!(
        vault
            .list_conversations(&Default::default())
            .unwrap()
            .conversations[0]
            .favorite
    );
    assert_eq!(
        vault
            .search(&SearchQuery::simple("B4_01_COMMITTED_WAL_SENTINEL"))
            .unwrap()
            .total_conversations,
        1
    );

    // 4. Simulated crash right BETWEEN Rename 1 and Rename 2 (`archive.sqlite3` missing,
    //    `rollback-prev` + `restore-tmp` on disk) -> next `Vault::open` recovers cleanly!
    let crash_err = vault
        .restore_from_backup(
            &empty_backup,
            &RestoreOptions {
                pre_restore_backup_dir: Some(pre_dir.clone()),
                crash_between_renames_for_test: true,
                ..RestoreOptions::default()
            },
        )
        .expect_err("simulated crash between renames");
    assert!(matches!(
        crash_err,
        CoreError::Io {
            context: "simulated_crash_between_renames",
            ..
        }
    ));
    assert!(!vault_dir.join("archive.sqlite3").exists());
    assert!(vault_dir.join("archive.sqlite3.rollback-prev").exists());
    assert!(vault_dir.join("archive.sqlite3.restore-tmp").exists());
    drop(vault);

    // Startup recovery restores archive.sqlite3 atomically and cleans up leftover temp files!
    let mut recovered = Vault::open(&vault_dir).unwrap();
    assert_eq!(recovered.vault_id(), orig_vault_id);
    assert!(vault_dir.join("archive.sqlite3").exists());
    assert!(!vault_dir.join("archive.sqlite3.rollback-prev").exists());
    assert!(!vault_dir.join("archive.sqlite3.restore-tmp").exists());
    let rec_list = recovered.list_conversations(&Default::default()).unwrap();
    assert_eq!(rec_list.total_count, 1);
    assert!(rec_list.conversations[0].favorite);
    assert_eq!(
        recovered
            .search(&SearchQuery::simple("B4_01_COMMITTED_WAL_SENTINEL"))
            .unwrap()
            .total_conversations,
        1
    );

    // 5. After reader released & recovery verified, normal retry restore succeeds cleanly!
    let ok_restore = recovered
        .restore_from_backup(
            &empty_backup,
            &RestoreOptions {
                pre_restore_backup_dir: Some(pre_dir),
                ..RestoreOptions::default()
            },
        )
        .unwrap();
    assert_eq!(ok_restore.counts.conversations, 0);
    recovered.close().unwrap();

    // 6. B1-04 preservation: bogus non-ChatQuarry `rollback-prev` in unrelated dir is rejected
    //    read-only WITHOUT creating `vault.lock`!
    let unrelated = tmp.path().join("unrelated_rollback");
    fs::create_dir_all(&unrelated).unwrap();
    fs::write(unrelated.join("archive.sqlite3.rollback-prev"), b"not a db").unwrap();
    let unrel_err = Vault::open(&unrelated)
        .err()
        .expect("bogus rollback-prev dir must be rejected");
    assert!(matches!(unrel_err, CoreError::UnrecognizedVaultDirectory));
    assert!(!unrelated.join("vault.lock").exists());
}

#[test]
fn b4_02_reject_export_and_backup_into_vault_dir_and_aliases() {
    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    let mut vault = Vault::open(&vault_dir).unwrap();
    let scope = vault
        .create_account_scope("manual", "目录隔离测试", None)
        .unwrap();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Fragment,
                title: Some("隔离验证".into()),
                text: "绝不能把导出或备份写入库目录".into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    let conv_id = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations[0]
        .conv_id
        .clone();

    let entries_before: Vec<String> = {
        let mut v: Vec<String> = fs::read_dir(&vault_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };

    // 1. Export into vault_dir and equivalent alias (`vault/.`) -> rejected!
    for bad_dir in [vault_dir.clone(), vault_dir.join(".")] {
        let err = vault
            .export_conversation_markdown(&ExportMarkdownRequest {
                conv_id: conv_id.clone(),
                format: ExportFormat::Markdown,
                output_dir: bad_dir.display().to_string(),
                include_reasoning: false,
                branch_leaf_msg_id: None,
            })
            .expect_err("export into vault_dir must be rejected");
        assert!(matches!(err, CoreError::InvalidInput(_)));
    }

    // 2. Backup into vault_dir, explicit `.zip` inside vault_dir, and `vault/./b.zip` -> rejected!
    for bad_dest in [
        vault_dir.clone(),
        vault_dir.join("."),
        vault_dir.join("explicit.zip"),
        vault_dir.join(".").join("alias.zip"),
    ] {
        let err = vault
            .create_backup(&bad_dest)
            .expect_err("backup into vault_dir must be rejected");
        assert!(matches!(err, CoreError::InvalidInput(_)));
    }

    // 3. Custom pre_restore_backup_dir pointing to vault_dir -> rejected before swap!
    let ext_backup = tmp.path().join("valid-external-backup.zip");
    vault.create_backup(&ext_backup).unwrap();
    let pre_err = vault
        .restore_from_backup(
            &ext_backup,
            &RestoreOptions {
                pre_restore_backup_dir: Some(vault_dir.clone()),
                ..RestoreOptions::default()
            },
        )
        .expect_err("pre_restore_backup_dir inside vault_dir must be rejected");
    assert!(matches!(pre_err, CoreError::InvalidInput(_)));

    // 4. Verify zero unexpected files were created in vault_dir and vault cleanly reopens!
    let entries_after: Vec<String> = {
        let mut v: Vec<String> = fs::read_dir(&vault_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    assert_eq!(entries_before, entries_after);

    vault.close().unwrap();
    let reopened = Vault::open(&vault_dir).expect("vault MUST still reopen cleanly");
    assert_eq!(
        reopened
            .list_conversations(&Default::default())
            .unwrap()
            .total_count,
        1
    );

    // 5. Normal external output directory still supports repeated non-overwriting exports!
    let ext_out = tmp.path().join("external_exports");
    fs::create_dir_all(&ext_out).unwrap();
    let e1 = reopened
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id: conv_id.clone(),
            format: ExportFormat::Markdown,
            output_dir: ext_out.display().to_string(),
            include_reasoning: false,
            branch_leaf_msg_id: None,
        })
        .unwrap();
    let e2 = reopened
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id,
            format: ExportFormat::Markdown,
            output_dir: ext_out.display().to_string(),
            include_reasoning: false,
            branch_leaf_msg_id: None,
        })
        .unwrap();
    assert_ne!(e1.file_name, e2.file_name);
    assert!(Path::new(&e1.output_path).is_file());
    assert!(Path::new(&e2.output_path).is_file());
}

#[test]
fn b4_03_restore_older_backup_preserves_post_backup_scope_markers_and_handles_conflict_and_abandon()
{
    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    let pre_dir = tmp.path().join("pre_backups");
    fs::create_dir_all(&pre_dir).unwrap();
    let cgpt_file = fixtures_root().join("chatgpt/export_v1.json");

    // 1. Exact `audit_marker` probe: backup empty vault BEFORE creating ChatGPT scope,
    //    then create scope, import export_v1.json, delete 1 conversation with block_reimport=true,
    //    and restore the older backup with default RestoreOptions::default()!
    let mut vault = Vault::open(&vault_dir).unwrap();
    let old_empty_backup = tmp.path().join("old_empty_backup.zip");
    vault.create_backup(&old_empty_backup).unwrap();

    let scope = vault
        .create_account_scope("chatgpt", "后建ChatGPT空间", None)
        .unwrap();
    let backup_with_scope = tmp.path().join("backup_with_scope.zip");
    vault.create_backup(&backup_with_scope).unwrap();

    vault
        .ingest_file(&cgpt_file, &FileImportOptions::for_scope(&scope.id))
        .unwrap();
    let convs = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations;
    assert_eq!(convs.len(), 2);
    let deleted_title = convs[0].title.clone();
    let deleted_id = convs[0].conv_id.clone();
    vault
        .delete_conversation(&DeleteConversationRequest {
            conv_id: deleted_id,
            block_reimport: true,
        })
        .unwrap();

    // Preview confirms 1 post-backup scope will be carried over cleanly with 0 conflicts
    let prev_old = vault.preview_restore_backup(&old_empty_backup).unwrap();
    assert_eq!(prev_old.current_deletion_markers_count, 1);
    assert_eq!(prev_old.preserved_scopes_to_carry_over, 1);
    assert_eq!(prev_old.unpreservable_deletion_markers_count, 0);

    // Restore old backup with default preserve_current_deletion_markers=true -> 1 marker preserved!
    let rep_old = vault
        .restore_from_backup(
            &old_empty_backup,
            &RestoreOptions {
                pre_restore_backup_dir: Some(pre_dir.clone()),
                ..RestoreOptions::default()
            },
        )
        .unwrap();
    assert_eq!(rep_old.preserved_deletion_markers, 1);
    assert_eq!(rep_old.counts.deletion_markers, 1);
    assert_eq!(rep_old.counts.scopes, 1);

    // Close & reopen, then re-import export_v1.json into the preserved scope -> deleted conv MUST NOT resurrect!
    vault.close().unwrap();
    let mut vault = Vault::open(&vault_dir).unwrap();
    let reimp_after_old = vault
        .ingest_file(&cgpt_file, &FileImportOptions::for_scope(&scope.id))
        .unwrap();
    assert_eq!(reimp_after_old.inserted_conversations, 1);
    assert_eq!(reimp_after_old.skipped_conversations, 1);
    assert!(reimp_after_old
        .warning_codes
        .iter()
        .any(|w| w == "skipped_deleted_conversation"));
    let titles_after_old: Vec<String> = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations
        .into_iter()
        .map(|c| c.title)
        .collect();
    assert!(!titles_after_old.contains(&deleted_title));

    // 2. Restore backup where the scope ALREADY existed -> preserves marker without duplicating scope!
    let prev_existing = vault.preview_restore_backup(&backup_with_scope).unwrap();
    assert_eq!(prev_existing.current_deletion_markers_count, 1);
    assert_eq!(prev_existing.preserved_scopes_to_carry_over, 0);
    assert_eq!(prev_existing.unpreservable_deletion_markers_count, 0);
    let rep_existing = vault
        .restore_from_backup(
            &backup_with_scope,
            &RestoreOptions {
                pre_restore_backup_dir: Some(pre_dir.clone()),
                ..RestoreOptions::default()
            },
        )
        .unwrap();
    assert_eq!(rep_existing.preserved_deletion_markers, 1);
    assert_eq!(rep_existing.counts.scopes, 1);
    assert_eq!(rep_existing.counts.deletion_markers, 1);

    vault.close().unwrap();
    let mut vault = Vault::open(&vault_dir).unwrap();
    let reimp_existing = vault
        .ingest_file(&cgpt_file, &FileImportOptions::for_scope(&scope.id))
        .unwrap();
    assert_eq!(reimp_existing.inserted_conversations, 1);
    assert_eq!(reimp_existing.skipped_conversations, 1);

    // 3. Explicit abandonment (`preserve_current_deletion_markers: false`) drops markers & allows re-import!
    let rep_abandon = vault
        .restore_from_backup(
            &backup_with_scope,
            &RestoreOptions {
                preserve_current_deletion_markers: false,
                pre_restore_backup_dir: Some(pre_dir.clone()),
                ..RestoreOptions::default()
            },
        )
        .unwrap();
    assert_eq!(rep_abandon.preserved_deletion_markers, 0);
    assert_eq!(rep_abandon.counts.deletion_markers, 0);
    let reimp_allowed = vault
        .ingest_file(&cgpt_file, &FileImportOptions::for_scope(&scope.id))
        .unwrap();
    assert_eq!(reimp_allowed.inserted_conversations, 2);

    // 4. Scope tag conflict (different scope IDs owning the same `(platform, account_tag)`):
    //    preview reports unpreservable_deletion_markers_count == 1, default preserve refuses!
    let tag_bytes = b"CQK101234567890123456789012345678901";
    let conflict_scope_old = vault
        .create_account_scope("claude", "冲突旧空间", Some(tag_bytes))
        .unwrap();
    let conflict_backup = tmp.path().join("conflict_backup.zip");
    vault.create_backup(&conflict_backup).unwrap();

    // Replace old scope in live DB with a NEW scope ID owning the same tag + a deletion marker
    vault.close().unwrap();
    {
        let raw = Connection::open(vault_dir.join("archive.sqlite3")).unwrap();
        raw.execute(
            "DELETE FROM account_scopes WHERE id = ?1",
            rusqlite::params![&conflict_scope_old.id],
        )
        .unwrap();
    }
    let mut vault = Vault::open(&vault_dir).unwrap();
    let conflict_scope_new = vault
        .create_account_scope("claude", "冲突新空间", Some(tag_bytes))
        .unwrap();
    vault
        .ingest_file(
            fixtures_root().join("claude/export_v1.json"),
            &FileImportOptions::for_scope(&conflict_scope_new.id),
        )
        .unwrap();
    let claude_conv_id = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations
        .into_iter()
        .find(|c| c.scope_id == conflict_scope_new.id)
        .unwrap()
        .conv_id;
    vault
        .delete_conversation(&DeleteConversationRequest {
            conv_id: claude_conv_id,
            block_reimport: true,
        })
        .unwrap();

    let prev_conflict = vault.preview_restore_backup(&conflict_backup).unwrap();
    assert_eq!(prev_conflict.unpreservable_deletion_markers_count, 1);

    let err_conflict = vault
        .restore_from_backup(
            &conflict_backup,
            &RestoreOptions {
                preserve_current_deletion_markers: true,
                pre_restore_backup_dir: Some(pre_dir.clone()),
                ..RestoreOptions::default()
            },
        )
        .expect_err("conflicting unpreservable markers must refuse default preserve mode");
    assert!(matches!(err_conflict, CoreError::AccountScopeConflict));

    // Explicit abandon succeeds cleanly!
    let ok_abandon_conflict = vault
        .restore_from_backup(
            &conflict_backup,
            &RestoreOptions {
                preserve_current_deletion_markers: false,
                pre_restore_backup_dir: Some(pre_dir),
                ..RestoreOptions::default()
            },
        )
        .unwrap();
    assert_eq!(ok_abandon_conflict.preserved_deletion_markers, 0);
}

#[test]
fn b4_04_export_unknown_active_path_requires_branch_selection_and_preserves_active_state() {
    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    let out_dir = tmp.path().join("exports");
    fs::create_dir_all(&out_dir).unwrap();

    let mut vault = Vault::open(&vault_dir).unwrap();
    let cgpt_scope = vault
        .create_account_scope("chatgpt", "分支导出测试", None)
        .unwrap();

    // 1. Exact `audit_branch` probe: first conversation of chatgpt/export_v1.json with `current_node` removed!
    let mut raw_val: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(fixtures_root().join("chatgpt/export_v1.json")).unwrap(),
    )
    .unwrap();
    let mut conv0 = raw_val.as_array_mut().unwrap().remove(0);
    conv0.as_object_mut().unwrap().remove("current_node");
    let no_active_path = tmp.path().join("chatgpt_no_active.json");
    fs::write(
        &no_active_path,
        serde_json::to_vec(&serde_json::Value::Array(vec![conv0])).unwrap(),
    )
    .unwrap();

    vault
        .ingest_file(
            &no_active_path,
            &FileImportOptions::for_scope(&cgpt_scope.id),
        )
        .unwrap();
    let branched_conv_id = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations[0]
        .conv_id
        .clone();

    let opts = vault.list_export_branch_options(&branched_conv_id).unwrap();
    assert!(opts.active_node.is_none());
    assert!(opts.requires_branch_selection);
    assert_eq!(opts.candidates.len(), 2);

    // Unselected export MUST fail with BranchSelectionRequired and write ZERO files!
    let err = vault
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id: branched_conv_id.clone(),
            format: ExportFormat::Markdown,
            output_dir: out_dir.display().to_string(),
            include_reasoning: false,
            branch_leaf_msg_id: None,
        })
        .expect_err("ambiguous unknown active path must require branch selection");
    assert!(matches!(
        err,
        CoreError::BranchSelectionRequired { candidate_count: 2 }
    ));
    assert_eq!(fs::read_dir(&out_dir).unwrap().count(), 0);

    // Find leaf for v1 ("初版回答") and leaf for v2 ("继续" after "重新生成版本")
    let leaf_v1 = opts
        .candidates
        .iter()
        .find(|c| c.preview_text.contains("初版回答"))
        .expect("v1 branch leaf");
    let leaf_v2 = opts
        .candidates
        .iter()
        .find(|c| c.leaf_msg_id != leaf_v1.leaf_msg_id)
        .expect("v2 branch leaf");

    // Export Branch 1 only: strict root-to-leaf order, zero v2 content, accurate omitted count!
    let exp_v1 = vault
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id: branched_conv_id.clone(),
            format: ExportFormat::Markdown,
            output_dir: out_dir.display().to_string(),
            include_reasoning: false,
            branch_leaf_msg_id: Some(leaf_v1.leaf_msg_id.clone()),
        })
        .unwrap();
    let md_v1 = fs::read_to_string(&exp_v1.output_path).unwrap();
    assert!(md_v1.contains("初版回答"));
    assert!(!md_v1.contains("重新生成版本"));
    let pos_user = md_v1.find("## 1. User").expect("user turn 1");
    let pos_asst = md_v1.find("## 2. Assistant").expect("assistant turn 2");
    assert!(
        pos_user < pos_asst,
        "must be strict parent-before-child order"
    );
    assert!(exp_v1.omissions.iter().any(|o| o == "active_path_unknown"));
    assert!(exp_v1
        .omissions
        .iter()
        .any(|o| o == "other_branches_omitted:3"));

    // Export Branch 2 only: strict root-to-leaf order, zero v1 content, accurate omitted count!
    let exp_v2 = vault
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id: branched_conv_id.clone(),
            format: ExportFormat::Markdown,
            output_dir: out_dir.display().to_string(),
            include_reasoning: false,
            branch_leaf_msg_id: Some(leaf_v2.leaf_msg_id.clone()),
        })
        .unwrap();
    let md_v2 = fs::read_to_string(&exp_v2.output_path).unwrap();
    assert!(md_v2.contains("重新生成版本"));
    assert!(!md_v2.contains("初版回答"));
    assert!(exp_v2.omissions.iter().any(|o| o == "active_path_unknown"));
    assert!(exp_v2
        .omissions
        .iter()
        .any(|o| o == "other_branches_omitted:1"));

    // 2. Foreign message ID from another conversation is rejected with OwnershipViolation!
    let manual_scope = vault
        .create_account_scope("manual", "线性片段测试", None)
        .unwrap();
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: manual_scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Qa,
                title: Some("普通线性问答".into()),
                text: "用户问题".into(),
                answer_text: Some("AI 回答".into()),
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    let linear_conv_id = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations
        .into_iter()
        .find(|c| c.scope_id == manual_scope.id)
        .unwrap()
        .conv_id;
    let linear_opts = vault.list_export_branch_options(&linear_conv_id).unwrap();
    assert!(!linear_opts.requires_branch_selection);
    assert_eq!(linear_opts.candidates.len(), 1);

    let foreign_err = vault
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id: branched_conv_id.clone(),
            format: ExportFormat::Markdown,
            output_dir: out_dir.display().to_string(),
            include_reasoning: false,
            branch_leaf_msg_id: Some(linear_opts.candidates[0].leaf_msg_id.clone()),
        })
        .expect_err("foreign leaf message ID must be rejected");
    assert!(matches!(foreign_err, CoreError::OwnershipViolation(_)));

    // 3. Linear manual Q&A without active_node exports cleanly without requiring branch selection!
    let exp_linear = vault
        .export_conversation_markdown(&ExportMarkdownRequest {
            conv_id: linear_conv_id,
            format: ExportFormat::Markdown,
            output_dir: out_dir.display().to_string(),
            include_reasoning: false,
            branch_leaf_msg_id: None,
        })
        .unwrap();
    assert_eq!(exp_linear.message_count, 2);

    // 4. Verify original `active_node` and `messages.active` in DB were NOT mutated by exports!
    vault.close().unwrap();
    let check = Connection::open(vault_dir.join("archive.sqlite3")).unwrap();
    let active_node_after: Option<String> = check
        .query_row(
            "SELECT active_node FROM conversations WHERE id = ?1",
            rusqlite::params![&branched_conv_id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(active_node_after.is_none());
    let non_null_active: i64 = check
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE conv = ?1 AND active IS NOT NULL",
            rusqlite::params![&branched_conv_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(non_null_active, 0);
}

#[test]
fn b4_05_export_neutralizes_all_remote_images_in_title_body_refs_metadata_while_keeping_code() {
    use cq_core::domain::RenderElement;
    use cq_core::search::parse_safe_markdown;

    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    let out_dir = tmp.path().join("exports");
    fs::create_dir_all(&out_dir).unwrap();

    let mut vault = Vault::open(&vault_dir).unwrap();
    let cgpt_scope = vault
        .create_account_scope("chatgpt", "图片清理全矩阵", None)
        .unwrap();

    // Combine exact `audit_export` probe (title inline image, body reference-style image + ref def)
    // PLUS collapsed ref, shortcut ref, nested link-image, raw <img>, attachment metadata, model metadata,
    // inline code example, fenced code block, and normal Chinese prose!
    let body_text = concat!(
        "普通中文正文内容完整保留。\n\n",
        "行内图：![inline alt](https://example.invalid/i.png \"title\")\n",
        "引用图：![alt][pic]\n",
        "折叠引用：![collapsed][]\n",
        "快捷引用：![shortcut]\n",
        "嵌套链接图：[![nested alt](https://example.invalid/n.png)](https://example.org/ok)\n",
        "原始HTML：<img src=\"https://example.invalid/h.png\" alt=\"raw\">\n",
        "行内代码示例：`![code_inline](https://example.invalid/keep_inline.png)`\n\n",
        "```markdown\n",
        "![code_fence](https://example.invalid/keep_fence.png)\n",
        "```\n\n",
        "[pic]: https://example.invalid/r.png\n",
        "[collapsed]: https://example.invalid/c.png\n",
        "[shortcut]: https://example.invalid/s.png\n"
    );

    let fixture = serde_json::json!([
        {
            "id": "conv-b4-05-img",
            "title": "![cover](https://example.invalid/t.png) 标题文本",
            "create_time": 1730300000.0,
            "update_time": 1730300100.0,
            "current_node": "m-asst",
            "mapping": {
                "root": {"id": "root", "parent": null, "children": ["m-asst"], "message": null},
                "m-asst": {
                    "id": "m-asst",
                    "parent": "root",
                    "children": [],
                    "message": {
                        "id": "m-asst",
                        "author": {"role": "assistant"},
                        "create_time": 1730300050.0,
                        "metadata": {
                            "model_slug": "gpt-4 ![m](https://example.invalid/m.png)",
                            "attachments": [
                                {"name": "![att](https://example.invalid/a.png).xlsx", "mime_type": "application/octet-stream"}
                            ]
                        },
                        "content": {"content_type": "text", "parts": [body_text]}
                    }
                }
            }
        }
    ]);
    let fix_path = tmp.path().join("b4_05.json");
    fs::write(&fix_path, serde_json::to_vec(&fixture).unwrap()).unwrap();
    vault
        .ingest_file(&fix_path, &FileImportOptions::for_scope(&cgpt_scope.id))
        .unwrap();
    let conv_id = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations[0]
        .conv_id
        .clone();

    for fmt in [ExportFormat::Markdown, ExportFormat::ObsidianMarkdown] {
        let rep = vault
            .export_conversation_markdown(&ExportMarkdownRequest {
                conv_id: conv_id.clone(),
                format: fmt,
                output_dir: out_dir.display().to_string(),
                include_reasoning: false,
                branch_leaf_msg_id: None,
            })
            .unwrap();
        let md = fs::read_to_string(&rep.output_path).unwrap();

        // Strip YAML frontmatter (if Obsidian) before checking rendered Markdown body.
        let body_part = if fmt == ExportFormat::ObsidianMarkdown {
            let after_open = md.strip_prefix("---\n").expect("obsidian frontmatter");
            let end_idx = after_open.find("\n---\n").expect("closing frontmatter");
            &after_open[end_idx + 5..]
        } else {
            md.as_str()
        };

        // 1. Safe Markdown AST parser MUST find ZERO RemoteImagePlaceholder nodes in the exported body!
        let parsed = parse_safe_markdown(0, body_part);
        assert!(
            !parsed
                .iter()
                .any(|el| matches!(el, RenderElement::RemoteImagePlaceholder { .. })),
            "exported {:?} still contains active Markdown image syntax!\n{body_part}",
            fmt
        );

        // 2. Outside fenced code blocks and inline code spans, assert ZERO unescaped `![`,
        //    ZERO raw `<img`, and ZERO dangling remote image reference definitions!
        let mut in_fence = false;
        for line in body_part.lines() {
            let t = line.trim();
            if t.starts_with("```") {
                in_fence = !in_fence;
                continue;
            }
            if in_fence {
                continue;
            }
            // Strip inline code spans before inspecting non-code prose/headings
            let mut non_code = String::new();
            let mut in_inline = false;
            for ch in line.chars() {
                if ch == '`' {
                    in_inline = !in_inline;
                    continue;
                }
                if !in_inline {
                    non_code.push(ch);
                }
            }
            // Check no unescaped `![` (i.e. `![` NOT immediately preceded by `\`)
            let bytes = non_code.as_bytes();
            for i in 0..bytes.len().saturating_sub(1) {
                if bytes[i] == b'!' && bytes[i + 1] == b'[' {
                    let escaped = i > 0 && bytes[i - 1] == b'\\';
                    assert!(escaped, "unescaped `![` found in {:?} line: {line}", fmt);
                }
            }
            assert!(
                !non_code.to_ascii_lowercase().contains("<img"),
                "raw <img found in {:?} line: {line}",
                fmt
            );
            assert!(
                !non_code.trim_start().starts_with("[pic]:"),
                "dangling image ref def [pic]: remained in {:?}",
                fmt
            );
            assert!(
                !non_code.trim_start().starts_with("[collapsed]:"),
                "dangling image ref def [collapsed]: remained in {:?}",
                fmt
            );
            assert!(
                !non_code.trim_start().starts_with("[shortcut]:"),
                "dangling image ref def [shortcut]: remained in {:?}",
                fmt
            );
        }

        // 3. Alt texts, normal prose, safe link, inline code example, and fenced code example MUST be preserved!
        assert!(body_part.contains("普通中文正文内容完整保留。"));
        assert!(body_part.contains("[远程图片占位: inline alt (example.invalid)]"));
        assert!(body_part.contains("[远程图片占位: alt (example.invalid)]"));
        assert!(body_part.contains("[远程图片占位: collapsed (example.invalid)]"));
        assert!(body_part.contains("[远程图片占位: shortcut (example.invalid)]"));
        assert!(body_part.contains("[远程图片占位: nested alt (example.invalid)]"));
        assert!(body_part.contains("(https://example.org/ok)"));
        assert!(body_part.contains("`![code_inline](https://example.invalid/keep_inline.png)`"));
        assert!(body_part.contains("![code_fence](https://example.invalid/keep_fence.png)"));
    }
}

#[test]
fn b4_05_r2_indentation_and_fence_boundary_remote_images() {
    use cq_core::domain::RenderElement;
    use cq_core::search::parse_safe_markdown;

    /// Strict CommonMark §4.5 fence-aware check asserting ZERO active remote images or
    /// unescaped `![` outside genuine 0–3 space fenced code blocks and inline code spans.
    fn assert_no_active_remote_images_commonmark(doc: &str, format: ExportFormat) {
        let body = if format == ExportFormat::ObsidianMarkdown {
            let after_open = doc.strip_prefix("---\n").expect("obsidian frontmatter");
            let end_idx = after_open.find("\n---\n").expect("closing frontmatter");
            &after_open[end_idx + 5..]
        } else {
            doc
        };

        // 1. Verify AST parser finds zero RemoteImagePlaceholder nodes
        let parsed = parse_safe_markdown(0, body);
        assert!(
            !parsed
                .iter()
                .any(|el| matches!(el, RenderElement::RemoteImagePlaceholder { .. })),
            "parse_safe_markdown found active remote image in {:?}:\n{body}",
            format
        );

        // 2. Strict CommonMark §4.5 line walker (ONLY 0–3 ASCII spaces open/close fences;
        //    backtick info strings cannot contain backticks; closing fence must match char & >= len
        //    with trailing spaces/tabs only).
        let mut in_fence: Option<(u8, usize)> = None;
        for line in body.lines() {
            let bytes = line.as_bytes();
            let lead = bytes.iter().take_while(|&&b| b == b' ').count();

            if let Some((fbyte, flen)) = in_fence {
                if lead <= 3 {
                    let rest = &line[lead..];
                    let run = rest.bytes().take_while(|&b| b == fbyte).count();
                    if run >= flen && rest[run..].bytes().all(|b| b == b' ' || b == b'\t') {
                        in_fence = None;
                    }
                }
                continue;
            }

            if lead <= 3 {
                let rest = &line[lead..];
                if let Some(&first) = rest.as_bytes().first() {
                    if first == b'`' || first == b'~' {
                        let run = rest.bytes().take_while(|&b| b == first).count();
                        if run >= 3 && !(first == b'`' && rest.as_bytes()[run..].contains(&b'`')) {
                            in_fence = Some((first, run));
                            continue;
                        }
                    }
                }
            }

            // Outside genuine fenced code blocks: strip inline code spans, then reject any
            // unescaped `![` or raw `<img`.
            let mut non_code = String::new();
            let mut i = 0usize;
            while i < bytes.len() {
                if bytes[i] == b'`' {
                    let tick_len = line[i..].bytes().take_while(|&b| b == b'`').count();
                    let delim = &line[i..i + tick_len];
                    if let Some(rel_end) = line[i + tick_len..].find(delim) {
                        i += tick_len + rel_end + tick_len;
                        continue;
                    }
                }
                let ch = line[i..].chars().next().unwrap();
                non_code.push(ch);
                i += ch.len_utf8();
            }

            let nc_bytes = non_code.as_bytes();
            for j in 0..nc_bytes.len().saturating_sub(1) {
                if nc_bytes[j] == b'!' && nc_bytes[j + 1] == b'[' {
                    let escaped = j > 0 && nc_bytes[j - 1] == b'\\';
                    assert!(
                        escaped,
                        "unescaped `![` outside real fence in {:?} on line: {line:?}\nfull:\n{body}",
                        format
                    );
                }
            }
            assert!(
                !non_code.to_ascii_lowercase().contains("<img"),
                "raw <img outside real fence in {:?} on line: {line:?}",
                format
            );
        }
    }

    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path().join("vault")).unwrap();
    let scope = vault
        .create_account_scope("manual", "B4-05缩进边界", None)
        .unwrap();

    // Case 1: Exact AUDIT_BATCH4_R2.md probe (4 ASCII spaces before ~~~ + Intro + blank lines)
    let audit_probe_body = "Intro\n\n    ~~~\n\n![cover](https://example.invalid/t.png)\n\n    ~~~";
    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Fragment,
                title: Some("test".into()),
                text: audit_probe_body.into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    let probe_conv_id = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations[0]
        .conv_id
        .clone();

    for fmt in [ExportFormat::Markdown, ExportFormat::ObsidianMarkdown] {
        let rendered = vault
            .render_conversation_markdown(&probe_conv_id, fmt, false, None)
            .unwrap();
        assert_no_active_remote_images_commonmark(&rendered.markdown, fmt);
        assert!(
            !rendered
                .markdown
                .contains("![cover](https://example.invalid/t.png)"),
            "raw remote image survived in {:?}:\n{}",
            fmt,
            rendered.markdown
        );
        assert!(rendered
            .markdown
            .contains("[远程图片占位: cover (example.invalid)]"));
        assert!(rendered.markdown.contains("Intro"));
        assert!(rendered.markdown.contains("    ~~~"));
    }

    // Case 2: Comprehensive fence & indentation matrix:
    // - 0–3 space true fences (preserve real code example verbatim, close properly so trailing image is neutralized)
    // - 4-space indented backtick & tilde lines (NOT fences -> trailing image neutralized)
    // - Leading TAB (`\t~~~` / `\t``` `) (NOT fences -> trailing image neutralized)
    // - Backtick in backtick info string (NOT a fence -> trailing image neutralized)
    // - Mismatched closing fences (3 ticks inside 4-tick fence, tilde inside backtick fence,
    //   4-space indented closing fence, trailing info on closing line)
    let matrix_body = concat!(
        "A. 3-space true fence:\n\n",
        "   ~~~markdown\n",
        "![real_code_3sp](https://example.invalid/keep_3sp.png)\n",
        "   ~~~~  \n\n",
        "After 3-space fence: ![after_3sp](https://example.invalid/after_3sp.png)\n\n",
        "B. 4-space indented backticks:\n\n",
        "    ```\n\n",
        "![after_4sp_tick](https://example.invalid/after_4sp_tick.png)\n\n",
        "    ```\n\n",
        "C. Tab-indented tilde:\n\n",
        "\t~~~\n\n",
        "![after_tab](https://example.invalid/after_tab.png)\n\n",
        "\t~~~\n\n",
        "D. Backtick inside backtick info string:\n\n",
        "```foo`bar\n",
        "![after_bad_info](https://example.invalid/after_bad_info.png)\n\n",
        "E. 4-backtick true fence with mismatched inner closers:\n\n",
        "  ````markdown\n",
        "```\n",
        "~~~\n",
        "    ````\n",
        "```` trailing_not_close\n",
        "![real_code_4tick](https://example.invalid/keep_4tick.png)\n",
        "  ````\n\n",
        "After 4-tick fence: ![after_4tick](https://example.invalid/after_4tick.png)\n"
    );

    vault
        .ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id,
                platform: "manual".into(),
                mode: ManualPasteMode::Fragment,
                title: Some("fence-matrix".into()),
                text: matrix_body.into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
    let matrix_conv_id = vault
        .list_conversations(&Default::default())
        .unwrap()
        .conversations
        .into_iter()
        .find(|c| c.conv_id != probe_conv_id)
        .unwrap()
        .conv_id;

    for fmt in [ExportFormat::Markdown, ExportFormat::ObsidianMarkdown] {
        let rendered = vault
            .render_conversation_markdown(&matrix_conv_id, fmt, false, None)
            .unwrap();
        assert_no_active_remote_images_commonmark(&rendered.markdown, fmt);

        // All 4 prose images MUST be neutralized to static placeholders!
        assert!(rendered
            .markdown
            .contains("[远程图片占位: after_3sp (example.invalid)]"));
        assert!(rendered
            .markdown
            .contains("[远程图片占位: after_4sp_tick (example.invalid)]"));
        assert!(rendered
            .markdown
            .contains("[远程图片占位: after_tab (example.invalid)]"));
        assert!(rendered
            .markdown
            .contains("[远程图片占位: after_bad_info (example.invalid)]"));
        assert!(rendered
            .markdown
            .contains("[远程图片占位: after_4tick (example.invalid)]"));

        // Both genuine fenced code examples MUST remain readable verbatim inside their fences!
        assert!(rendered
            .markdown
            .contains("![real_code_3sp](https://example.invalid/keep_3sp.png)"));
        assert!(rendered
            .markdown
            .contains("![real_code_4tick](https://example.invalid/keep_4tick.png)"));
    }
}

#[test]
fn b4_05_r3_list_and_container_fence_boundaries_independent_verification() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path().join("vault")).unwrap();
    let scope = vault
        .create_account_scope("manual", "B4-05容器边界", None)
        .unwrap();

    let ingest_fragment = |v: &mut Vault, title: &str, body: &str| -> String {
        v.ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Fragment,
                title: Some(title.into()),
                text: body.into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
        v.list_conversations(&Default::default())
            .unwrap()
            .conversations
            .into_iter()
            .find(|c| c.title == title)
            .expect("inserted fragment")
            .conv_id
    };

    // 1. Exact AUDIT_BATCH4_R3.md Probe A: list item with 2-space opening fence & 4-space closing fence
    //    (2 spaces relative to list item content column), followed by unindented remote image!
    let probe_a_body =
        "- item\n\n  ~~~\n  sample\n    ~~~\n\n![cover](https://example.invalid/t.png)";
    let conv_a = ingest_fragment(&mut vault, "test", probe_a_body);

    for fmt in [ExportFormat::Markdown, ExportFormat::ObsidianMarkdown] {
        let rendered = vault
            .render_conversation_markdown(&conv_a, fmt, false, None)
            .unwrap();
        let doc = &rendered.markdown;

        // Zero-assumption raw-file verification: remote image URL & syntax MUST NOT exist anywhere!
        assert!(
            !doc.contains("https://example.invalid/t.png"),
            "Probe A ({fmt:?}) leaked remote image URL:\n{doc}"
        );
        assert!(
            !doc.contains("![cover]"),
            "Probe A ({fmt:?}) leaked image syntax:\n{doc}"
        );
        assert!(
            doc.contains("[远程图片占位: cover (example.invalid)]"),
            "Probe A ({fmt:?}) missing static placeholder:\n{doc}"
        );
        // Genuine code sample inside list fence preserved verbatim
        assert!(
            doc.contains("  sample"),
            "Probe A ({fmt:?}) lost code sample:\n{doc}"
        );
        // Must NOT append a spurious closing fence after the image!
        let tilde_lines = doc.lines().filter(|l| l.trim() == "~~~").count();
        assert_eq!(
            tilde_lines, 2,
            "Probe A ({fmt:?}) must have exact 2 fence lines (no spurious trailing fence):\n{doc}"
        );
    }

    // 2. Exact AUDIT_BATCH4_R3.md Probe B: list item with unclosed fence, list ends & returns to prose!
    let probe_b_body = "- item\n\n  ~~~\n  sample\n\n![cover](https://example.invalid/t.png)";
    let conv_b = ingest_fragment(&mut vault, "test-unclosed-list", probe_b_body);

    for fmt in [ExportFormat::Markdown, ExportFormat::ObsidianMarkdown] {
        let rendered = vault
            .render_conversation_markdown(&conv_b, fmt, false, None)
            .unwrap();
        let doc = &rendered.markdown;

        assert!(
            !doc.contains("https://example.invalid/t.png"),
            "Probe B ({fmt:?}) leaked remote image URL:\n{doc}"
        );
        assert!(
            !doc.contains("![cover]"),
            "Probe B ({fmt:?}) leaked image syntax:\n{doc}"
        );
        assert!(
            doc.contains("[远程图片占位: cover (example.invalid)]"),
            "Probe B ({fmt:?}) missing static placeholder:\n{doc}"
        );
        assert!(
            doc.contains("  sample"),
            "Probe B ({fmt:?}) lost code sample:\n{doc}"
        );
        // Must NOT append a spurious closing fence after root prose!
        let tilde_lines = doc.lines().filter(|l| l.trim() == "~~~").count();
        assert_eq!(
            tilde_lines, 1,
            "Probe B ({fmt:?}) must NOT append spurious closing fence after list ended:\n{doc}"
        );
    }

    // 3. Comprehensive container nesting matrix:
    //    - lazy paragraph continuation before list fence + 4-space closing fence
    //    - ordered list `1. item` with 3-space opening fence + 6-space closing fence + preserved code
    //    - nested list `- outer` -> `  - inner` with 4-space opening + 6-space closing + preserved code
    //    - 6-space indented `~~~` inside 2-space list item (4 relative spaces = NOT a fence)
    //    - sibling list item terminating unclosed fence
    //    - blockquote with fenced code block + unquoted image after + reference image inside blockquote
    let container_matrix = concat!(
        "- lazy_item\n",
        "lazy continuation line\n",
        "  ~~~\n",
        "  lazy_sample\n",
        "    ~~~\n\n",
        "![lazy_after](https://example.invalid/lazy.png)\n\n",
        "1. ordered_item\n\n",
        "   ~~~\n",
        "   ![keep_ol_code](https://example.invalid/keep_ol.png)\n",
        "      ~~~\n\n",
        "![ol_after](https://example.invalid/ol.png)\n\n",
        "- outer\n",
        "  - inner\n",
        "    ~~~\n",
        "    ![keep_nested_code](https://example.invalid/keep_nested.png)\n",
        "      ~~~\n",
        "  ![nested_after](https://example.invalid/nested.png)\n\n",
        "- list_4sp\n\n",
        "      ~~~\n\n",
        "  ![list_4sp_img](https://example.invalid/list4.png)\n\n",
        "      ~~~\n\n",
        "- sib1\n\n",
        "  ~~~\n",
        "  sib1_code\n",
        "- ![sib2_img](https://example.invalid/sib.png)\n\n",
        "> ```markdown\n",
        "> ![keep_bq_code](https://example.invalid/keep_bq.png)\n",
        "> ```\n\n",
        "![bq_after](https://example.invalid/bq.png)\n\n",
        "> ![bq_ref][bqpic]\n",
        ">\n",
        "> [bqpic]: https://example.invalid/bqref.png\n"
    );
    let conv_m = ingest_fragment(&mut vault, "container-matrix", container_matrix);

    let forbidden_prose_urls = [
        "https://example.invalid/lazy.png",
        "https://example.invalid/ol.png",
        "https://example.invalid/nested.png",
        "https://example.invalid/list4.png",
        "https://example.invalid/sib.png",
        "https://example.invalid/bq.png",
        "https://example.invalid/bqref.png",
    ];
    let expected_placeholders = [
        "[远程图片占位: lazy_after (example.invalid)]",
        "[远程图片占位: ol_after (example.invalid)]",
        "[远程图片占位: nested_after (example.invalid)]",
        "[远程图片占位: list_4sp_img (example.invalid)]",
        "[远程图片占位: sib2_img (example.invalid)]",
        "[远程图片占位: bq_after (example.invalid)]",
        "[远程图片占位: bq_ref (example.invalid)]",
    ];
    let expected_code_examples = [
        "  lazy_sample",
        "   ![keep_ol_code](https://example.invalid/keep_ol.png)",
        "    ![keep_nested_code](https://example.invalid/keep_nested.png)",
        "  sib1_code",
        "> ![keep_bq_code](https://example.invalid/keep_bq.png)",
    ];

    for fmt in [ExportFormat::Markdown, ExportFormat::ObsidianMarkdown] {
        let rendered = vault
            .render_conversation_markdown(&conv_m, fmt, false, None)
            .unwrap();
        let doc = &rendered.markdown;

        // Parser-independent check on FULL raw file: ZERO prose remote image URLs remain anywhere!
        for url in forbidden_prose_urls {
            assert!(
                !doc.contains(url),
                "Container matrix ({fmt:?}) leaked forbidden prose URL {url}:\n{doc}"
            );
        }
        for ph in expected_placeholders {
            assert!(
                doc.contains(ph),
                "Container matrix ({fmt:?}) missing placeholder {ph}:\n{doc}"
            );
        }
        for code in expected_code_examples {
            assert!(
                doc.contains(code),
                "Container matrix ({fmt:?}) lost genuine code example {code}:\n{doc}"
            );
        }
        // Dangling fence note must NOT trigger because every list/blockquote fence closed cleanly!
        assert!(
            !rendered
                .sanitization_notes
                .iter()
                .any(|n| n == "unclosed_fence_closed"),
            "Container matrix ({fmt:?}) unexpectedly appended trailing fence: {:?}",
            rendered.sanitization_notes
        );
    }
}

/// Independent CommonMark image-node verifier used ONLY in tests (zero shared code with `export.rs`).
/// Strips optional Obsidian YAML frontmatter, parses CommonMark container/fence/indented-code/inline-code
/// regions independently, and returns every remote/active Markdown image URL or raw `<img ...>` node found
/// outside code blocks and inline code spans.
fn independent_extract_markdown_image_nodes(full_file: &str) -> Vec<String> {
    let mut raw_lines: Vec<&str> = full_file
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();

    // Strip optional leading YAML frontmatter (`---\n...\n---`) used in Obsidian Markdown exports.
    if raw_lines.first().copied() == Some("---") {
        if let Some(end_idx) = raw_lines[1..].iter().position(|&l| l == "---") {
            raw_lines = raw_lines[end_idx + 2..].to_vec();
        }
    }

    // Track CommonMark open containers: BlockQuote vs ListItem(content_indent, started_empty, saw_content).
    #[derive(Clone, Copy)]
    enum Ctx {
        Bq,
        Li {
            indent: usize,
            empty: bool,
            saw: bool,
        },
    }
    struct Fence {
        depth: usize,
        ch: u8,
        len: usize,
    }

    fn expand_tabs(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut col = 0usize;
        for ch in s.chars() {
            if ch == '\t' {
                let w = 4 - (col % 4);
                for _ in 0..w {
                    out.push(' ');
                }
                col += w;
            } else {
                out.push(ch);
                col += 1;
            }
        }
        out
    }

    fn leading_spaces(s: &str) -> usize {
        s.bytes().take_while(|&b| b == b' ').count()
    }

    fn is_hr(s: &str) -> bool {
        let mut ch: Option<u8> = None;
        let mut n = 0usize;
        for &b in s.as_bytes() {
            match b {
                b' ' => {}
                b'-' | b'*' | b'_' => {
                    if let Some(prev) = ch {
                        if prev != b {
                            return false;
                        }
                    } else {
                        ch = Some(b);
                    }
                    n += 1;
                }
                _ => return false,
            }
        }
        n >= 3
    }

    fn parse_list(s: &str, interrupts_para: bool) -> Option<(usize, bool, usize)> {
        let lead = leading_spaces(s);
        if lead > 3 {
            return None;
        }
        let rest = &s[lead..];
        if is_hr(rest) {
            return None;
        }
        let b = rest.as_bytes();
        let (mlen, non_one) = match *b.first()? {
            b'-' | b'*' | b'+' => (1usize, false),
            b'0'..=b'9' => {
                let d = b.iter().take_while(|c| c.is_ascii_digit()).count();
                if d == 0 || d > 9 {
                    return None;
                }
                let sep = *b.get(d)?;
                if sep != b'.' && sep != b')' {
                    return None;
                }
                let n = rest[..d].parse::<u64>().ok()?;
                (d + 1, n != 1)
            }
            _ => return None,
        };
        if let Some(&after) = b.get(mlen) {
            if after != b' ' {
                return None;
            }
        }
        let after_marker = &rest[mlen..];
        let empty = after_marker.trim().is_empty();
        if interrupts_para && (empty || non_one) {
            return None;
        }
        let sp = leading_spaces(after_marker);
        let pad = if empty || sp >= 5 { 1 } else { sp.max(1) };
        let consumed = if empty { s.len() } else { lead + mlen + pad };
        Some((lead + mlen + pad, empty, consumed))
    }

    fn parse_open_fence(s: &str) -> Option<(u8, usize)> {
        let lead = leading_spaces(s);
        if lead > 3 {
            return None;
        }
        let rest = &s[lead..];
        let ch = *rest.as_bytes().first()?;
        if ch != b'`' && ch != b'~' {
            return None;
        }
        let len = rest.bytes().take_while(|&b| b == ch).count();
        if len < 3 {
            return None;
        }
        if ch == b'`' && rest.as_bytes()[len..].contains(&b'`') {
            return None;
        }
        Some((ch, len))
    }

    fn is_close_fence(s: &str, ch: u8, len: usize) -> bool {
        let lead = leading_spaces(s);
        if lead > 3 {
            return false;
        }
        let rest = &s[lead..];
        let run = rest.bytes().take_while(|&b| b == ch).count();
        run >= len && rest[run..].bytes().all(|b| b == b' ')
    }

    fn is_atx(s: &str) -> bool {
        let lead = leading_spaces(s);
        if lead > 3 {
            return false;
        }
        let rest = &s[lead..];
        let h = rest.bytes().take_while(|&b| b == b'#').count();
        (1..=6).contains(&h) && matches!(rest.as_bytes().get(h), None | Some(b' '))
    }

    fn is_setext(s: &str) -> bool {
        let lead = leading_spaces(s);
        if lead > 3 {
            return false;
        }
        let t = s[lead..].trim_end_matches(' ');
        !t.is_empty()
            && matches!(t.as_bytes()[0], b'=' | b'-')
            && t.bytes().all(|b| b == t.as_bytes()[0])
    }

    let expanded: Vec<String> = raw_lines.iter().map(|l| expand_tabs(l)).collect();
    let mut stack: Vec<Ctx> = Vec::new();
    let mut fence: Option<Fence> = None;
    let mut in_para = false;
    let mut prose_lines: Vec<String> = Vec::new();
    let mut ref_defs: std::collections::HashMap<String, String> = std::collections::HashMap::new();

    for line in &expanded {
        let mut s = line.as_str();
        let mut matched = 0usize;
        for c in &mut stack {
            match c {
                Ctx::Bq => {
                    let lead = leading_spaces(s);
                    if lead <= 3 && s[lead..].starts_with('>') {
                        s = &s[lead + 1..];
                        if s.starts_with(' ') {
                            s = &s[1..];
                        }
                        matched += 1;
                    } else {
                        break;
                    }
                }
                Ctx::Li { indent, empty, saw } => {
                    if s.trim().is_empty() {
                        if *empty && !*saw {
                            break;
                        }
                        matched += 1;
                    } else if leading_spaces(s) >= *indent {
                        s = &s[*indent..];
                        *saw = true;
                        matched += 1;
                    } else {
                        break;
                    }
                }
            }
        }

        if let Some(ref f) = fence {
            if matched < f.depth {
                stack.truncate(matched);
                fence = None;
                in_para = false;
            } else {
                if is_close_fence(s, f.ch, f.len) {
                    fence = None;
                }
                continue;
            }
        }

        if matched < stack.len() {
            let lead = leading_spaces(s);
            let breaks = s.trim().is_empty()
                || (lead <= 3 && s[lead..].starts_with('>'))
                || parse_list(s, false).is_some()
                || parse_open_fence(s).is_some()
                || is_atx(s)
                || (lead <= 3 && is_hr(&s[lead..]));
            if in_para && !breaks {
                prose_lines.push(s.to_string());
                continue;
            }
            stack.truncate(matched);
            in_para = false;
        }

        loop {
            let lead = leading_spaces(s);
            if lead <= 3 && s[lead..].starts_with('>') {
                s = &s[lead + 1..];
                if s.starts_with(' ') {
                    s = &s[1..];
                }
                stack.push(Ctx::Bq);
                in_para = false;
                continue;
            }
            if let Some((indent, empty, consumed)) = parse_list(s, in_para) {
                s = &s[consumed..];
                stack.push(Ctx::Li {
                    indent,
                    empty,
                    saw: !empty,
                });
                in_para = false;
                continue;
            }
            break;
        }

        if let Some((ch, len)) = parse_open_fence(s) {
            fence = Some(Fence {
                depth: stack.len(),
                ch,
                len,
            });
            in_para = false;
            continue;
        }
        if s.trim().is_empty() || is_atx(s) {
            in_para = false;
            continue;
        }
        if in_para && is_setext(s) {
            in_para = false;
            continue;
        }
        let lead = leading_spaces(s);
        if lead <= 3 && is_hr(&s[lead..]) {
            in_para = false;
            continue;
        }
        if !in_para && lead >= 4 {
            // Indented code block per CommonMark §4.4: not prose.
            continue;
        }
        if !in_para && lead <= 3 {
            let trimmed = &s[lead..];
            if let Some(after_open) = trimmed.strip_prefix('[') {
                if let Some(close) = after_open.find("]:") {
                    let key = after_open[..close]
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_ascii_lowercase();
                    let dest = after_open[close + 2..]
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .trim_matches(['<', '>']);
                    if !key.is_empty() && !dest.is_empty() {
                        ref_defs.entry(key).or_insert_with(|| dest.to_string());
                        continue;
                    }
                }
            }
        }
        prose_lines.push(s.to_string());
        in_para = true;
    }

    // Scan prose lines outside inline code spans for Markdown images and raw `<img ...>` tags.
    let mut found = Vec::new();
    for line in &prose_lines {
        let bytes = line.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == b'`' {
                let run = line[i..].bytes().take_while(|&b| b == b'`').count();
                let delim = &line[i..i + run];
                if let Some(rel) = line[i + run..].find(delim) {
                    i = i + run + rel + run;
                    continue;
                }
                i += run;
                continue;
            }
            if bytes
                .get(i..i + 4)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"<img"))
            {
                found.push(line[i..].to_string());
                i += 4;
                continue;
            }
            if i + 1 < bytes.len() && bytes[i] == b'!' && bytes[i + 1] == b'[' {
                if let Some(rel_cb) = line[i + 2..].find(']') {
                    let cb = i + 2 + rel_cb;
                    let alt = &line[i + 2..cb];
                    if bytes.get(cb + 1) == Some(&b'(') {
                        if let Some(rel_cp) = line[cb + 2..].find(')') {
                            let dest = line[cb + 2..cb + 2 + rel_cp]
                                .split_whitespace()
                                .next()
                                .unwrap_or("")
                                .trim_matches(['<', '>']);
                            found.push(dest.to_string());
                            i = cb + 2 + rel_cp + 1;
                            continue;
                        }
                    } else if bytes.get(cb + 1) == Some(&b'[') {
                        if let Some(rel_cr) = line[cb + 2..].find(']') {
                            let raw_ref = &line[cb + 2..cb + 2 + rel_cr];
                            let key = if raw_ref.trim().is_empty() {
                                alt
                            } else {
                                raw_ref
                            }
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .to_ascii_lowercase();
                            if let Some(url) = ref_defs.get(&key) {
                                found.push(url.clone());
                            }
                            i = cb + 2 + rel_cr + 1;
                            continue;
                        }
                    } else {
                        let key = alt
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .to_ascii_lowercase();
                        if let Some(url) = ref_defs.get(&key) {
                            found.push(url.clone());
                        }
                    }
                }
            }
            i += line[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        }
    }
    found
}

#[test]
fn b4_05_r4_adjacent_ordered_list_fence_and_paragraph_non_interruption() {
    // Self-check the independent verifier: it MUST detect the uncleaned R4 probe and MUST ignore
    // genuine fenced code image examples so assertions below are genuinely meaningful.
    let raw_r4_probe =
        "1. first\n2. ~~~\n   sample\n   ~~~\n\n   ![cover](https://example.invalid/t.png)";
    assert_eq!(
        independent_extract_markdown_image_nodes(raw_r4_probe),
        vec!["https://example.invalid/t.png".to_string()],
        "Independent parser must detect the raw R4 probe image node"
    );
    let raw_code_only =
        "1. first\n2. ```markdown\n   ![keep](https://example.invalid/keep.png)\n   ```";
    assert!(
        independent_extract_markdown_image_nodes(raw_code_only).is_empty(),
        "Independent parser must ignore genuine fenced code image syntax"
    );

    let tmp = TempDir::new().unwrap();
    let export_dir = tmp.path().join("exports");
    std::fs::create_dir_all(&export_dir).unwrap();
    let mut vault = Vault::open(tmp.path().join("vault")).unwrap();
    let scope = vault
        .create_account_scope("manual", "B4-05有序列表邻接", None)
        .unwrap();

    let ingest = |v: &mut Vault, title: &str, body: &str| -> String {
        v.ingest_manual(
            &ManualPasteRequest {
                scope_id: scope.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Fragment,
                title: Some(title.into()),
                text: body.into(),
                answer_text: None,
                source_url: None,
                is_demo: false,
            },
            &IngestLimits::default(),
        )
        .unwrap();
        v.list_conversations(&Default::default())
            .unwrap()
            .conversations
            .into_iter()
            .find(|c| c.title == title)
            .expect("inserted")
            .conv_id
    };

    // Helper: count fence marker lines even when preceded by container prefixes like `2. ~~~` or `> 2. ~~~`.
    let count_fence_lines = |doc: &str| -> usize {
        doc.lines()
            .filter(|line| {
                let mut rest = line.trim_start();
                loop {
                    if let Some(after) = rest.strip_prefix('>') {
                        rest = after.trim_start();
                        continue;
                    }
                    if let Some(after) = rest
                        .strip_prefix("- ")
                        .or_else(|| rest.strip_prefix("* "))
                        .or_else(|| rest.strip_prefix("+ "))
                    {
                        rest = after.trim_start();
                        continue;
                    }
                    let d = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
                    if d > 0
                        && matches!(rest.as_bytes().get(d), Some(b'.' | b')'))
                        && rest.as_bytes().get(d + 1) == Some(&b' ')
                    {
                        rest = rest[d + 2..].trim_start();
                        continue;
                    }
                    break;
                }
                rest.starts_with("~~~") || rest.starts_with("```")
            })
            .count()
    };

    // 1. Exact AUDIT_BATCH4_R4.md probe + blank-line control + full delimiter (`.` / `)`) × fence (`~~~` / ```` ``` ````)
    //    matrix + mixed-delimiter / bullet->ordered / blockquote->ordered / empty-sibling / nested / ATX cases.
    let cases: &[(&str, &str, &str, Option<&str>, usize)] = &[
        (
            "test",
            "1. first\n2. ~~~\n   sample\n   ~~~\n\n   ![cover](https://example.invalid/t.png)",
            "https://example.invalid/t.png",
            Some("   sample"),
            2,
        ),
        (
            "test-blank-control",
            "1. first\n\n2. ~~~\n   sample\n   ~~~\n\n   ![cover](https://example.invalid/t_blank.png)",
            "https://example.invalid/t_blank.png",
            Some("   sample"),
            2,
        ),
        (
            "dot-backtick-adjacent",
            "1. first\n2. ```markdown\n   ![keep_code_1](https://example.invalid/keep1.png)\n   ```\n\n   ![cover](https://example.invalid/t_dot_tick.png)",
            "https://example.invalid/t_dot_tick.png",
            Some("   ![keep_code_1](https://example.invalid/keep1.png)"),
            2,
        ),
        (
            "paren-backtick-adjacent",
            "1) first\n2) ```markdown\n   ![keep_code_2](https://example.invalid/keep2.png)\n   ```\n\n   ![cover](https://example.invalid/t_paren_tick.png)",
            "https://example.invalid/t_paren_tick.png",
            Some("   ![keep_code_2](https://example.invalid/keep2.png)"),
            2,
        ),
        (
            "paren-tilde-adjacent",
            "1) first\n2) ~~~\n   ![keep_code_3](https://example.invalid/keep3.png)\n   ~~~\n\n   ![cover](https://example.invalid/t_paren_tilde.png)",
            "https://example.invalid/t_paren_tilde.png",
            Some("   ![keep_code_3](https://example.invalid/keep3.png)"),
            2,
        ),
        (
            "paren-tilde-blank",
            "1) first\n\n2) ~~~\n   ![keep_code_4](https://example.invalid/keep4.png)\n   ~~~\n\n   ![cover](https://example.invalid/t_paren_blank.png)",
            "https://example.invalid/t_paren_blank.png",
            Some("   ![keep_code_4](https://example.invalid/keep4.png)"),
            2,
        ),
        (
            "mixed-delim-dot-to-paren",
            "1. first\n2) ~~~\n   ![keep_code_5](https://example.invalid/keep5.png)\n   ~~~\n\n   ![cover](https://example.invalid/t_mixed_delim.png)",
            "https://example.invalid/t_mixed_delim.png",
            Some("   ![keep_code_5](https://example.invalid/keep5.png)"),
            2,
        ),
        (
            "bullet-to-ordered-2",
            "- first\n2. ~~~\n   ![keep_code_6](https://example.invalid/keep6.png)\n   ~~~\n\n   ![cover](https://example.invalid/t_bullet_ord2.png)",
            "https://example.invalid/t_bullet_ord2.png",
            Some("   ![keep_code_6](https://example.invalid/keep6.png)"),
            2,
        ),
        (
            "blockquote-to-ordered-2",
            "> first\n2. ~~~\n   ![keep_code_7](https://example.invalid/keep7.png)\n   ~~~\n\n   ![cover](https://example.invalid/t_bq_ord2.png)",
            "https://example.invalid/t_bq_ord2.png",
            Some("   ![keep_code_7](https://example.invalid/keep7.png)"),
            2,
        ),
        (
            "empty-sibling-item-then-fence",
            "1. first\n2.\n   ~~~\n   ![keep_code_8](https://example.invalid/keep8.png)\n   ~~~\n\n   ![cover](https://example.invalid/t_empty_sib.png)",
            "https://example.invalid/t_empty_sib.png",
            Some("   ![keep_code_8](https://example.invalid/keep8.png)"),
            2,
        ),
        (
            "nested-bullet-adjacent-ordered",
            "- outer\n  1. sub1\n  2. ~~~\n     ![keep_code_9](https://example.invalid/keep9.png)\n     ~~~\n\n     ![cover](https://example.invalid/t_nested_ord.png)",
            "https://example.invalid/t_nested_ord.png",
            Some("     ![keep_code_9](https://example.invalid/keep9.png)"),
            2,
        ),
        (
            "blockquote-adjacent-ordered",
            "> 1. first\n> 2. ~~~\n>    ![keep_code_10](https://example.invalid/keep10.png)\n>    ~~~\n>\n>    ![cover](https://example.invalid/t_bq_nested_ord.png)",
            "https://example.invalid/t_bq_nested_ord.png",
            Some(">    ![keep_code_10](https://example.invalid/keep10.png)"),
            2,
        ),
        (
            "atx-heading-then-ordered-2",
            "# Heading\n2. ~~~\n   ![keep_code_11](https://example.invalid/keep11.png)\n   ~~~\n\n   ![cover](https://example.invalid/t_after_atx.png)",
            "https://example.invalid/t_after_atx.png",
            Some("   ![keep_code_11](https://example.invalid/keep11.png)"),
            2,
        ),
    ];

    for &(title, body, forbidden_url, expected_code, expected_fence_lines) in cases {
        let cid = ingest(&mut vault, title, body);
        for fmt in [ExportFormat::Markdown, ExportFormat::ObsidianMarkdown] {
            let res = vault
                .export_conversation_markdown(&ExportMarkdownRequest {
                    conv_id: cid.clone(),
                    format: fmt,
                    output_dir: export_dir.display().to_string(),
                    include_reasoning: false,
                    branch_leaf_msg_id: None,
                })
                .unwrap();
            let doc = std::fs::read_to_string(&res.output_path).unwrap();

            // Independent full-file parse: ZERO remote image nodes!
            let parsed_images = independent_extract_markdown_image_nodes(&doc);
            assert!(
                parsed_images.is_empty(),
                "Case {title} ({fmt:?}) independent parser found remote image nodes {parsed_images:?}:\n{doc}"
            );
            assert!(
                !doc.contains(forbidden_url),
                "Case {title} ({fmt:?}) leaked forbidden prose URL {forbidden_url}:\n{doc}"
            );
            assert!(
                doc.contains("[远程图片占位: cover (example.invalid)]"),
                "Case {title} ({fmt:?}) missing placeholder:\n{doc}"
            );
            if let Some(code) = expected_code {
                assert!(
                    doc.contains(code),
                    "Case {title} ({fmt:?}) lost genuine code example {code}:\n{doc}"
                );
            }
            assert_eq!(
                count_fence_lines(&doc),
                expected_fence_lines,
                "Case {title} ({fmt:?}) unexpected fence line count:\n{doc}"
            );
            assert!(
                !res.sanitization_notes
                    .iter()
                    .any(|n| n == "unclosed_fence_closed"),
                "Case {title} ({fmt:?}) should not emit unclosed_fence_closed:\n{doc}"
            );
        }
    }

    // 2. Non-1 ordered item MUST NOT interrupt a plain paragraph (CommonMark §5.2):
    //    `2. ~~~` after a plain paragraph stays paragraph prose (NOT a fence!), so any image on
    //    the following paragraph line is still neutralized!
    let para_non_interrupt = concat!(
        "Plain paragraph line\n",
        "2. ~~~\n",
        "![still_para](https://example.invalid/still_para.png)\n\n",
        "![after_para](https://example.invalid/after_para.png)"
    );
    let cid_para = ingest(&mut vault, "para-non-interrupt", para_non_interrupt);
    for fmt in [ExportFormat::Markdown, ExportFormat::ObsidianMarkdown] {
        let res = vault
            .export_conversation_markdown(&ExportMarkdownRequest {
                conv_id: cid_para.clone(),
                format: fmt,
                output_dir: export_dir.display().to_string(),
                include_reasoning: false,
                branch_leaf_msg_id: None,
            })
            .unwrap();
        let doc = std::fs::read_to_string(&res.output_path).unwrap();
        assert!(independent_extract_markdown_image_nodes(&doc).is_empty());
        assert!(!doc.contains("https://example.invalid/still_para.png"));
        assert!(!doc.contains("https://example.invalid/after_para.png"));
        assert!(doc.contains("[远程图片占位: still_para (example.invalid)]"));
        assert!(doc.contains("[远程图片占位: after_para (example.invalid)]"));
    }

    // 3. Indented non-1 ordered item INSIDE an open list item's paragraph (`1. first\n   2. ~~~`)
    //    tries to start a NEW nested list inside item 1's paragraph -> MUST NOT interrupt!
    let nested_non_interrupt = concat!(
        "1. first\n",
        "   2. ~~~\n",
        "   ![still_in_item1](https://example.invalid/still_item1.png)\n\n",
        "   ![after_item1](https://example.invalid/after_item1.png)"
    );
    let cid_nested = ingest(&mut vault, "nested-non-interrupt", nested_non_interrupt);
    for fmt in [ExportFormat::Markdown, ExportFormat::ObsidianMarkdown] {
        let res = vault
            .export_conversation_markdown(&ExportMarkdownRequest {
                conv_id: cid_nested.clone(),
                format: fmt,
                output_dir: export_dir.display().to_string(),
                include_reasoning: false,
                branch_leaf_msg_id: None,
            })
            .unwrap();
        let doc = std::fs::read_to_string(&res.output_path).unwrap();
        assert!(independent_extract_markdown_image_nodes(&doc).is_empty());
        assert!(!doc.contains("https://example.invalid/still_item1.png"));
        assert!(!doc.contains("https://example.invalid/after_item1.png"));
        assert!(doc.contains("[远程图片占位: still_in_item1 (example.invalid)]"));
        assert!(doc.contains("[远程图片占位: after_item1 (example.invalid)]"));
    }
}
