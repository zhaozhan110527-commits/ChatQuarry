# Data Import & Official Export Guide / 导入与官方导出指引

---

## 1. Ready Today: Manual Paste & TXT/Markdown Import

You do **not** need any platform export package to use ChatQuarry `v0.1.0-alpha.0`.

### Manual Paste (`fragment` / `qa` / `document`)
1. Select or create a target **Account Scope** (`account_scopes`) and choose the source platform label.
2. Pick the mode that honestly matches your pasted content:
   - **Fragment (`fragment`):** A single answer, prompt, or excerpt. Stored as `completeness=partial` without guessing speaker roles.
   - **Q&A (`qa`):** Explicit Question + Answer pair entered in separate fields.
   - **Document (`document`):** A full raw transcript saved verbatim without fabricating message boundaries or speaker roles.
3. Identical manual pastes are conservatively preserved as distinct records rather than silently merged.

### TXT / Markdown File Import
- Drag-and-drop or pick a `.txt` or `.md` file, pick the target account scope and platform label, review the preview, and commit.
- UTF-8 BOM is stripped cleanly; invalid UTF-8 is rejected fail-closed; retrying the exact same file in the same scope deduplicates safely.

---

## 2. Experimental Platform Import (ChatGPT Real-Verified; DeepSeek/Claude Synthetic Only)

> [!IMPORTANT]
> **中文：** 实验性导入 · ChatGPT 已通过真实官方导出验证（2026-12-31）；DeepSeek 与 Claude 仅经合成样本测试，尚未验证真实导出文件。  
> **English:** Experimental import · ChatGPT verified against a real official export (2026-12-31); DeepSeek and Claude tested with synthetic fixtures only, real exports not yet verified.  
> **Machine status (ChatGPT):** `status=experimental`, `evidence=real_export_verified`, `real_export_verified=true` (verified 2026-12-31: 267 conversations / 28,508 messages, re-import dedupe and Chinese search passed).  
> **Machine status (DeepSeek / Claude):** `status=experimental`, `evidence=synthetic_only`, `real_export_verified=false`.

ChatQuarry includes streaming ZIP/JSON parsers for **ChatGPT**, **DeepSeek**, and **Claude** that always run a **non-mutating preview** before writing to SQLite. If the input format is unrecognized or malformed, import is rejected or reports partial failure rather than silently succeeding.

### Official Export Portals (Reference Only)

Always review each platform's current terms and export scope directly on their official help pages:

| Platform | Official Export Reference | Official Terms / Privacy Reference | Current ChatQuarry Status |
| --- | --- | --- | --- |
| **ChatGPT** | [Exporting your ChatGPT history and data](https://help.openai.com/en/articles/7260999-exporting-your-chatgpt-history-and-data) | [OpenAI Terms of Use](https://openai.com/policies/terms-of-use/) | `S2` · Experimental (real official export verified 2026-12-31; S4 not verified) |
| **Claude** | [Export your Claude data](https://support.claude.com/en/articles/9450526-export-your-claude-data) | [Anthropic Consumer Terms](https://www.anthropic.com/legal/consumer-terms) | `S2` · Experimental (synthetic only) |
| **DeepSeek** | In-app account data export settings (verify availability by region/account) | [DeepSeek Privacy Policy](https://cdn.deepseek.com/policies/zh-CN/deepseek-privacy-policy.html) · [DeepSeek Terms of Use](https://cdn.deepseek.com/policies/zh-CN/deepseek-terms-of-use.html) | `S2` · Experimental (synthetic only) |

### Safe Import Workflow
1. Create a dedicated **Account Scope** for each platform account (for example, `ChatGPT Personal` vs. `ChatGPT Work`) so records from different accounts never mix.
2. Select the ZIP or JSON file via the import dialog. ChatQuarry computes a SHA-256 preview digest, detects the adapter, counts conversations/messages, and displays warnings plus the experimental disclosure.
3. Confirm commit. If the file changes on disk between preview and commit, commit fails closed (`SourceFileChanged`) before modifying the database.
4. Before testing an unverified real export package for the first time, create a **manual backup** first (see [docs/DATA_AND_BACKUP.md](DATA_AND_BACKUP.md)).
5. **Never upload real export archives** to GitHub Issues, pull requests, or CI.
