# Local Storage, Deletion & Backup/Restore Guide / 本地存储、删除与备份恢复指南

---

## 1. Storage Layout & External Identity Key

ChatQuarry keeps its SQLite vault and per-vault HMAC identity key in **separate sibling directories** inside your OS local application data folder:

| OS | Vault Directory (`vault/`) | Identity Key Directory (`.cq-keys/`) | Automatic Pre-Restore Backup Directory (`.cq-pre-restore-backups/`) |
| --- | --- | --- | --- |
| **macOS** | `~/Library/Application Support/ChatQuarry/vault/` | `~/Library/Application Support/ChatQuarry/.cq-keys/` | `~/Library/Application Support/ChatQuarry/.cq-pre-restore-backups/` |
| **Windows** | `%LOCALAPPDATA%\ChatQuarry\vault\` | `%LOCALAPPDATA%\ChatQuarry\.cq-keys\` | `%LOCALAPPDATA%\ChatQuarry\.cq-pre-restore-backups\` |
| **Linux** *(unverified in v0.1)* | `~/.local/share/chatquarry/vault/` | `~/.local/share/chatquarry/.cq-keys/` | `~/.local/share/chatquarry/.cq-pre-restore-backups/` |

### Vault Contents
- `archive.sqlite3` — Canonical archive tables (`account_scopes`, `conversations`, `messages`, `message_revisions`, `content_blocks`, `import_runs`, `deletion_markers`, `schema_migrations`) and derived FTS5 index tables.
- `archive.sqlite3-wal` / `archive.sqlite3-shm` — Active SQLite WAL files.
- `vault.lock` — Exclusive single-writer process lock.

### Why `.cq-keys/` Is Outside `vault/`
- Strong account identity tags are computed via keyed `HMAC-SHA256` using a per-vault random 256-bit key in `.cq-keys/vault-<vault_id>.key`.
- Keeping the key outside `vault/` ensures plaintext SQLite backups do **not** carry the key file.
- If the key is missing or unavailable when opening a vault that relies on keyed tags, key-dependent identity operations fail closed and report `identity_key_available=false` in vault health rather than silently downgrading.

---

## 2. Plaintext Storage & Backup Warning

> [!WARNING]
> **English:** WARNING: This backup contains a plaintext SQLite conversation database without the external identity key. Store it privately with OS permissions or disk encryption and never upload it publicly.  
> **中文：** 警告：此备份包包含明文 SQLite 对话数据库，不含外置身份密钥；请妥善保管并依赖系统权限或磁盘加密，切勿上传至公开位置。

- Do **not** point exports, backups, or pre-restore snapshots inside the active `vault/` directory or `.cq-keys/` directory — ChatQuarry explicitly blocks this (via canonical path and Unix `(dev, ino)` checks) to prevent self-corruption.
- Enable macOS FileVault or Windows BitLocker for at-rest disk protection.

---

## 3. Deletion & Re-Import Blocking Semantics

When deleting a conversation in ChatQuarry:

1. **Preview first:** Shows platform, title, message count, and whether reliable native IDs exist for re-import blocking.
2. **Permanent removal:** Deletes conversation, message, revision, and content-block rows; deletes FTS5 rows with `secure-delete=1` and runs FTS `optimize`; checkpoints WAL (`TRUNCATE`).
3. **Optional re-import block (`deletion_markers`):**
   - Supported when the conversation has a reliable native platform conversation ID (`native_conv_id`).
   - Stores only minimal identifier metadata (no conversation text) so re-importing an older archive skips that deleted conversation.
   - For manual pastes or records without a reliable native ID, ChatQuarry explicitly discloses that re-import blocking is limited and does not globally block unrelated short text.
   - You can view and clear deletion markers in the app if you later want to allow re-importing a previously deleted conversation.
4. **Honest hardware limitation:** ChatQuarry does **not** claim physical SSD/APFS/NTFS media-level erasure.

---

## 4. Manual Backup & Verified Two-Phase Restore

### Creating a Consistent Backup Package (`.zip`)
- ChatQuarry runs SQLite `VACUUM INTO` into an isolated private temporary staging directory to generate a transactionally consistent single-file `archive.sqlite3` snapshot, independently verifies it read-only (`schema_version`, `PRAGMA integrity_check`, `PRAGMA foreign_key_check`, conversation graph, and counts), computes its SHA-256 digest, and packages **`manifest.json` + `archive.sqlite3`** into a **plaintext ZIP backup archive** (`chatquarry-backup-<timestamp>-<shortid>.zip`, format `chatquarry-backup-v1`).
- The backup ZIP is written via a same-volume temporary `.part` file and placed atomically without overwriting existing files, strictly outside `vault/` and `.cq-keys/`.
- **Keep and select the complete `.zip` package** (not a bare `.sqlite3` file). The backup ZIP is **plaintext** and **does not include `.cq-keys/vault-<vault_id>.key`**.
- Plaintext warning is shown prominently before and after backup creation.

### Two-Phase Restore (`preview_restore_backup` → `commit_restore_backup`)
1. **Isolated Read-Only Preflight Preview:** Unpacks and verifies the candidate **`.zip`** backup package in an isolated temporary directory (checking ZIP entry allowlist, size/compression limits, `manifest.json` format & SHA-256 match against `archive.sqlite3`, `schema_version`, `PRAGMA integrity_check`, `PRAGMA foreign_key_check`, conversation graph, and structural indexes) and binds the backup file's SHA-256 to a single-use restore handle. Reports counts, whether restoring an older backup may resurrect conversations deleted after the backup, whether the external identity key matches, and how `deletion_markers` and post-backup `account_scopes` will be carried over.
2. **Conflict Fail-Closed:** If default deletion-marker preservation is enabled and carrying over post-backup deletion markers or account scopes conflicts with backup state, restore fails closed (`AccountScopeConflict`) instead of silently dropping markers or merging scopes.
3. **Automatic Pre-Restore Backup & Retention:** Before modifying the live vault, the desktop app (`commit_restore_backup`, passing `pre_restore_backup_dir = None`) automatically creates a plaintext ZIP snapshot (`pre-restore-<timestamp>-<shortid>.zip`) of the current live vault in the sibling directory **`.cq-pre-restore-backups/`** next to `vault/` (exact path is reported in `RestoreReport.pre_restore_backup_path` and shown in the UI). This automatic pre-restore ZIP is **retained on disk** after restore and may contain sensitive pre-restore conversation data in plaintext; delete old pre-restore ZIP files manually once you confirm the restore succeeded. *(The `cq-core` Rust API also supports an optional custom `pre_restore_backup_dir`, rejecting `vault/` and `.cq-keys/`.)*
4. **Staged Preparation & Atomic Swap:** Preserved markers/scopes and any required FTS5 index rebuild are applied and re-verified inside the isolated staging copy before touching the live database. ChatQuarry verifies `PRAGMA wal_checkpoint(TRUNCATE)` completes with `busy == 0` and all frames checkpointed, copies the verified database to same-volume `archive.sqlite3.restore-tmp`, and performs the atomic swap using `archive.sqlite3.rollback-prev`. If checkpoint or swap fails, live data is preserved or rolled back without silent loss.
5. **Phase-Aware Startup Crash Recovery (`Vault::open`):** If the process terminates abruptly during swap, the next startup inspects the swap stage and selects the valid Schema v1 database rather than unconditionally reverting every interruption to the old file:
   - Interrupted **before** the new database is placed (`archive.sqlite3` absent, `archive.sqlite3.rollback-prev` valid under `immutable=1` read-only check): cleans temporary files and restores `archive.sqlite3.rollback-prev` to `archive.sqlite3`.
   - Interrupted **after** the new database is placed and `archive.sqlite3` passes read-only Schema v1 verification: keeps the valid restored `archive.sqlite3` and cleans up stale `.restore-tmp` / `.rollback-prev` files.
   - `archive.sqlite3` present but corrupt while `archive.sqlite3.rollback-prev` is valid: removes the corrupt file and rolls back to `archive.sqlite3.rollback-prev`.
   - Neither file passes Schema v1 verification: fails closed with `SchemaIntegrityMismatch` (you can recover from the `.zip` in `.cq-pre-restore-backups/`).

---

## 5. Markdown & Obsidian Export

- Exports a single conversation to **Markdown** or **Obsidian Markdown** (with YAML frontmatter).
- If a conversation's active branch leaf is ambiguous (`active_node` unknown with multiple leaves), ChatQuarry requires explicit branch selection rather than silently mixing mutually exclusive branches.
- All remote image syntax in prose is neutralized into offline static placeholders while genuine fenced code examples are preserved.
- Filenames are normalized (NFC), stripped of illegal/control/BiDi characters, guarded against Windows reserved device names, capped at `160` UTF-8 bytes, and written atomically without overwriting existing files.
