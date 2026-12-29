# ChatQuarry

> **All your AI conversations. One local, searchable archive.**  
> [简体中文](README.zh-CN.md) · [Compatibility Matrix](docs/COMPATIBILITY_MATRIX.md) · [Build & Test](docs/BUILD_AND_TEST.md) · [Privacy](PRIVACY.md) · [Security](SECURITY.md)

Unsigned installer builds include `INSTALL-unsigned.txt` with first-launch steps for macOS Gatekeeper / Windows SmartScreen and SHA-256 verification.

**Status:** `v0.1.0-alpha.0` Technical Preview (unsigned source preview — not yet signed or notarized for general end-user distribution).

> [!IMPORTANT]
> **Experimental import · Tested with synthetic fixtures only. Real platform exports have not been verified.**  
> Machine status for built-in ChatGPT, DeepSeek, and Claude parsers: `status=experimental`, `evidence=synthetic_only`, `real_export_verified=false`.  
> Manual paste and local TXT/Markdown file imports are directly usable today without any platform export package.

---

## Why ChatQuarry

ChatQuarry is a local-first, open-source desktop archive built with **Tauri 2 + React + TypeScript + Rust (`cq-core`) + bundled SQLite FTS5**. It is designed around long-term data ownership rather than a fragile single-platform viewer:

- **Cross-Platform Archive Architecture:** Unified canonical data model (conversation tree, content blocks as source of truth, separated branches and revisions, explicit completeness metadata) with pluggable platform adapters for **ChatGPT**, **DeepSeek**, and **Claude** (currently verified against synthetic fixtures only) plus universal **Manual Paste** (`fragment` / `qa` / `document`) and **TXT/Markdown** file imports.
- **Strict Account-Scope Isolation:** Separate logical account spaces per platform (`account_scopes`) with per-vault external HMAC-SHA256 identity tags (`.cq-keys/`). Identical conversation IDs or text across different accounts never merge silently, and built-in demo records (`is_demo=true`) stay isolated and can be removed in one click without touching personal data.
- **Chinese & Mixed-Language Local Search:** Offline SQLite FTS5 search with CJK bigram support for Chinese two-character terms, mixed Chinese/English queries, code identifiers, exact phrases, platform/role/favorite/unknown-time filters, conversation grouping, UTF-16 match highlighting, and windowed message loading.
- **Verified Backup, Restore & Safe Markdown Export:** One-click consistent plaintext ZIP backup (`VACUUM INTO` snapshot + `manifest.json` + SHA-256, excluding `.cq-keys/`), two-phase restore preview with automatic pre-restore backup in sibling `.cq-pre-restore-backups/` and atomic swap recovery, single-conversation **Markdown** and **Obsidian Markdown** export with remote image neutralization and raw HTML escaping, and single-conversation deletion with opt-in re-import blocking for reliable native IDs.
- **Hard Security Boundaries:** Single-writer vault lock, strict WebView CSP and minimal Tauri `core:default` capability (frontend never touches SQLite, filesystem, or shell directly), streaming ZIP/JSON resource limits, zero default telemetry or outbound network requests, and redacted error/log handling.

---

## Platform & Capability Matrix (`v0.1.0-alpha.0`)

Per our strict honesty policy, no single checkmark represents full support. See [docs/COMPATIBILITY_MATRIX.md](docs/COMPATIBILITY_MATRIX.md) for full S0–S6 criteria.

| Source / Platform | Support Level | Manual Save | Experimental Parser | Real Official Export | Incremental / Re-import | Auto-Capture | Branch Preservation | Attachments | Status / Evidence |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **Manual Paste** (`fragment` / `qa` / `document`) | Usable | Supported | N/A | N/A | Preserves duplicates conservatively | Not planned | Single linear / fragment | Text only | `real_usable` (verified) |
| **TXT / Markdown Files** | Usable | Supported (drag/pick) | N/A | N/A | Retry dedupe on identical source | Not planned | Single document | Text only | `real_usable` (verified) |
| **ChatGPT** (`chatgpt`) | S2 (portal documented) | Supported | Synthetic tested | **Not verified** | Synthetic tested only | Out of scope (v0.1) | Synthetic tested (tree/siblings) | Reference & missing notice | `status=experimental`, `evidence=synthetic_only`, `real_export_verified=false` |
| **DeepSeek** (`deepseek`) | S2 (portal documented) | Supported | Synthetic tested | **Not verified** | Synthetic tested only | Out of scope (v0.1) | Synthetic tested (siblings/revisions) | Reference & missing notice | `status=experimental`, `evidence=synthetic_only`, `real_export_verified=false` |
| **Claude** (`claude`) | S2 (portal documented) | Supported | Synthetic tested | **Not verified** | Synthetic tested only | Out of scope (v0.1) | Synthetic tested (tree/artifacts) | Reference & missing notice | `status=experimental`, `evidence=synthetic_only`, `real_export_verified=false` |

- **Synthetic fixture testing does NOT raise a platform to S3 or S4.** S3 requires verified real user-authorized export packages; S4 requires verified two-period incremental real exports.
- **Built-in Demo Archive:** Marked `is_demo=true`, contains synthetic ChatGPT/DeepSeek/Claude sample records, is logically separated from personal scopes, and can be cleared independently.

---

## System, Packaging & Signing Status

