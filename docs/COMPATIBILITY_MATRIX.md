# Platform & OS Compatibility Matrix / 平台与系统支持矩阵

**Release:** `v0.1.0-alpha.0` (Technical Preview)  
**Last Verified (Automated Suite):** `2026-12-28`  
**Real Export Verification:** ChatGPT `2026-12-31` (see below); DeepSeek / Claude pending

> [!IMPORTANT]
> **中文：** 实验性导入 · ChatGPT 已通过真实官方导出验证（2026-12-31）；DeepSeek 与 Claude 仅经合成样本测试，尚未验证真实导出文件。  
> **English:** Experimental import · ChatGPT verified against a real official export (2026-12-31); DeepSeek and Claude tested with synthetic fixtures only, real exports not yet verified.  
> **Machine Fields (ChatGPT):** `status=experimental`, `evidence=real_export_verified`, `real_export_verified=true`  
> **Machine Fields (DeepSeek / Claude):** `status=experimental`, `evidence=synthetic_only`, `real_export_verified=false`

---

## 1. Support Level Definitions (S0–S6)

ChatQuarry never uses a single generic checkmark to imply full support. Each platform is graded strictly on verified evidence:

| Level | Definition |
| --- | --- |
| **S0** | Candidate platform; not yet verified |
| **S1** | Supports manual paste or generic TXT/Markdown import |
| **S2** | Official export portal / documentation verified |
| **S3** | Dedicated adapter verified against **real, user-authorized** export samples (counts, content, branches, missing items) |
| **S4** | Incremental updates verified against **two-period real** exports from the same account (additions, edits, re-import idempotence, older-export protection) |
| **S5** | Compliant automated archiving verified (out of scope for v0.1) |
| **S6** | Stable support across ongoing format regressions |

**Rule:** Passing synthetic fixture tests does **not** promote a platform to S3 or S4.

---

## 2. Platform Capability Matrix (`v0.1.0-alpha.0`)

| Source / Platform | Provider ID | Level | Manual Save | Experimental Parser | Real Historical Export | Incremental / Re-import | Auto-Capture | Branch Preservation | Attachments | Verification Evidence |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **Manual Paste** (`fragment` / `qa` / `document`) | `manual` | Usable | Supported | N/A | N/A | Conservatively preserved (never merges identical pastes) | Out of scope | Single linear / fragment | Text only | Verified (`cq-core` + desktop IPC tests) |
| **TXT / Markdown Files** | User-selected | Usable | Supported | N/A | N/A | Same-source retry dedupe; BOM stripping | Out of scope | Single document | Text only | Verified (`cq-core` + desktop IPC tests) |
| **ChatGPT** | `chatgpt` | **S2** (real export verified; S3 branch/missing-item audit pending) | Supported | Synthetic tested (`tests/fixtures/chatgpt/`) + real export verified 2026-12-31 | **Verified 2026-12-31** (`real_export_verified=true`): official export shards `conversations-000/001/002.json`, 267 conversations / 28,508 messages imported, only warning `empty_message_content` | Same-export re-import verified on real data (0 added, all skipped); synthetic 10x/incremental/older-protection tested; **two-period real incremental (S4) not verified** | Out of scope (v0.1) | Synthetic tested (tree, siblings, revisions); real branch audit pending | Metadata reference + missing-attachment notice | `status=experimental`, `evidence=real_export_verified`, `real_export_verified=true` |
| **DeepSeek** | `deepseek` | **S2** | Supported | Synthetic tested (`tests/fixtures/deepseek/`) | **Not verified** (`real_export_verified=false`) | Synthetic tested only (10x re-import, incremental, older protection) | Out of scope (v0.1) | Synthetic tested (siblings, revisions, visible thinking block) | Metadata reference + missing-attachment notice | `status=experimental`, `evidence=synthetic_only`, `real_export_verified=false` |
| **Claude** | `claude` | **S2** | Supported | Synthetic tested (`tests/fixtures/claude/`) | **Not verified** (`real_export_verified=false`) | Synthetic tested only (10x re-import, incremental, older protection) | Out of scope (v0.1) | Synthetic tested (tree, artifacts, partial export) | Metadata reference + missing-attachment notice | `status=experimental`, `evidence=synthetic_only`, `real_export_verified=false` |

### Built-in Demo Archive Isolation
- Loaded explicitly via the UI demo action, tagged `is_demo=true`.
- Uses only synthetic ChatGPT, DeepSeek, and Claude fixtures (`tests/fixtures/`).
- Isolated from personal `account_scopes` and removable in one click without affecting user data.
- User-selected files are never automatically tagged as demo or synthetic data.

---

## 3. Operating System, Packaging & Signing Matrix

| OS / Architecture | Source Build | Automated Tests | Prebuilt Installer | Code Signing / Notarization | Current Status |
| --- | --- | --- | --- | --- | --- |
| **macOS Apple Silicon (`arm64`)** | Verified locally (`cargo build --workspace --locked --offline` + `pnpm build:desktop`) | Rust 65/65 + Frontend 9/9 + MSRV passed locally | Not pre-published (source preview only) | **Unsigned** (no Apple Developer ID / notarization yet) | Source & tests verified; clean install & interactive WebView QA pending |
| **Windows 11 (`x64`)** | Shared codebase; configured in `.github/workflows/ci.yml` | Pending GitHub Actions / Windows host run | Not pre-published | **Unsigned** (no Authenticode signature yet) | **Not yet verified on Windows** |
| **macOS Intel (`x86_64`)** | Not verified | Not verified | Not built | N/A | Deferred to v0.2+ |
| **Linux (Ubuntu / Fedora)** | Not verified | Not verified | Not built | N/A | Deferred to v0.2+ |

---

## 4. Promotion Checklist (S2 → S3 / S4)

ChatGPT real-export verification (2026-12-31) covered import counts, same-export re-import dedupe, and Chinese full-text search on one user-authorized official export; it does **not** by itself complete the S3 branch/missing-item audit or any S4 two-period check. Before promoting any platform further (ChatGPT to S3/S4, DeepSeek or Claude beyond `experimental / synthetic_only`):

1. **S3 Verification:** Independently test a user-authorized real export package locally (never committed to git or uploaded to CI), confirming conversation counts, visible messages, branches/siblings, missing-attachment notices, and account-scope isolation.
2. **S4 Verification:** Test two real export packages from the same account across time, verifying new messages, edits/revisions, 10x idempotent re-import (0 spurious additions), and older-export protection.
3. Update both code metadata (`ExperimentalDisclosure`) and this matrix with the exact verification date, adapter version, and known limitations.
