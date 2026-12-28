# Privacy Policy / 隐私说明

**Applies to:** ChatQuarry `v0.1.0-alpha.0` (Desktop Local Archive)

---

## 1. Local-First Promise (Default Behavior)

ChatQuarry is designed so that your archived conversations stay strictly on your own device:

- **Zero Default Network Egress:** ChatQuarry does not run a cloud backend, does not phone home, does not send telemetry or crash reports, and does not perform automatic background update checks.
- **Offline Search & Rendering:** Full-text indexing, querying, message viewing, Markdown export, deletion, and backup/restore all run locally in the bundled Rust engine (`cq-core`) and SQLite FTS5.
- **No Remote Resource Fetching:** Markdown rendering in the desktop UI and Markdown/Obsidian exports never load remote images, scripts, stylesheets, or tracking pixels. Remote image syntax in exported prose is replaced with static offline placeholders.
- **Explicit External Links Only:** Opening a conversation's original source URL happens only when you explicitly click the action and only after strict `http://` / `https://` validation (blocking embedded credentials, `javascript:`, `data:`, `file:`, and control characters).
- **No Credential or System Harvesting:** ChatQuarry never reads browser cookies, login tokens, background clipboard contents, arbitrary disk directories, or undocumented platform APIs.

---

## 2. Where Your Data Is Stored

By default, ChatQuarry stores its archive in the operating system's local application data directory (outside cloud-sync folders such as iCloud Drive or OneDrive):

| OS | Default Vault Directory | External Identity Key Directory | Automatic Pre-Restore Backup Directory |
| --- | --- | --- | --- |
| **macOS** | `~/Library/Application Support/ChatQuarry/vault/` | `~/Library/Application Support/ChatQuarry/.cq-keys/` | `~/Library/Application Support/ChatQuarry/.cq-pre-restore-backups/` |
| **Windows** | `%LOCALAPPDATA%\ChatQuarry\vault\` | `%LOCALAPPDATA%\ChatQuarry\.cq-keys\` | `%LOCALAPPDATA%\ChatQuarry\.cq-pre-restore-backups\` |
| **Linux** *(unverified in v0.1)* | `~/.local/share/chatquarry/vault/` | `~/.local/share/chatquarry/.cq-keys/` | `~/.local/share/chatquarry/.cq-pre-restore-backups/` |

Inside `vault/`:
- `archive.sqlite3` — main SQLite database containing conversations, messages, content blocks, revisions, FTS5 search index, account scopes, and deletion markers.
- `archive.sqlite3-wal` / `archive.sqlite3-shm` — temporary SQLite WAL files while open.
- `vault.lock` — single-writer process lock file.

Inside `.cq-keys/`:
- Per-vault 256-bit random HMAC key (`vault-<vault_id>.key`) used solely to compute keyed HMAC-SHA256 account identity tags (`account_scopes.account_tag`) and deletion markers (`deletion_markers.tag`) without storing raw platform emails or native IDs in plaintext.
- Kept **outside** `vault/` and **never bundled** into plaintext backup ZIP packages.

Inside `.cq-pre-restore-backups/`:
- Automatic plaintext backup ZIP files (`pre-restore-*.zip`, each containing `manifest.json` + `archive.sqlite3`) created by the desktop app immediately before executing a vault restore.
- Retained on disk after restore (the exact path is displayed in the restore completion report) and may contain sensitive pre-restore conversations; delete old pre-restore ZIPs manually once you confirm the restore succeeded.

---

## 3. Plaintext Storage & Backup Disclosure

> [!WARNING]
> In `v0.1.0-alpha.0`, the local SQLite vault (`archive.sqlite3`), manual backup ZIP packages (`chatquarry-backup-*.zip` containing `manifest.json` + `archive.sqlite3`), and automatic pre-restore backup ZIPs (`.cq-pre-restore-backups/pre-restore-*.zip`) are all stored in **plaintext** (not encrypted with SQLCipher or a user passphrase).

- On Unix-like systems (macOS), ChatQuarry enforces owner-only permissions (`0700` on directories, `0600` on database, key, and backup ZIP files).
- You should enable operating-system full-disk encryption (macOS FileVault or Windows BitLocker) and store backup ZIP files in a private, access-controlled location.
- Never upload your `vault/` folder, backup `.zip` packages, `.cq-pre-restore-backups/` folder, or `.cq-keys/` directory to public cloud storage or GitHub issues.

---

## 4. Deletion Semantics & Honest Limitations

When you permanently delete a conversation:

1. Its conversation, message, revision, and content-block rows are deleted inside a SQLite transaction.
2. Associated FTS5 full-text index rows are removed with `secure-delete=1` followed by FTS `optimize`, and SQLite WAL is checkpointed (`TRUNCATE`) so deleted text is no longer searchable via SQLite or FTS5.
3. If you enable **re-import blocking** (for platforms with reliable native IDs), ChatQuarry stores a minimal `deletion_markers` entry (`platform`, `account_scope_id`, `native_conv_id`, timestamp) without conversation text, so re-importing an older archive does not resurrect that conversation. You can inspect and clear deletion markers at any time.
4. **No Media-Level Erasure Claim:** Because modern SSDs, flash wear-leveling, APFS/NTFS snapshots, and OS backups retain historical disk blocks outside application control, ChatQuarry **does not claim physical media-level wiping**.
5. **User-Controlled Exports & Backups:** Files you manually export (Markdown), manually back up (`.zip` backup packages), or retain in `.cq-pre-restore-backups/` live outside the active vault and are not automatically modified when you delete a conversation in the app.

---

## 5. Logs, Diagnostics & Bug Reports

- Error payloads returned across IPC are structured, sanitized error codes and safe technical contexts.
- ChatQuarry never logs conversation text, titles, search queries, user emails, cookies/tokens, attachment payloads, or full personal filesystem paths by default.
- When opening a GitHub Issue or PR, **never attach real conversation exports, real SQLite vaults, keys, tokens, or screenshots containing personal accounts**. Use minimal synthetic fixtures instead.