| Platform | Source Build & Automated Tests | Installer Package | Code Signing / Notarization | Verification Status |
| --- | --- | --- | --- | --- |
| **macOS (Apple Silicon / arm64)** | Rust 65/65 + Frontend 9/9 + Vite/Cargo build verified locally | Source build only in repo (not pre-published) | **Unsigned** (technical preview) | Source & tests verified; clean install / WebView click QA pending |
| **Windows 11 (x64)** | Shared codebase + GitHub Actions CI configured | Not yet verified on Windows host | **Unsigned** (technical preview) | **Not yet verified on real Windows machine** |
| **macOS (Intel) / Linux** | Not targeted for v0.1 | Not built | N/A | Planned for v0.2+ |

> [!WARNING]
> **Plaintext Local Database & Backup Disclosure:** In `v0.1.0-alpha.0`, the local SQLite database (`archive.sqlite3`) and manual backup snapshots are stored in **plaintext** (protected by OS user-only permissions where supported, not database encryption). Keep your vault and backups private, rely on OS full-disk encryption (FileVault / BitLocker), and never upload vaults or backups to public locations. See [PRIVACY.md](PRIVACY.md) and [docs/DATA_AND_BACKUP.md](docs/DATA_AND_BACKUP.md).

---

## Architecture Overview

```text
apps/desktop/                 Thin Tauri v2 + React 19 + TypeScript desktop UI
  src/                        UI components, i18n (zh-CN / en), safety utilities
  src-tauri/                  Allowlisted typed IPC commands; owns single-writer AppState
crates/cq-core/               Platform-agnostic Rust core engine
  src/storage.rs              Schema v1, migrations, single-writer lock, .cq-keys HMAC store
  src/adapters/               Manual, ChatGPT, DeepSeek, Claude parsers (synthetic-verified)
  src/ingest.rs               Preview/commit pipeline, streaming ZIP/JSON limits, batch rollback
  src/search.rs               Bundled SQLite FTS5 + CJK bigram index, UTF-16 highlights
  src/export.rs               Safe Markdown & Obsidian Markdown export (remote images neutralized)
  src/backup.rs               Consistent snapshot backup, two-phase restore preview & rollback
migrations/0001_init.sql      Frozen Schema v1 baseline
tests/fixtures/               Synthetic-only test fixtures (zero real user data)
scripts/                      MSRV check, verification, release hygiene, build & staging scripts
```

---

## Quick Start (Build from Source)

### Prerequisites

- **Rust:** `1.101` or newer (matching `rust-version = "1.101"` in `Cargo.toml`)
- **Node.js:** `22+` (tested locally on `24.x`) and **pnpm:** `12.x` (`packageManager: pnpm@12.31.0`)
- Platform prerequisites required by [Tauri v2](https://v2.tauri.app/start/prerequisites/) (Xcode Command Line Tools on macOS; WebView2 + MSVC Build Tools on Windows)

### Verify, Build & Launch Locally

```bash
# 1. Install frontend dependencies
pnpm install --frozen-lockfile

# 2. Run full verification (Rust fmt, clippy, 65 tests, build, MSRV, frontend tests & build, hygiene & negative gates)
bash scripts/verify-all.sh

# 3. Build and launch the offline production desktop binary (embeds apps/desktop/dist, no Vite server required)
pnpm build:desktop
cargo build -p chatquarry-desktop --release --features custom-protocol --locked
./target/release/chatquarry-desktop
# Windows: .\target\release\chatquarry-desktop.exe
```

To launch against an isolated QA vault in debug mode without running a Vite dev server:

```bash
pnpm build:desktop
CHATQUARRY_VAULT_DIR=/tmp/chatquarry-qa-vault cargo run -p chatquarry-desktop --features custom-protocol --locked
```

For two-terminal HMR development (Vite + Rust host) or `cargo tauri dev`, plus `SHA256SUMS.txt` verification and public source staging, see [docs/BUILD_AND_TEST.md](docs/BUILD_AND_TEST.md).

---

## Security & Privacy Highlights

- **Zero Default Egress:** No telemetry, no analytics, no automatic update checks, no remote image fetching during rendering or export.
- **Strict WebView Sandbox:** CSP `default-src 'none'; script-src 'self'; ...`, capability restricted to `core:default`, external URLs require explicit user confirmation and strict `http:`/`https:` validation without embedded credentials.
- **Bounded Streaming Ingestion:** Default caps of `50,000` ZIP entries, `2 GiB` uncompressed total, `100x` compression ratio, `128` JSON nesting depth, `8 MiB` per block, `64 MiB` per conversation, and `16 KiB` inline base64.
- **Safe Markdown Export:** Active raw HTML is escaped; all inline, reference, and shortcut remote images outside genuine CommonMark code fences/spans are replaced with static offline placeholders; filenames are NFC-normalized, length-capped to `160` UTF-8 bytes, Windows-reserved-name safe, and created atomically without overwriting existing files.
- **Honest Deletion:** Deleting a conversation removes its database records, purges FTS5 entries with `secure-delete=1` and `optimize`, and checkpoints WAL, but **cannot guarantee physical storage media-level erasure** on modern SSD/APFS/NTFS filesystems.

---

## Documentation

- [简体中文 README](README.zh-CN.md)
- [Platform & OS Compatibility Matrix](docs/COMPATIBILITY_MATRIX.md)
- [Build, Test & Packaging Guide](docs/BUILD_AND_TEST.md)
- [Data Import & Official Export Guide](docs/EXPORT_GUIDES.md)
- [Local Storage, Deletion & Backup/Restore Guide](docs/DATA_AND_BACKUP.md)
- [Known Limitations & Roadmap](docs/KNOWN_LIMITATIONS.md)
- [Privacy Policy](PRIVACY.md)
- [Security Policy](SECURITY.md)
- [Changelog](CHANGELOG.md)

---

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
