# Security Policy / 安全说明

## 1. Security Model & Implemented Boundaries (`v0.1.0-alpha.0`)

ChatQuarry treats all imported files, conversation bodies, Markdown/HTML payloads, and backup archives as **untrusted input**.

### Desktop & WebView Isolation
- **Thin UI Shell:** All database reads, writes, file parsing, exports, and backups execute exclusively inside the Rust backend (`cq-core` via `apps/desktop/src-tauri`).
- **Single-Writer Lock:** `vault.lock` prevents concurrent writers from corrupting the SQLite database. Unrelated non-empty directories are rejected without creating files or changing directory permissions.
- **Minimal Tauri Capability:** `apps/desktop/src-tauri/capabilities/default.json` grants only `core:default`. The WebView has no direct filesystem, shell, SQLite, or arbitrary network permissions.
- **Strict Content Security Policy (CSP):** `default-src 'none'; script-src 'self'; style-src 'self'; connect-src ipc: http://ipc.localhost; img-src 'self' data:; font-src 'self'; object-src 'none'; frame-src 'none'; base-uri 'none'; form-action 'none'`.
- **External URL Allowlist:** Only user-initiated clicks on strictly validated `http://` or `https://` URLs (without embedded credentials, control characters, or unsafe schemes) may be handed to the OS browser.

### Ingestion & Preview-to-Commit Integrity
- **Cryptographic Preview Binding:** `preview_import_file` binds a SHA-256 digest of the inspected file bytes to a single-use staging handle; if the file changes or is replaced before `commit_import_file`, commit is rejected with `SourceFileChanged` before any DB write.
- **Streaming Resource Bounds (`IngestLimits::default()`):**
  - Max ZIP entries: `50,000`
  - Max total uncompressed bytes: `2 GiB`
  - Max compression ratio: `100x`
  - Max JSON nesting depth: `128`
  - Max single content block: `8 MiB`
  - Max single conversation: `64 MiB`
  - Max inline base64 payload: `16 KiB`
- **Hostile Archive Defenses:** Path traversal (`../`), absolute paths, symlinks inside ZIP archives, invalid UTF-8, cyclic message trees, and mixed-root/multi-user archives are rejected fail-closed without partial corruption.
- **Account Isolation & External Key:** Strong account identity tags use keyed HMAC-SHA256 backed by a per-vault 256-bit key stored outside the vault in `.cq-keys/`. If the key is unavailable, key-dependent operations fail closed rather than silently falling back to weaker unkeyed hashes.

### Offline Export, Backup & Restore Defenses
- **Markdown Sanitization:** CommonMark container-aware block tracking neutralizes all inline, reference, and shortcut remote images outside genuine fenced code blocks and inline code spans, strips unsafe link protocols (`javascript:`, `data:`, `file:`), and escapes active raw HTML (`<img`, `<script`, `<svg`, etc.).
- **Safe File Paths:** Export filenames are NFC-normalized, stripped of control/BiDi/illegal characters, guarded against Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`9`, `LPT1`–`9`), bounded to `160` UTF-8 bytes, and created atomically without overwriting existing files or following symlinks.
- **Vault & Key Directory Protection:** Exports, backups, and pre-restore snapshots are rejected (using canonical path and Unix `(dev, ino)` identity checks) if targeted inside the active vault directory or external `.cq-keys` directory.
- **Atomic Restore with Phase-Aware Recovery:** Plaintext backup ZIPs (`manifest.json` + `VACUUM INTO` `archive.sqlite3`) are unpacked and validated read-only in isolation (`schema_version`, `PRAGMA integrity_check`, structure, SHA-256, and `deletion_markers` carryover/conflict checks) before swapping. Desktop restores write an automatic pre-restore ZIP to sibling `.cq-pre-restore-backups/` (retained on disk until removed by the user), WAL busy/checkpoint failures abort cleanly, and startup crash recovery selects the valid Schema v1 database according to the interrupted swap stage (restoring `archive.sqlite3.rollback-prev` if interrupted before the new DB was placed or if the swapped DB is invalid, or keeping the verified restored `archive.sqlite3` if already placed).

---

## 2. Out-of-Scope / Known Security Limitations in `v0.1.0-alpha.0`

- **Plaintext At Rest:** Local SQLite databases and backup files are **not encrypted** in `v0.1.0-alpha.0`. Use OS full-disk encryption and private storage.
- **Unsigned Technical Preview:** Source builds and alpha binaries are **not yet code-signed or notarized** (macOS Gatekeeper / Windows SmartScreen warnings are expected until signed releases are verified).
- **No Media-Level Deletion:** Application-level SQLite/FTS5 deletion cannot overwrite physical SSD/APFS/NTFS wear-leveling blocks.

---

## 3. Supported Versions

| Version | Security Updates |
| --- | --- |
| `0.1.0-alpha.0` | Technical preview — fixes applied on main development branch |

---

## 4. Reporting a Vulnerability

**Please do not report security vulnerabilities in public GitHub Issues.**

1. Use GitHub's private **Security Advisory** ("Report a vulnerability") feature on the repository once published, or contact the repository maintainers through the private security contact listed in the repository settings.
2. Include:
   - Affected component (`cq-core`, `apps/desktop`, import adapter, export sanitizer, backup/restore, etc.)
   - Exact version / commit hash and OS
   - Minimal **synthetic** reproduction steps or test fixture (never submit real personal chat histories, real databases, keys, cookies, or API tokens)
   - Expected vs. actual security impact
3. We aim to acknowledge reports promptly and coordinate a fix and disclosure timeline before publishing details.
