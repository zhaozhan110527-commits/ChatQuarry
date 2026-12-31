# Changelog

All notable changes to ChatQuarry will be documented in this file.  
Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.1.0-alpha.0] - Unreleased (Technical Preview)

> **Experimental Notice:** Built-in platform archive parsers are **experimental**. ChatGPT was verified against a real official export on 2026-12-31 (267 conversations / 28,508 messages; re-import dedupe and Chinese search passed; `status=experimental`, `evidence=real_export_verified`, `real_export_verified=true`); DeepSeek and Claude remain **tested with synthetic fixtures only** (`status=experimental`, `evidence=synthetic_only`, `real_export_verified=false`). DeepSeek/Claude real-export verification, ChatGPT two-period incremental (S4) verification, signed/notarized installers, and Windows host QA are pending before general release.

### Added
- **Core Local Archive Engine (`crates/cq-core`):**
  - Frozen SQLite Schema v1 (`migrations/0001_init.sql`) with forward-version guard, structural index verification, foreign keys, single-writer file lock (`vault.lock`), and owner-only Unix permissions.
  - Logical account-scope isolation (`account_scopes`) with external per-vault HMAC-SHA256 identity key store (`.cq-keys/`).
  - Canonical conversation tree preserving branches, siblings, revisions, content blocks, missing-attachment visibility, and explicit completeness / time-precision metadata.
- **Direct Usable & Experimental Import Pipeline:**
  - Universal **Manual Paste** archival (`fragment`, `qa`, `document`) and **TXT / Markdown** file imports without guessing roles or thread structure.
  - Experimental streaming ZIP/JSON adapters for **ChatGPT**, **DeepSeek**, and **Claude** verified against synthetic fixtures (`tests/fixtures/`), with two-phase preview/commit SHA-256 binding, batch rollback on interruption, idempotent re-import, older-export protection, and strict resource limits.
  - Isolated built-in three-platform synthetic demo archive (`is_demo=true`) with one-click removal.
- **Offline Full-Text Search & Desktop UI (`apps/desktop`):**
  - Bundled SQLite FTS5 search with CJK bigram support for Chinese two-character terms, mixed Chinese/English queries, code identifiers, exact phrases, platform/role/favorite/unknown-time filters, UTF-16 match highlighting, and bounded 1 MiB windowed message/block pagination.
  - Tauri v2 + React 19 + TypeScript desktop UI with bilingual interface (`zh-CN` / `en`), strict WebView CSP, minimal `core:default` capability, safe Markdown rendering, and validated external URL opening.
- **Export, Deletion & Verified Backup/Restore:**
  - Single-conversation **Markdown** and **Obsidian Markdown** export with branch selection when active leaf is ambiguous, CommonMark container-aware remote image neutralization, raw HTML escaping, and safe atomic filename generation.
  - Single-conversation permanent deletion with FTS5 `secure-delete=1` + `optimize` cleanup, WAL checkpoint, and opt-in re-import blocking (`deletion_markers`) for reliable native IDs.
  - Consistent manual plaintext ZIP backup (`VACUUM INTO` snapshot + `manifest.json` + SHA-256, excluding `.cq-keys/`), two-phase restore preview with deletion-marker/scope carryover and conflict fail-closed checks, automatic pre-restore ZIP snapshot in sibling `.cq-pre-restore-backups/`, atomic swap, and phase-aware startup crash recovery.
  - Explicit plaintext vault and backup warnings in UI and documentation.
- **Release Readiness & CI:**
  - Production Tauri `custom-protocol` feature embedding `apps/desktop/dist/` for offline desktop release binaries while preserving Vite HMR in dev mode.
  - Bilingual documentation (`README.md`, `README.zh-CN.md`, `PRIVACY.md`, `SECURITY.md`, `docs/`), Apache-2.0 `LICENSE`, dual-OS GitHub Actions CI (`.github/workflows/ci.yml`), explicit public file manifest & pinned synthetic fixture ZIP hashes, and verification/hygiene/negative-gate/build/public-staging scripts (`scripts/`).

- Unsigned macOS arm64 / Windows x64 installer builds via `.github/workflows/release.yml` (tag or manual trigger). / 新增未签名 macOS arm64 / Windows x64 安装包构建。

- ChatGPT real-export verification (2026-12-31): one user-authorized official export (267 conversations / 28,508 messages) imported successfully, same-export re-import added 0, Chinese search passed, only warning `empty_message_content`; ChatGPT disclosure updated to `evidence=real_export_verified`, `real_export_verified=true`. DeepSeek/Claude unchanged (`synthetic_only`). / ChatGPT 真实导出验证（2026-12-31）：267 条对话 / 28,508 条消息导入成功，重复导入 0 新增，中文搜索通过，唯一警告 `empty_message_content`；ChatGPT 披露更新为 `evidence=real_export_verified`、`real_export_verified=true`；DeepSeek/Claude 保持合成样本状态。

### Fixed
- Code-identifier sub-segment search: `search_archive` now hits inside `cq_core::search_archive` (tokenizer `cq-tok-v3`, index rebuilds on upgrade). / 代码标识符子段搜索：`search_archive` 可命中 `cq_core::search_archive`。
- Demo deletion markers survive clearing the demo archive, so a deleted demo conversation no longer resurrects after clear + reload. / 演示删除标记在清除演示后保留，已删演示会话重载后不再复活。
- Release installer builds: Windows MSI uses numeric WiX version `0.1.0.0` (MSI rejects the `alpha` pre-release identifier in `0.1.0-alpha.0`; app version unchanged), and the macOS release job uses the `macos-15` runner (`macos-14` was retired by GitHub). / 安装包构建：Windows MSI 使用数字 WiX 版本 `0.1.0.0`（MSI 不接受 `0.1.0-alpha.0` 的 alpha 标识，应用版本不变），macOS 发布任务改用 `macos-15` runner（`macos-14` 已被 GitHub 退役）。

### Known Limitations
- DeepSeek and Claude official exports have **not yet been verified against real user exports**; ChatGPT was verified against one real official export on 2026-12-31, but two-period incremental updates (S4) remain unverified.
- Local vault and backup files are stored in **plaintext** (no database encryption yet).
- Unsigned source technical preview; Windows host QA, clean macOS install/WebView click QA, and real Obsidian client testing have not yet been executed.
- Browser extension, directory watching, local Agent logs, CLI/MCP, multi-vault, and sync are deferred to subsequent releases.
