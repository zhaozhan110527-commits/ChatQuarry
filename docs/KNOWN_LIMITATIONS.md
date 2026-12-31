# Known Limitations & Roadmap / 已知限制与后续路线图

**Applies to:** `v0.1.0-alpha.0` (Technical Preview)

---

## 1. Current Known Limitations (`v0.1.0-alpha.0`)

### Platform Verification
- **Platform Verification Scope:** The ChatGPT parser was verified against one user-authorized real official export on 2026-12-31 (267 conversations / 28,508 messages; re-import dedupe and Chinese search passed; only warning `empty_message_content`; `status=experimental`, `evidence=real_export_verified`, `real_export_verified=true`). Exports may still vary by export date, account tier, or region, and two-period incremental updates (S4) are not verified. DeepSeek and Claude parsers remain verified **only against synthetic fixtures** (`status=experimental`, `evidence=synthetic_only`, `real_export_verified=false`); their real exports have not yet been verified.
- **Attachments Not Archived Locally:** In v0.1, images and binary file attachments are recorded as metadata/missing references only; attachment binaries are not copied into the vault or indexed for OCR/PDF text.

### Packaging, OS & QA Status
- **Unsigned Technical Preview:** No Apple Developer ID signature/notarization or Windows Authenticode signature is included yet.
- **Unverified Environments:**
  - **Windows 11 x64:** Shared codebase and CI workflow exist, but real Windows host testing has not yet been performed.
  - **macOS clean install / WebView interactive QA:** Rust (65/65) and frontend (9/9) automated tests and builds pass locally on macOS arm64, but clean-environment GUI installation, IME input, screen-reader checks, and real Obsidian client rendering have not yet been executed.
  - **macOS Intel & Linux:** Not verified in v0.1.

### Storage, Security & Scale
- **Plaintext Local Database & Backups:** Neither `archive.sqlite3` nor backup snapshots are encrypted in v0.1; users must rely on OS permissions and full-disk encryption (FileVault / BitLocker).
- **No Media-Level Deletion:** SQLite/FTS5 deletion and WAL checkpointing remove searchable records from the database, but cannot overwrite historical SSD/APFS/NTFS blocks.
- **No 100K-Scale Benchmark Claim Yet:** Automated tests verify fixed-query accuracy, bounded streaming RSS, and 1 MiB response caps on controlled synthetic datasets. Full 100,000-message performance benchmarks have not yet been published and are not claimed for v0.1.
- **Single-Conversation Export Only:** v0.1 supports single-conversation Markdown and Obsidian Markdown export. Full multi-conversation CQAF JSON archive round-trip and batch export are deferred to v0.2+.
- **Third-Party Transitive License Audit Pending:** Direct dependencies use permissive licenses (MIT / Apache-2.0 / ISC / BSD) compatible with Apache-2.0; a complete automated transitive license notice audit should be completed before publishing signed public installers.

---

## 2. Explicitly Out of Scope (Never Planned)

ChatQuarry explicitly refuses to implement:
- Browser cookie or login token extraction
- Undocumented/private platform API scraping or bypassing anti-bot/access controls
- Background clipboard surveillance or arbitrary full-disk scanning
- Default telemetry, analytics, or silent cloud uploads
- Silent merging or silent deletion of conversations across accounts

---

## 3. Planned Roadmap (Post-v0.1)

- **v0.2–v0.3 (Verification & Core Enhancements):**
  - Real user-authorized export verification (S3/S4) for ChatGPT, DeepSeek, and Claude
  - Signed & notarized macOS/Windows installers and clean-host QA
  - Additional platforms (Gemini, Copilot, Kimi, Doubao, Qwen) and local Agent logs (Claude Code, Codex, Open WebUI)
  - Multi-file batch import, watched-folder incremental import, tags/folders/notes, full branch-switching UI, CQAF JSON export/re-import, and deterministic cross-AI handoff packs
  - Database/backup encryption evaluation and CLI tool
- **v0.4+ (Scale & Ecosystem):**
  - 100K–500K scale benchmarks, attachment archiving, optional offline local semantic search (strictly evaluated), read-only MCP Server, and multiple physical vaults
