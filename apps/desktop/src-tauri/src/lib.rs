//! Thin Tauri v2 desktop shell over `cq-core`.
//!
//! All database access is owned strictly by this single-writer Rust backend;
//! the WebView frontend communicates only through allowlisted typed commands.

mod commands;
mod ipc_server;

use std::path::PathBuf;

use commands::{
    clear_deletion_markers, clear_demo_archive, commit_import_file, commit_restore_backup,
    create_account_scope, create_backup, delete_conversation, discard_restore_handle,
    discard_staged_handle, export_conversation_markdown, get_block_chunk, get_message_blocks_page,
    get_message_copy_text, get_messages_window, get_vault_health, ingest_manual_paste,
    list_account_scopes, list_conversations, list_deletion_marker_summary,
    list_export_branch_options, load_demo_archive, open_external_url, preview_delete_conversation,
    preview_import_file, preview_import_text_bytes, preview_restore_backup, rebuild_search_index,
    search_archive, set_conversation_favorite, AppState, CommandError,
};
use tauri::{Manager, RunEvent};

fn resolve_vault_dir() -> Result<PathBuf, CommandError> {
    #[cfg(any(test, debug_assertions))]
    if let Ok(custom) = std::env::var("CHATQUARRY_VAULT_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    cq_core::default_vault_dir().map_err(CommandError::from_core)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let state = match resolve_vault_dir() {
        Ok(dir) => AppState::open_at(dir),
        Err(err) => AppState::failed(err),
    };

    let app = tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            get_vault_health,
            list_account_scopes,
            create_account_scope,
            preview_import_file,
            preview_import_text_bytes,
            commit_import_file,
            discard_staged_handle,
            rebuild_search_index,
            ingest_manual_paste,
            load_demo_archive,
            clear_demo_archive,
            search_archive,
            list_conversations,
            get_messages_window,
            get_message_blocks_page,
            get_block_chunk,
            get_message_copy_text,
            set_conversation_favorite,
            list_export_branch_options,
            export_conversation_markdown,
            preview_delete_conversation,
            delete_conversation,
            list_deletion_marker_summary,
            clear_deletion_markers,
            create_backup,
            preview_restore_backup,
            commit_restore_backup,
            discard_restore_handle,
            open_external_url,
        ])
        .build(tauri::generate_context!())
        .expect("error while building ChatQuarry desktop application");

    app.run(|app_handle, event| {
        if matches!(event, RunEvent::Exit) {
            let state = app_handle.state::<AppState>();
            state.shutdown();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use commands::{
        validate_external_url_for_open, CommitFileRequest, PreviewFileRequest,
        PreviewTextBytesRequest,
    };
    use cq_core::domain::{
        BlockPageDirection, ConversationListRequest, CopyFormat, CoreError, ImportRunStatus,
        ManualPasteMode, ManualPasteRequest, MessageBlocksPageRequest, MessageWindowRequest,
        SearchQuery,
    };
    use std::path::Path;
    use tempfile::TempDir;

    fn fixtures_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .join("tests")
            .join("fixtures")
    }

    #[test]
    fn desktop_state_reports_health_and_releases_lock_on_shutdown() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().join("vault");

        let state = AppState::open_at(dir.clone());
        let health = state.health().expect("health should succeed");
        assert_eq!(health.schema_version, 1);
        assert!(health.fts.fts5_enabled);
        assert!(health.fts.fts5_secure_delete);
        assert!(health.single_writer_locked);
        assert!(health.identity_key_available);

        // Concurrent AppState on same directory must cleanly report locked failure.
        let second = AppState::open_at(dir.clone());
        let err = second.health().expect_err("second writer must be blocked");
        assert_eq!(err.code, "vault_locked");

        // After graceful shutdown, another writer can open cleanly.
        state.shutdown();
        let third = AppState::open_at(dir);
        let third_health = third.health().expect("third writer should succeed");
        assert_eq!(third_health.vault_id, health.vault_id);
        third.shutdown();
    }

    #[test]
    fn desktop_ipc_bridge_end_to_end_import_search_window_copy_demo_and_url_guard() {
        let tmp = TempDir::new().expect("tempdir");
        let state = AppState::open_at(tmp.path().join("vault"));

        // 1. Personal manual paste works offline without any export file
        let personal = state
            .create_account_scope("manual", "个人本地记录")
            .expect("create manual scope");
        let paste_rep = state
            .ingest_manual_paste(ManualPasteRequest {
                scope_id: personal.id.clone(),
                platform: "manual".into(),
                mode: ManualPasteMode::Qa,
                title: Some("个人问答归档".into()),
                text: "本地优先档案为什么重要？".into(),
                answer_text: Some("数据所有权与离线检索能力完全掌握在用户手里。".into()),
                source_url: None,
                is_demo: true, // backend MUST override to false for real user pastes!
            })
            .expect("ingest paste");
        assert!(!paste_rep.is_demo);

        // 2. Stage & commit synthetic ChatGPT ZIP through backend-held handle
        let cgpt_scope = state
            .create_account_scope("chatgpt", "我的 ChatGPT")
            .expect("create cgpt scope");
        let staged = state
            .preview_import_file(PreviewFileRequest {
                path: fixtures_root()
                    .join("chatgpt/export_sharded.zip")
                    .display()
                    .to_string(),
                scope_id: cgpt_scope.id.clone(),
                explicit_platform: None,
                title_override: None,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("preview staged zip");
        assert_eq!(staged.file_name, "export_sharded.zip");
        assert_eq!(staged.preview.detected_platform, "chatgpt");
        assert_eq!(staged.preview.conversation_count, 2);
        assert!(!staged.preview.is_demo);

        let committed = state
            .commit_import_file(CommitFileRequest {
                handle_id: staged.handle_id.clone(),
                confirm_legacy_tag_upgrade: false,
            })
            .expect("commit staged handle");
        assert_eq!(committed.inserted_conversations, 2);
        assert!(!committed.is_demo);

        // Re-using consumed handle must fail cleanly
        let reused = state.commit_import_file(CommitFileRequest {
            handle_id: staged.handle_id,
            confirm_legacy_tag_upgrade: false,
        });
        assert_eq!(reused.unwrap_err().code, "handle_expired");

        // 3. Search -> anchored window -> full copy -> favorite toggle
        let search = state
            .search_archive(SearchQuery::simple("合并单元格"))
            .expect("search");
        assert_eq!(search.total_conversations, 1);
        let hit = &search.hits[0];
        let win = state
            .get_messages_window(MessageWindowRequest {
                conv_id: hit.conv_id.clone(),
                anchor_msg_id: hit.best_msg_id.clone(),
                before: 10,
                after: 10,
                highlight_query: Some("合并单元格".into()),
            })
            .expect("window");
        assert!(!win.messages.is_empty());

        let msg_id = win.messages[0].id.clone();
        let blk_page = state
            .get_message_blocks_page(MessageBlocksPageRequest {
                conv_id: hit.conv_id.clone(),
                msg_id: msg_id.clone(),
                cursor: 0,
                direction: BlockPageDirection::Forward,
                highlight_query: Some("合并单元格".into()),
            })
            .expect("get_message_blocks_page via AppState");
        assert!(serde_json::to_vec(&blk_page).unwrap().len() <= 1_048_576);
        assert_eq!(blk_page.total_blocks, win.messages[0].total_blocks);
        assert_eq!(blk_page.block_start_index, 0);

        let copied = state
            .get_message_copy_text(&msg_id, CopyFormat::Plain)
            .expect("copy plain");
        assert!(copied.contains("openpyxl"));

        assert!(state
            .set_conversation_favorite(&hit.conv_id, true)
            .expect("set fav"));

        // 4. Demo archive load & isolated one-click clear preserves personal data!
        let demo = state.load_demo_archive().expect("load demo");
        assert_eq!(demo.demo_scope_ids.len(), 3);
        assert!(demo.disclosure.is_demo);

        // Real file preview against demo scope is cleanly rejected (`demo_scope_violation`)
        let demo_err = state
            .preview_import_file(PreviewFileRequest {
                path: fixtures_root()
                    .join("chatgpt/export_v1.json")
                    .display()
                    .to_string(),
                scope_id: demo.demo_scope_ids[0].clone(),
                explicit_platform: None,
                title_override: None,
                confirm_legacy_tag_upgrade: false,
            })
            .expect_err("real import into demo scope must be rejected");
        assert_eq!(demo_err.code, "demo_scope_violation");

        let cleared = state.clear_demo_archive().expect("clear demo");
        assert_eq!(cleared.removed_scopes, 3);
        assert_eq!(cleared.removed_conversations, 6);

        let list_after = state
            .list_conversations(ConversationListRequest::default())
            .expect("list after clear");
        assert_eq!(list_after.total_count, 3); // 1 personal manual + 2 personal chatgpt

        // 5. Structured CommandError preserves PartialImportFailure & LegacyAccountTagReconfirmationRequired
        let partial_ce = CommandError::from_core(CoreError::PartialImportFailure {
            run_id: "run-123".into(),
            status: ImportRunStatus::Partial,
            committed_conversations: 4,
            failed_at_conversation: 4,
            reason: Box::new(CoreError::SourceFileChanged),
        });
        assert_eq!(partial_ce.code, "partial_import_failure");
        let details = partial_ce.details.as_ref().expect("partial details");
        assert_eq!(details.run_id.as_deref(), Some("run-123"));
        assert_eq!(details.committed_conversations, Some(4));
        assert_eq!(details.failed_at_conversation, Some(4));
        assert_eq!(details.reason_code.as_deref(), Some("source_file_changed"));
        // Verify flattened JSON wire shape matches React `CommandError` interface directly!
        let wire = serde_json::to_value(&partial_ce).unwrap();
        assert_eq!(wire["code"], "partial_import_failure");
        assert_eq!(wire["run_id"], "run-123");
        assert_eq!(wire["committed_conversations"], 4);
        assert_eq!(wire["failed_at_conversation"], 4);
        assert_eq!(wire["reason_code"], "source_file_changed");

        let legacy_ce = CommandError::from_core(CoreError::LegacyAccountTagReconfirmationRequired);
        assert_eq!(legacy_ce.code, "legacy_account_tag_reconfirmation_required");

        // 6. External URL validator blocks dangerous schemes & credentials
        assert!(validate_external_url_for_open("https://example.org/docs").is_ok());
        assert!(validate_external_url_for_open("javascript:alert(1)").is_err());
        assert!(validate_external_url_for_open("file:///etc/passwd").is_err());
        assert!(validate_external_url_for_open("data:text/html,<script>").is_err());
        assert!(validate_external_url_for_open("https://user:pass@example.org").is_err());

        state.shutdown();
    }

    /// Minimal pure-Rust stored (method=0) ZIP builder for desktop tests without extra Cargo deps.
    fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        fn crc32(data: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in data {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
            !crc
        }

        let mut out = Vec::new();
        let mut central = Vec::new();

        for &(name, data) in entries {
            let name_bytes = name.as_bytes();
            let offset = out.len() as u32;
            let crc = crc32(data);
            let len = data.len() as u32;

            // Local file header
            out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // stored
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);

            // Central directory header
            central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }

        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);

        // End of central directory
        out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn b3_02_preview_handle_binds_content_hash_and_rejects_mutation_replacement_identity_change_and_reuse(
    ) {
        let tmp = TempDir::new().expect("tempdir");
        let state = AppState::open_at(tmp.path().join("vault"));
        let manual_scope = state
            .create_account_scope("manual", "句柄绑定测试")
            .expect("create manual scope");

        // 1. Exact audit_changed probe: equal-length in-place overwrite ("first" -> "other")
        let txt_path = tmp.path().join("a.txt");
        std::fs::write(&txt_path, b"first").expect("write first");
        let staged = state
            .preview_import_file(PreviewFileRequest {
                path: txt_path.display().to_string(),
                scope_id: manual_scope.id.clone(),
                explicit_platform: None,
                title_override: None,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("preview a.txt");
        assert_eq!(staged.preview.source_sha256.len(), 64);

        // Equal-length overwrite on the same path
        std::fs::write(&txt_path, b"other").expect("overwrite other");
        let err = state
            .commit_import_file(CommitFileRequest {
                handle_id: staged.handle_id.clone(),
                confirm_legacy_tag_upgrade: false,
            })
            .expect_err("equal-length overwrite MUST be rejected");
        assert_eq!(err.code, "source_file_changed");
        assert_eq!(
            state
                .list_conversations(ConversationListRequest::default())
                .unwrap()
                .total_count,
            0
        );

        // Old handle is permanently invalidated (cannot be reused!)
        let reuse_err = state
            .commit_import_file(CommitFileRequest {
                handle_id: staged.handle_id,
                confirm_legacy_tag_upgrade: false,
            })
            .expect_err("invalidated handle must not be reusable");
        assert_eq!(reuse_err.code, "handle_expired");

        // 2. Same-path file replacement (remove + recreate different content)
        let replace_path = tmp.path().join("b.txt");
        std::fs::write(&replace_path, b"original-payload").expect("write b.txt");
        let staged_b = state
            .preview_import_file(PreviewFileRequest {
                path: replace_path.display().to_string(),
                scope_id: manual_scope.id.clone(),
                explicit_platform: None,
                title_override: None,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("preview b.txt");
        std::fs::remove_file(&replace_path).expect("remove b.txt");
        std::fs::write(&replace_path, b"replaced-payload").expect("recreate b.txt");
        let replace_err = state
            .commit_import_file(CommitFileRequest {
                handle_id: staged_b.handle_id,
                confirm_legacy_tag_upgrade: false,
            })
            .expect_err("replaced file at same path MUST be rejected");
        assert_eq!(replace_err.code, "source_file_changed");
        assert_eq!(
            state
                .list_conversations(ConversationListRequest::default())
                .unwrap()
                .total_count,
            0
        );

        // 3. Identity file change inside ZIP (user.json changes from acct-A to acct-B)
        let cgpt_scope = state
            .create_account_scope("chatgpt", "未绑定 ChatGPT 空间")
            .expect("create chatgpt scope");
        let conv_json = std::fs::read(fixtures_root().join("chatgpt/export_v1.json"))
            .expect("read chatgpt fixture");
        let zip_path = tmp.path().join("chatgpt_export.zip");
        let zip_a = build_stored_zip(&[
            ("conversations.json", &conv_json),
            ("user.json", br#"{"id":"acct-AAAA-1111"}"#),
        ]);
        std::fs::write(&zip_path, &zip_a).expect("write zip_a");

        let staged_zip = state
            .preview_import_file(PreviewFileRequest {
                path: zip_path.display().to_string(),
                scope_id: cgpt_scope.id.clone(),
                explicit_platform: None,
                title_override: None,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("preview zip_a");
        assert!(staged_zip.preview.has_strong_account_tag);

        // Mutate identity file inside ZIP (equal length!) before commit
        let zip_b = build_stored_zip(&[
            ("conversations.json", &conv_json),
            ("user.json", br#"{"id":"acct-BBBB-2222"}"#),
        ]);
        std::fs::write(&zip_path, &zip_b).expect("overwrite zip_b");
        let id_err = state
            .commit_import_file(CommitFileRequest {
                handle_id: staged_zip.handle_id,
                confirm_legacy_tag_upgrade: false,
            })
            .expect_err("changed identity ZIP MUST be rejected");
        assert_eq!(id_err.code, "source_file_changed");
        assert_eq!(
            state
                .list_conversations(ConversationListRequest::default())
                .unwrap()
                .total_count,
            0
        );
        // Critical: account tag MUST NOT have been bound!
        let scope_view = state
            .list_account_scopes()
            .unwrap()
            .into_iter()
            .find(|s| s.id == cgpt_scope.id)
            .unwrap();
        assert!(!scope_view.has_account_tag);

        // 4. Unchanged original file commits cleanly and handle cannot be double-consumed
        let staged_ok = state
            .preview_import_file(PreviewFileRequest {
                path: zip_path.display().to_string(),
                scope_id: cgpt_scope.id.clone(),
                explicit_platform: None,
                title_override: None,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("re-preview zip_b");
        let report = state
            .commit_import_file(CommitFileRequest {
                handle_id: staged_ok.handle_id.clone(),
                confirm_legacy_tag_upgrade: false,
            })
            .expect("unchanged file must commit");
        assert_eq!(report.inserted_conversations, 2);
        let bound_scope = state
            .list_account_scopes()
            .unwrap()
            .into_iter()
            .find(|s| s.id == cgpt_scope.id)
            .unwrap();
        assert!(bound_scope.has_account_tag);

        let double_consume = state
            .commit_import_file(CommitFileRequest {
                handle_id: staged_ok.handle_id,
                confirm_legacy_tag_upgrade: false,
            })
            .expect_err("committed handle must not be reusable");
        assert_eq!(double_consume.code, "handle_expired");

        state.shutdown();
    }

    #[test]
    fn b3_05_text_bytes_picker_matches_file_import_semantics_and_preserves_manual_paste_duplication(
    ) {
        let tmp = TempDir::new().expect("tempdir");
        let state = AppState::open_at(tmp.path().join("vault"));
        let manual_scope = state
            .create_account_scope("manual", "文本导入空间")
            .expect("manual scope");
        let cgpt_scope = state
            .create_account_scope("chatgpt", "ChatGPT 空间")
            .expect("chatgpt scope");

        let md_bytes = "\u{FEFF}# 笔记标题\n\n这是 Markdown 文件正文，包含中文检索词。".as_bytes();

        // 1. Preview + commit via text-bytes picker records markdown_file & SHA-256 fingerprint
        let p1 = state
            .preview_import_text_bytes(PreviewTextBytesRequest {
                file_name: "notes.md".into(),
                bytes: md_bytes.to_vec(),
                scope_id: manual_scope.id.clone(),
                explicit_platform: None,
                title_override: None,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("preview notes.md");
        assert_eq!(p1.preview.source_kind, "markdown_file");
        assert_eq!(p1.preview.detected_platform, "manual");
        assert!(!p1.preview.scope_conflict);

        let r1 = state
            .commit_import_file(CommitFileRequest {
                handle_id: p1.handle_id,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("commit notes.md");
        assert_eq!(r1.inserted_conversations, 1);
        assert!(!r1.fast_skipped);

        // 2. Re-importing identical file bytes via picker -> fast-skipped, 0 new conversations!
        let p2 = state
            .preview_import_text_bytes(PreviewTextBytesRequest {
                file_name: "notes.md".into(),
                bytes: md_bytes.to_vec(),
                scope_id: manual_scope.id.clone(),
                explicit_platform: None,
                title_override: None,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("re-preview notes.md");
        let r2 = state
            .commit_import_file(CommitFileRequest {
                handle_id: p2.handle_id,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("re-commit notes.md");
        assert!(r2.fast_skipped);
        assert_eq!(r2.inserted_conversations, 0);

        // 3. Scope/platform consistency: ChatGPT scope with default manual platform flags scope_conflict & rejects commit
        let conflict_preview = state
            .preview_import_text_bytes(PreviewTextBytesRequest {
                file_name: "chat_note.txt".into(),
                bytes: b"hello from txt".to_vec(),
                scope_id: cgpt_scope.id.clone(),
                explicit_platform: None,
                title_override: None,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("preview mismatch reports conflict");
        assert!(conflict_preview.preview.scope_conflict);
        let conflict_err = state
            .commit_import_file(CommitFileRequest {
                handle_id: conflict_preview.handle_id,
                confirm_legacy_tag_upgrade: false,
            })
            .expect_err("mismatched platform/scope must fail commit");
        assert_eq!(conflict_err.code, "ownership_violation");

        // With explicit_platform="chatgpt" matching the ChatGPT scope -> preview clean & commits cleanly!
        let ok_cgpt = state
            .preview_import_text_bytes(PreviewTextBytesRequest {
                file_name: "chat_note.txt".into(),
                bytes: b"hello from chatgpt txt".to_vec(),
                scope_id: cgpt_scope.id.clone(),
                explicit_platform: Some("chatgpt".into()),
                title_override: None,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("preview aligned chatgpt txt");
        assert!(!ok_cgpt.preview.scope_conflict);
        assert_eq!(ok_cgpt.preview.detected_platform, "chatgpt");
        let r_cgpt = state
            .commit_import_file(CommitFileRequest {
                handle_id: ok_cgpt.handle_id,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("commit aligned chatgpt txt");
        assert_eq!(r_cgpt.inserted_conversations, 1);
        assert_eq!(r_cgpt.platform, "chatgpt");

        // 4. Rejects oversized > 8 MiB and invalid UTF-8 cleanly with zero writes
        let oversized = vec![b'x'; 8 * 1024 * 1024 + 1];
        let size_err = state
            .preview_import_text_bytes(PreviewTextBytesRequest {
                file_name: "huge.txt".into(),
                bytes: oversized,
                scope_id: manual_scope.id.clone(),
                explicit_platform: None,
                title_override: None,
                confirm_legacy_tag_upgrade: false,
            })
            .expect_err("oversized txt must be rejected");
        assert_eq!(size_err.code, "security_limit_exceeded");

        let utf8_err = state
            .preview_import_text_bytes(PreviewTextBytesRequest {
                file_name: "bad.txt".into(),
                bytes: vec![0xff, 0xfe, 0x80, 0x81],
                scope_id: manual_scope.id.clone(),
                explicit_platform: None,
                title_override: None,
                confirm_legacy_tag_upgrade: false,
            })
            .expect_err("invalid utf-8 must be rejected");
        assert_eq!(utf8_err.code, "malformed_input");

        // 5. Explicit manual paste STILL allows saving identical text twice!
        for _ in 0..2 {
            let p_rep = state
                .ingest_manual_paste(ManualPasteRequest {
                    scope_id: manual_scope.id.clone(),
                    platform: "manual".into(),
                    mode: ManualPasteMode::Fragment,
                    title: Some("重复粘贴测试".into()),
                    text: "同一段主动粘贴文本".into(),
                    answer_text: None,
                    source_url: None,
                    is_demo: false,
                })
                .expect("manual paste");
            assert_eq!(p_rep.inserted_conversations, 1);
        }

        // Total conversations: 1 (notes.md) + 1 (chat_note.txt) + 2 (identical manual pastes) = 4
        assert_eq!(
            state
                .list_conversations(ConversationListRequest::default())
                .unwrap()
                .total_count,
            4
        );
        // Verify rebuild_search_index IPC command runs cleanly
        assert!(state.rebuild_search_index().expect("rebuild via AppState") >= 8);

        state.shutdown();
    }

    #[test]
    fn batch4_ipc_export_delete_backup_restore_and_restore_handle_binding() {
        use commands::{CommitRestoreRequest, ConfirmDeleteConversationRequest};
        use cq_core::domain::{ExportFormat, ExportMarkdownRequest};

        let tmp = TempDir::new().expect("tempdir");
        let state = AppState::open_at(tmp.path().join("vault"));

        // 1. Import synthetic ChatGPT fixture
        let scope = state
            .create_account_scope("chatgpt", "IPC第4批测试")
            .expect("scope");
        let staged_imp = state
            .preview_import_file(PreviewFileRequest {
                path: fixtures_root()
                    .join("chatgpt/export_v1.json")
                    .display()
                    .to_string(),
                scope_id: scope.id.clone(),
                explicit_platform: None,
                title_override: None,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("preview cgpt");
        state
            .commit_import_file(CommitFileRequest {
                handle_id: staged_imp.handle_id,
                confirm_legacy_tag_upgrade: false,
            })
            .expect("commit cgpt");

        let convs = state
            .list_conversations(ConversationListRequest::default())
            .expect("list")
            .conversations;
        assert_eq!(convs.len(), 2);
        let target_conv_id = convs[0].conv_id.clone();

        // 2. Branch options query + single-conversation Obsidian Markdown export via IPC
        let branch_opts = state
            .list_export_branch_options(&target_conv_id)
            .expect("ipc list_export_branch_options");
        assert!(!branch_opts.requires_branch_selection);
        assert!(!branch_opts.candidates.is_empty());

        let export_dir = tmp.path().join("exports");
        std::fs::create_dir_all(&export_dir).unwrap();
        let exp = state
            .export_conversation_markdown(ExportMarkdownRequest {
                conv_id: target_conv_id.clone(),
                format: ExportFormat::ObsidianMarkdown,
                output_dir: export_dir.display().to_string(),
                include_reasoning: false,
                branch_leaf_msg_id: None,
            })
            .expect("ipc export");
        assert!(exp.plaintext_export_notice);
        assert!(Path::new(&exp.output_path).is_file());

        // 3. Create consistent plaintext backup ZIP via IPC
        let backup_zip = tmp.path().join("ipc-backup.zip");
        let backup_rep = state
            .create_backup(&backup_zip.display().to_string())
            .expect("ipc create_backup");
        assert!(backup_rep.manifest.plaintext_backup);
        assert!(!backup_rep.manifest.includes_identity_key);
        assert_eq!(backup_rep.manifest.counts.conversations, 2);

        // Overwrite protection mapped to file_already_exists
        let dup_err = state
            .create_backup(&backup_zip.display().to_string())
            .expect_err("duplicate backup path must fail");
        assert_eq!(dup_err.code, "file_already_exists");

        // 4. Delete preview + confirmation gate + permanent delete with re-import block
        let del_prev = state
            .preview_delete_conversation(&target_conv_id)
            .expect("ipc preview delete");
        assert!(del_prev.can_block_reimport);

        let unconf_del = state
            .delete_conversation(ConfirmDeleteConversationRequest {
                conv_id: target_conv_id.clone(),
                block_reimport: true,
                user_confirmed: false,
            })
            .expect_err("delete requires user_confirmed=true");
        assert_eq!(unconf_del.code, "confirmation_required");

        let del_rep = state
            .delete_conversation(ConfirmDeleteConversationRequest {
                conv_id: target_conv_id,
                block_reimport: true,
                user_confirmed: true,
            })
            .expect("ipc delete");
        assert!(del_rep.reimport_blocked);
        assert_eq!(
            state
                .list_conversations(ConversationListRequest::default())
                .unwrap()
                .total_count,
            1
        );

        let summaries = state
            .list_deletion_marker_summary()
            .expect("marker summary");
        assert_eq!(summaries[0].marker_count, 1);

        // 5. Restore handle binds SHA-256 and rejects file swap between preview and commit!
        let swapped_zip = tmp.path().join("swappable-backup.zip");
        std::fs::copy(&backup_zip, &swapped_zip).unwrap();
        let bad_preview = state
            .preview_restore_backup(&swapped_zip.display().to_string())
            .expect("preview swappable backup");
        assert!(bad_preview.preview.may_resurrect_deleted_conversations);

        // Unconfirmed commit is rejected cleanly without consuming vault
        let unconf_restore = state
            .commit_restore_backup(CommitRestoreRequest {
                handle_id: bad_preview.handle_id.clone(),
                preserve_current_deletion_markers: true,
                user_confirmed: false,
            })
            .expect_err("restore requires user_confirmed=true");
        assert_eq!(unconf_restore.code, "confirmation_required");

        // Swap the backup file on disk after preview -> must reject with source_file_changed!
        let alt_backup_zip = tmp.path().join("alt-backup.zip");
        state
            .create_backup(&alt_backup_zip.display().to_string())
            .expect("create alt backup");
        std::fs::copy(&alt_backup_zip, &swapped_zip).unwrap();
        let swap_err = state
            .commit_restore_backup(CommitRestoreRequest {
                handle_id: bad_preview.handle_id.clone(),
                preserve_current_deletion_markers: true,
                user_confirmed: true,
            })
            .expect_err("swapped backup zip must be rejected");
        assert_eq!(swap_err.code, "source_file_changed");

        // Handle is consumed/invalidated after failed commit
        let reuse_err = state
            .commit_restore_backup(CommitRestoreRequest {
                handle_id: bad_preview.handle_id,
                preserve_current_deletion_markers: true,
                user_confirmed: true,
            })
            .expect_err("consumed handle cannot be reused");
        assert_eq!(reuse_err.code, "handle_expired");

        // 6. Clean restore from verified backup preserves deletion marker and restores both conversations!
        let good_preview = state
            .preview_restore_backup(&backup_zip.display().to_string())
            .expect("preview good backup");
        let restored = state
            .commit_restore_backup(CommitRestoreRequest {
                handle_id: good_preview.handle_id,
                preserve_current_deletion_markers: true,
                user_confirmed: true,
            })
            .expect("commit good restore");
        assert_eq!(restored.counts.conversations, 2);
        assert_eq!(restored.preserved_deletion_markers, 1);
        assert!(Path::new(&restored.pre_restore_backup_path).is_file());

        // 7. Clear deletion markers requires confirmation and succeeds cleanly
        let unconf_clear = state
            .clear_deletion_markers(&scope.id, false)
            .expect_err("clear requires confirmation");
        assert_eq!(unconf_clear.code, "confirmation_required");
        let cleared_cnt = state
            .clear_deletion_markers(&scope.id, true)
            .expect("clear markers");
        assert_eq!(cleared_cnt, 1);

        state.shutdown();
    }

    #[test]
    fn desktop_extension_ipc_end_to_end_via_native_host_relay_and_restart_persistence() {
        use cq_protocol::{
            client_handshake, connect_desktop_ipc, encode_base64, read_json_frame, sha256_hex,
            write_wire_frame, IpcRequest, IpcResponse, IPC_PROTOCOL_VERSION,
        };
        use std::io::Cursor;

        let tmp = TempDir::new().expect("tempdir");
        let vault_dir = tmp.path().join("vault");
        let state = AppState::open_at(vault_dir.clone());
        assert_eq!(state.ipc_status(), "active");
        let runtime_dir = state
            .ipc_runtime_dir()
            .expect("LocalIpcServer must be active while vault is open");

        // Verify .cq-runtime token and socket exist with 0600 on Unix.
        let token_path = runtime_dir.join("ipc.token");
        assert!(token_path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "ipc.token must be owner-only 0600");
            let sock_path = runtime_dir.join("ipc.sock");
            let smode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(smode, 0o600, "ipc.sock must be owner-only 0600");
        }

        // Load isolated demo archive first to verify Ping NEVER exposes demo scopes to extension.
        state.load_demo_archive().expect("load demo");

        // Helper: send a batch of requests through the real `cq_native_host::relay_stdio_session`.
        let run_relay = |reqs: &[IpcRequest]| -> Vec<IpcResponse> {
            let mut in_buf = Vec::new();
            for r in reqs {
                write_wire_frame(&mut in_buf, r).expect("encode req frame");
            }
            let mut reader = Cursor::new(in_buf);
            let mut out_buf = Vec::new();
            cq_native_host::relay_stdio_session(&mut reader, &mut out_buf, &runtime_dir)
                .expect("relay session");
            let mut out_reader = Cursor::new(out_buf);
            let mut resps = Vec::new();
            while let Some(resp) =
                read_json_frame::<_, IpcResponse>(&mut out_reader).expect("decode resp frame")
            {
                resps.push(resp);
            }
            resps
        };

        // 1. Ping excludes demo scopes; CreateDefaultScope requires user_confirmed=true.
        let step1 = run_relay(&[
            IpcRequest::Ping,
            IpcRequest::CreateDefaultScope {
                platform: "chatgpt".into(),
                display_name: "未确认空间".into(),
                user_confirmed: false,
            },
            IpcRequest::CreateDefaultScope {
                platform: "chatgpt".into(),
                display_name: "ChatGPT（浏览器保存）".into(),
                user_confirmed: true,
            },
        ]);
        assert_eq!(step1.len(), 3);
        match &step1[0] {
            IpcResponse::Pong {
                protocol_version,
                vault_ready,
                scopes,
                ..
            } => {
                assert_eq!(*protocol_version, IPC_PROTOCOL_VERSION);
                assert!(*vault_ready);
                assert!(
                    scopes.is_empty(),
                    "demo scopes must not be returned by Ping"
                );
            }
            other => panic!("expected Pong, got {other:?}"),
        }
        match &step1[1] {
            IpcResponse::Error { code, .. } => assert_eq!(code, "confirmation_required"),
            other => panic!("expected confirmation_required, got {other:?}"),
        }
        let scope_id = match &step1[2] {
            IpcResponse::ScopeCreated { scope } => {
                assert_eq!(scope.platform, "chatgpt");
                assert_eq!(scope.display_name, "ChatGPT（浏览器保存）");
                scope.id.clone()
            }
            other => panic!("expected ScopeCreated, got {other:?}"),
        };

        // 2. Multi-chunk authenticated SaveWebCaptureChunk -> commits atomically -> searchable!
        let make_capture_bytes = |event_id: &str, body: &str| -> Vec<u8> {
            serde_json::to_vec(&serde_json::json!({
                "schema_version": "chatquarry-web-capture-v1",
                "event_id": event_id,
                "platform": "chatgpt",
                "adapter_id": "browser_ext_chatgpt_dom",
                "adapter_version": "0.1.0-exp",
                "captured_at_ms": 1_740_000_000_000i64,
                "page_url": "https://chatgpt.com/c/67b00000-0000-4000-8000-000000000001",
                "conversation": {
                    "native_id": "67b00000-0000-4000-8000-000000000001",
                    "title": "端到端中继通道测试",
                    "completeness": "partial",
                    "dom_signature_version": "chatgpt-dom-v1-synthetic",
                    "messages": [
                        {
                            "native_id": "ipc-m1",
                            "position": 0,
                            "role": "user",
                            "blocks": [{ "kind": "markdown", "body": "通过本地安全中继保存对话。" }]
                        },
                        {
                            "native_id": "ipc-m2",
                            "position": 1,
                            "role": "assistant",
                            "blocks": [{ "kind": "markdown", "body": body }]
                        }
                    ]
                },
                "diagnostics": {
                    "warning_codes": ["experimental_synthetic_dom_adapter"],
                    "skipped_attachment_count": 0
                }
            }))
            .expect("serialize ipc capture")
        };

        let ev1 = "10101010-1010-4010-8010-101010101010";
        let payload1 = make_capture_bytes(ev1, "中文两字词检索与校验均已落库生效。");
        let sha1 = sha256_hex(&payload1);
        let split1 = payload1.len() / 3;
        let split2 = (payload1.len() * 2) / 3;
        let chunks = [
            &payload1[..split1],
            &payload1[split1..split2],
            &payload1[split2..],
        ];

        let chunk_reqs: Vec<IpcRequest> = chunks
            .iter()
            .enumerate()
            .map(|(i, c)| IpcRequest::SaveWebCaptureChunk {
                event_id: ev1.into(),
                scope_id: scope_id.clone(),
                chunk_index: i as u32,
                chunk_total: 3,
                payload_sha256: sha1.clone(),
                chunk_base64: encode_base64(c),
            })
            .collect();

        let chunk_resps = run_relay(&chunk_reqs);
        assert_eq!(chunk_resps.len(), 3);
        assert!(matches!(
            chunk_resps[0],
            IpcResponse::ChunkAck {
                chunk_index: 0,
                chunk_total: 3,
                ..
            }
        ));
        assert!(matches!(
            chunk_resps[1],
            IpcResponse::ChunkAck {
                chunk_index: 1,
                chunk_total: 3,
                ..
            }
        ));
        match &chunk_resps[2] {
            IpcResponse::SaveCommitted { report } => {
                assert_eq!(report.status, "committed");
                assert_eq!(report.inserted_conversations, 1);
                assert_eq!(report.inserted_messages, 2);
            }
            other => panic!("expected SaveCommitted, got {other:?}"),
        }

        // Immediate Chinese 2-char search via Desktop AppState hits the browser-saved conversation!
        let found = state
            .search_archive(SearchQuery::simple("中继"))
            .expect("search 中继");
        assert_eq!(found.total_conversations, 1);

        // 3. Repeat save (new event_id, same content -> 0 dupes), duplicate event_id, tampered payload, tampered sha256.
        let ev2 = "20202020-2020-4020-8020-202020202020";
        let payload2 = make_capture_bytes(ev2, "中文两字词检索与校验均已落库生效。");
        let sha2 = sha256_hex(&payload2);
        let tampered_ev1 = make_capture_bytes(ev1, "被篡改的正文");
        let sha_tampered = sha256_hex(&tampered_ev1);

        let edge_resps = run_relay(&[
            IpcRequest::SaveWebCaptureChunk {
                event_id: ev2.into(),
                scope_id: scope_id.clone(),
                chunk_index: 0,
                chunk_total: 1,
                payload_sha256: sha2,
                chunk_base64: encode_base64(&payload2),
            },
            IpcRequest::SaveWebCaptureChunk {
                event_id: ev1.into(),
                scope_id: scope_id.clone(),
                chunk_index: 0,
                chunk_total: 1,
                payload_sha256: sha1.clone(),
                chunk_base64: encode_base64(&payload1),
            },
            IpcRequest::SaveWebCaptureChunk {
                event_id: ev1.into(),
                scope_id: scope_id.clone(),
                chunk_index: 0,
                chunk_total: 1,
                payload_sha256: sha_tampered,
                chunk_base64: encode_base64(&tampered_ev1),
            },
            IpcRequest::SaveWebCaptureChunk {
                event_id: "30303030-3030-4030-8030-303030303030".into(),
                scope_id: scope_id.clone(),
                chunk_index: 0,
                chunk_total: 1,
                payload_sha256: "0".repeat(64),
                chunk_base64: encode_base64(&payload2),
            },
        ]);
        assert_eq!(edge_resps.len(), 4);
        match &edge_resps[0] {
            IpcResponse::SaveCommitted { report } => {
                assert_eq!(report.status, "committed");
                assert_eq!(report.inserted_conversations, 0);
                assert_eq!(report.inserted_messages, 0);
            }
            other => panic!("expected deduped SaveCommitted, got {other:?}"),
        }
        match &edge_resps[1] {
            IpcResponse::SaveCommitted { report } => assert_eq!(report.status, "duplicate_event"),
            other => panic!("expected duplicate_event, got {other:?}"),
        }
        match &edge_resps[2] {
            IpcResponse::Error { code, .. } => assert_eq!(code, "event_id_payload_mismatch"),
            other => panic!("expected event_id_payload_mismatch, got {other:?}"),
        }
        match &edge_resps[3] {
            IpcResponse::Error { code, .. } => assert_eq!(code, "payload_checksum_mismatch"),
            other => panic!("expected payload_checksum_mismatch, got {other:?}"),
        }

        // 4. Direct client with WRONG session token MUST fail mutual HMAC handshake!
        let mut raw_stream = connect_desktop_ipc(&runtime_dir).expect("connect ipc");
        let wrong_token = [0xABu8; 32];
        assert!(
            client_handshake(&mut raw_stream, &wrong_token).is_err(),
            "wrong session token must be rejected by mutual HMAC handshake"
        );

        // Clear demo archive and shut down cleanly -> runtime artifacts must be removed & relay reports desktop_not_running.
        state.clear_demo_archive().expect("clear demo");
        state.shutdown();

        assert!(
            !token_path.exists(),
            "ipc.token must be removed on shutdown"
        );
        #[cfg(unix)]
        assert!(
            !runtime_dir.join("ipc.sock").exists(),
            "ipc.sock must be removed on shutdown"
        );

        let offline_resps = run_relay(&[IpcRequest::Ping]);
        assert_eq!(offline_resps.len(), 1);
        match &offline_resps[0] {
            IpcResponse::Error { code, .. } => assert_eq!(code, "desktop_not_running"),
            other => panic!("expected desktop_not_running after shutdown, got {other:?}"),
        }

        // 5. Reopen desktop AppState (simulating restart) -> browser-saved conversation persists and stays searchable!
        let reopened = AppState::open_at(vault_dir);
        let found_after_restart = reopened
            .search_archive(SearchQuery::simple("中继"))
            .expect("search after restart");
        assert_eq!(found_after_restart.total_conversations, 1);
        reopened.shutdown();
    }

    #[test]
    fn ext_b06_b07_b10_n08_ipc_concurrency_fast_shutdown_event_binding_and_chunk_cap() {
        use cq_protocol::{
            client_handshake, connect_desktop_ipc, encode_base64, read_json_frame,
            read_session_token, sha256_hex, write_wire_frame, IpcRequest, IpcResponse,
            MAX_RAW_CHUNK_BYTES,
        };
        use std::io::{Cursor, Write};
        use std::time::{Duration, Instant};

        let tmp = TempDir::new().expect("tempdir");
        let state = AppState::open_at(tmp.path().join("vault"));
        let runtime_dir = state.ipc_runtime_dir().expect("ipc active");
        let scope_a = state
            .create_account_scope("chatgpt", "并发测试空间A")
            .expect("scope a");
        let scope_b = state
            .create_account_scope("chatgpt", "并发测试空间B")
            .expect("scope b");

        let run_relay = |reqs: &[IpcRequest]| -> Vec<IpcResponse> {
            let mut in_buf = Vec::new();
            for r in reqs {
                write_wire_frame(&mut in_buf, r).expect("encode");
            }
            let mut reader = Cursor::new(in_buf);
            let mut out_buf = Vec::new();
            cq_native_host::relay_stdio_session(&mut reader, &mut out_buf, &runtime_dir)
                .expect("relay");
            let mut out_reader = Cursor::new(out_buf);
            let mut resps = Vec::new();
            while let Some(resp) = read_json_frame::<_, IpcResponse>(&mut out_reader).unwrap() {
                resps.push(resp);
            }
            resps
        };

        // 1. EXT-B06: Connect an authenticated client that sends a HALF frame header and stalls!
        let token = read_session_token(&runtime_dir).expect("read token");
        let mut stalled_client = connect_desktop_ipc(&runtime_dir).expect("connect stalled");
        client_handshake(&mut stalled_client, &token).expect("stalled handshake");
        stalled_client
            .write_all(&[0x10, 0x00])
            .expect("write half header");
        stalled_client.flush().expect("flush half header");

        // Second concurrent client MUST complete Ping + Save immediately without being blocked!
        let ev_shared = "c6000000-0000-4000-8000-000000000001";
        let payload = serde_json::to_vec(&serde_json::json!({
            "schema_version": "chatquarry-web-capture-v1",
            "event_id": ev_shared,
            "platform": "chatgpt",
            "adapter_id": "browser_ext_chatgpt",
            "adapter_version": "0.1.0-synthetic",
            "evidence": "synthetic_only",
            "captured_at_ms": 1_740_000_000_000i64,
            "page_url": "https://chatgpt.com/c/b06-conc-conv",
            "conversation": {
                "native_id": "b06-conc-conv",
                "title": "并发不阻塞与作用域隔离",
                "completeness": "partial",
                "dom_signature_version": "chatgpt-dom-v1",
                "messages": [
                    { "native_id": "c1", "position": 0, "role": "user", "blocks": [{ "kind": "markdown", "body": "测试并发请求" }] }
                ]
            }
        }))
        .unwrap();
        let sha = sha256_hex(&payload);

        let t0 = Instant::now();
        let resps = run_relay(&[
            IpcRequest::Ping,
            // EXT-B10: non-chatgpt default scope rejected
            IpcRequest::CreateDefaultScope {
                platform: "deepseek".into(),
                display_name: "DeepSeek".into(),
                user_confirmed: true,
            },
            // EXT-B07: mismatched outer vs inner event_id rejected
            IpcRequest::SaveWebCaptureChunk {
                event_id: "c6000000-0000-4000-8000-000000000099".into(),
                scope_id: scope_a.id.clone(),
                chunk_index: 0,
                chunk_total: 1,
                payload_sha256: sha.clone(),
                chunk_base64: encode_base64(&payload),
            },
            // EXT-N08: single chunk > 180 KiB raw rejected
            IpcRequest::SaveWebCaptureChunk {
                event_id: "c6000000-0000-4000-8000-000000000088".into(),
                scope_id: scope_a.id.clone(),
                chunk_index: 0,
                chunk_total: 1,
                payload_sha256: "a".repeat(64),
                chunk_base64: encode_base64(&vec![b'x'; MAX_RAW_CHUNK_BYTES + 1]),
            },
            // EXT-B07: same event_id across scope_a and scope_b both commit in their isolated scopes
            IpcRequest::SaveWebCaptureChunk {
                event_id: ev_shared.into(),
                scope_id: scope_a.id.clone(),
                chunk_index: 0,
                chunk_total: 1,
                payload_sha256: sha.clone(),
                chunk_base64: encode_base64(&payload),
            },
            IpcRequest::SaveWebCaptureChunk {
                event_id: ev_shared.into(),
                scope_id: scope_b.id.clone(),
                chunk_index: 0,
                chunk_total: 1,
                payload_sha256: sha,
                chunk_base64: encode_base64(&payload),
            },
        ]);
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "second client must not be blocked by stalled first client"
        );
        assert_eq!(resps.len(), 6);
        assert!(matches!(resps[0], IpcResponse::Pong { .. }));
        assert!(matches!(
            &resps[1],
            IpcResponse::Error { code, .. } if code == "unsupported_platform"
        ));
        assert!(matches!(
            &resps[2],
            IpcResponse::Error { code, .. } if code == "event_id_mismatch"
        ));
        assert!(matches!(
            &resps[3],
            IpcResponse::Error { code, .. } if code == "security_limit_exceeded"
        ));
        assert!(matches!(
            &resps[4],
            IpcResponse::SaveCommitted { report } if report.status == "committed" && report.scope_id == scope_a.id
        ));
        assert!(matches!(
            &resps[5],
            IpcResponse::SaveCommitted { report } if report.status == "committed" && report.scope_id == scope_b.id
        ));

        // 2. EXT-B06: Shutdown MUST complete rapidly (< 2s) even while stalled_client stays connected!
        let shut_t0 = Instant::now();
        state.shutdown();
        assert!(
            shut_t0.elapsed() < Duration::from_secs(2),
            "shutdown must not hang on stalled IPC client"
        );
        drop(stalled_client);
    }
}
