# ChatQuarry

**散落在 ChatGPT、Claude、DeepSeek 里的 AI 对话，终于能收进一个属于你自己的地方。**

ChatQuarry 是一款免费开源的桌面应用，把你的 AI 对话汇成一个本地档案库，本地全文搜索。没有账号、没有云端、没有埋点：对话就存在你自己硬盘的 SQLite 数据库里，哪怕平台删了你的历史或封了账号，它们也还在。

[English](README.md) · [下载](#下载) · [隐私说明](PRIVACY.md) · [支持能力矩阵](docs/COMPATIBILITY_MATRIX.md) · [构建与测试](docs/BUILD_AND_TEST.md) · [安全说明](SECURITY.md)

## 为什么用 ChatQuarry

- **即时全文搜索** —— 全部对话全文搜索，中英文混排是一等公民：两个字的中文词、代码标识符、精确短语都能搜。
- **历史归你所有** —— 本地优先，默认零网络请求、无统计、无自动更新检查；任意对话随时导出 Markdown / Obsidian。
- **按 AI 对话的真实结构存** —— 分支、重新生成的回答、修订记录按树形保留，不压成一份误导人的线性记录。
- **账号永不串** —— 每个平台账号独立空间，不同账号的相同对话 ID 不会悄悄合并。
- **备份可验证** —— 一键 ZIP 备份带 SHA-256 清单；恢复先预览、自动留回滚副本。

## 下载

| 平台 | 安装包 |
| --- | --- |
| macOS（Apple Silicon） | [v0.1.0-alpha.0 Release — `.dmg`](https://github.com/zhaozhan110527-commits/ChatQuarry/releases/tag/v0.1.0-alpha.0) |
| Windows x64 | [v0.1.0-alpha.0 Release — `.exe` / `.msi`](https://github.com/zhaozhan110527-commits/ChatQuarry/releases/tag/v0.1.0-alpha.0) |

<sub>早期 alpha · 未签名（Gatekeeper/SmartScreen 首次打开会警告）· 平台导出解析器为实验性，[详情见页面底部](#状态说明)。</sub>

---

## 工作原理

ChatQuarry 基于 **Tauri 2 + React + TypeScript + Rust（`cq-core`）+ 内置 SQLite FTS5** 构建，面向长期可迁移的个人 AI 对话档案而设计，而非脆弱的单一平台查看器：

- **跨平台档案架构**：统一规范化数据模型（会话树、内容块为正文真源、分支与修订分离、显式完整性标注），内置 **ChatGPT**（2026-12-31 已通过真实官方导出验证）/ **DeepSeek / Claude**（目前仅经合成样本测试）独立实验性适配器，并原生提供通用**手动粘贴**（片段 / 问答 / 文档）与 **TXT / Markdown** 文件导入。
- **严格账号空间隔离**：按平台隔离账号空间（`account_scopes`），强账号标识使用档案库外置独立目录（`.cq-keys/`）中的每库密钥进行 HMAC-SHA256 计算。不同账号间不会因会话 ID 或文本相同而静默合并；内置三平台合成演示数据（`is_demo=true`）与个人档案严格隔离，可一键清除且不影响个人数据。
- **中文与中英混合本地全文检索**：离线 SQLite FTS5 搭配中文双字词（bigram）索引，支持中文两字词、中英混合、代码标识符、精确短语、平台/角色/收藏/未知时间筛选、会话聚合、UTF-16 精确高亮定位与长会话分页窗口加载。
- **可验证备份恢复与安全 Markdown 导出**：一键生成一致性明文 ZIP 备份包（`VACUUM INTO` 快照 + `manifest.json` + SHA-256，不含 `.cq-keys/` 密钥）、两阶段恢复预览、自动写入同级 `.cq-pre-restore-backups/` 恢复前副本与原子切换恢复；支持单会话 **Markdown** 与 **Obsidian Markdown** 导出（正文远程图片全部替换为离线静态占位符、转义活动 HTML、保留合法代码围栏示例）；支持单会话删除及可靠原生 ID 的防重导标记。
- **明确的安全与隐私边界**：单写者文件锁、严格 WebView CSP 与最小 Tauri `core:default` 权限（前端不直接访问 SQLite、文件系统或 Shell）、流式 ZIP/JSON 资源上限保护、零默认遥测与零默认外发网络请求、脱敏日志与错误码设计。

---

## 平台与能力支持矩阵（`v0.1.0-alpha.0`）

本项目不使用单个对勾笼统宣称“已支持”。各项能力与 S0–S6 评级标准详见 [docs/COMPATIBILITY_MATRIX.md](docs/COMPATIBILITY_MATRIX.md)。

| 来源 / 平台 | 支持等级 | 手动保存 | 实验解析器 | 真实官方导出 | 增量 / 重复导入 | 自动捕获 | 分支保留 | 附件支持 | 状态与证据字段 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **手动粘贴**（片段 / 问答 / 文档） | 可用 | 支持 | 不适用 | 不适用 | 保守保留不误合并 | 不在规划 | 单条线性 / 片段 | 仅文本 | 真实可用（已测） |
| **TXT / Markdown 文件** | 可用 | 支持（拖拽/选择） | 不适用 | 不适用 | 同源重试去重 | 不在规划 | 单文档 | 仅文本 | 真实可用（已测） |
| **ChatGPT** (`chatgpt`) | S2（官方入口有依据；真实导出已验证，S3 审计待完成） | 支持 | 合成样本 + 真实导出已测 | **2026-12-31 已验证**（267 条对话 / 28,508 条消息；重复导入去重与中文搜索通过） | 同一导出重复导入去重已在真实数据上验证；两期增量（S4）未验证 | v0.1 不包含 | 仅合成样本已测（树/兄弟节点） | 记录引用与缺失提示 | `status=experimental`、`evidence=real_export_verified`、`real_export_verified=true` |
| **DeepSeek** (`deepseek`) | S2（官方入口有依据） | 支持 | 合成样本已测 | **待验证** | 仅合成样本已测 | v0.1 不包含 | 仅合成样本已测（兄弟/修订） | 记录引用与缺失提示 | `status=experimental`、`evidence=synthetic_only`、`real_export_verified=false` |
| **Claude** (`claude`) | S2（官方入口有依据） | 支持 | 合成样本已测 | **待验证** | 仅合成样本已测 | v0.1 不包含 | 仅合成样本已测（树/Artifact） | 记录引用与缺失提示 | `status=experimental`、`evidence=synthetic_only`、`real_export_verified=false` |

- **合成样本测试不会将平台等级提升至 S3 或 S4。** 仅在本地核对授权真实导出包后方可标 S3；经同账号两期真实包验证增量与旧包保护后方可标 S4。
- **内置演示档案**：标记 `is_demo=true`，包含三站合成记录，与个人账号空间隔离，支持一键移除且不会影响个人数据。

---

## 系统、构建包与签名状态

| 系统平台 | 源码构建与自动化测试 | 安装包分发 | 代码签名 / 公证 | 实测状态 |
| --- | --- | --- | --- | --- |
| **macOS（Apple Silicon / arm64）** | 本机已通过 Rust 65/65 + 前端 9/9 + Vite/Cargo 构建 | 未签名 `.dmg` 已发布在 v0.1.0-alpha.0 Release | **未签名**（技术预览） | 源码与自动化测试已通；干净安装与 WebView 界面点击待实测 |
| **Windows 11（x64）** | 共用代码并已配置 GitHub Actions CI | 未签名 `.exe` / `.msi` 已发布在 v0.1.0-alpha.0 Release | **未签名**（技术预览） | **尚未在 Windows 实机验证** |
| **macOS（Intel）/ Linux** | v0.1 非首发目标 | 未构建 | 不适用 | 规划于 v0.2+ |

> [!WARNING]
> **明文本地数据库与备份提示**：`v0.1.0-alpha.0` 的本地 SQLite 数据库（`archive.sqlite3`）及手动备份快照均为**明文存储**（依赖当前用户文件权限与操作系统全盘加密如 FileVault / BitLocker，尚无独立数据库加密）。请勿将档案目录或备份文件上传至公开网盘或代码仓库。详见 [PRIVACY.md](PRIVACY.md) 与 [docs/DATA_AND_BACKUP.md](docs/DATA_AND_BACKUP.md)。

---

## 仓库结构一览

```text
apps/desktop/                 Tauri v2 + React 19 + TypeScript 桌面薄壳
  src/                        前端界面、中英文案（zh-CN / en）与安全渲染工具
  src-tauri/                  白名单强类型 IPC 命令层，独占单写者 AppState
crates/cq-core/               平台无关的 Rust 核心引擎
  src/storage.rs              Schema v1、迁移校验、单写者锁与外置 .cq-keys HMAC 密钥库
  src/adapters/               手动归档与 ChatGPT / DeepSeek / Claude 合成验证适配器
  src/ingest.rs               两阶段预览/提交管线、流式 ZIP/JSON 上限保护与批次事务回滚
  src/search.rs               内置 SQLite FTS5 + 中文 bigram 索引与 UTF-16 原文高亮
  src/export.rs               安全 Markdown / Obsidian Markdown 导出（远程图片占位化）
  src/backup.rs               一致性快照备份、两阶段恢复预览与原子切换回滚
migrations/0001_init.sql      冻结的 Schema v1 初始迁移脚本
tests/fixtures/               脱敏合成测试夹具（不含任何真实用户数据）
scripts/                      MSRV 检查、全量验证、发布卫生门禁、构建与干净源码导出脚本
```

---

## 快速开始（从源码构建）

### 环境要求

- **Rust**：`1.101` 及以上（与 `Cargo.toml` 声明的 `rust-version = "1.101"` 一致）
- **Node.js**：`22+`（本机实测 `24.x`）与 **pnpm**：`12.x`（`packageManager: pnpm@12.31.0`）
- 满足 [Tauri v2 系统依赖](https://v2.tauri.app/start/prerequisites/)（macOS 需 Xcode Command Line Tools；Windows 需 WebView2 与 MSVC Build Tools）

### 本地验证、构建与启动

```bash
# 1. 安装前端依赖
pnpm install --frozen-lockfile

# 2. 执行完整本地验证（Rust 格式、Clippy、65 项测试、构建、MSRV、前端测试与构建、卫生与负例门禁）
bash scripts/verify-all.sh

# 3. 构建并启动离线生产桌面二进制（通过 custom-protocol 内嵌 apps/desktop/dist，不依赖 Vite 开发服务器）
pnpm build:desktop
cargo build -p chatquarry-desktop --release --features custom-protocol --locked
./target/release/chatquarry-desktop
# Windows: .\target\release\chatquarry-desktop.exe
```

如需在隔离测试库中离线启动桌面端（debug 模式支持 `CHATQUARRY_VAULT_DIR`，同时内嵌已构建的前端）：

```bash
pnpm build:desktop
CHATQUARRY_VAULT_DIR=/tmp/chatquarry-qa-vault cargo run -p chatquarry-desktop --features custom-protocol --locked
```

双终端 Vite + Rust 热重载开发方式、`cargo tauri dev`、产物校验（`SHA256SUMS.txt`）与公开源码剥离流程请参阅 [docs/BUILD_AND_TEST.md](docs/BUILD_AND_TEST.md)。

---

## 安全与隐私要点

- **默认零外发**：无遥测统计、无后台联网检查更新、渲染与导出过程绝不主动请求远程图片或外链资源。
- **受限 WebView 沙箱**：CSP 锁定 `default-src 'none'; script-src 'self'; ...`，Tauri 权限仅开放 `core:default`；外部来源链接仅在用户主动点击并经严格 `http:`/`https:` 白名单校验（禁止凭据和控制字符）后由系统打开。
- **有界流式导入**：默认限制单包最多 `50,000` 个 ZIP 条目、解压总计 `2 GiB`、压缩比 `100x`、JSON 嵌套 `128` 层、单内容块 `8 MiB`、单会话 `64 MiB`、内联 Base64 `16 KiB`。
- **安全离线导出**：正文活动 HTML 转义；合法代码围栏与行内代码外的全部内联/引用远程图片均替换为离线静态占位符；文件名经 NFC 规范化、限制在 `160` 字节 UTF-8 边界内、规避 Windows 保留设备名，并以原子独占方式写入不覆盖已有文件。
- **诚实的删除语义**：删除会话会同步删除主表记录、通过 `secure-delete=1` + `optimize` 清理 FTS5 索引并执行 WAL checkpoint，但现代 SSD/APFS/NTFS 存储介质上**不宣称物理介质级擦除**。

---

## 文档导航

- [English README](README.md)
- [平台与系统支持能力矩阵](docs/COMPATIBILITY_MATRIX.md)
- [源码构建、测试与打包指南](docs/BUILD_AND_TEST.md)
- [手动导入与官方导出入口指引](docs/EXPORT_GUIDES.md)
- [本地存储、删除与备份恢复指南](docs/DATA_AND_BACKUP.md)
- [已知限制与后续路线图](docs/KNOWN_LIMITATIONS.md)
- [隐私政策](PRIVACY.md)
- [安全说明与漏洞报告](SECURITY.md)
- [变更记录](CHANGELOG.md)

## 状态说明

> [!IMPORTANT]
> **实验性导入 · ChatGPT 已通过真实官方导出验证（2026-12-31）；DeepSeek 与 Claude 仅经合成样本测试，尚未验证真实导出文件。**
>
> **早期 alpha，如实标注。** `v0.1.0-alpha.0` 未签名，macOS Gatekeeper / Windows SmartScreen 首次打开会弹安全警告，Release 里的 `INSTALL-unsigned.txt` 写了放行步骤和 SHA-256 校验方法。手动粘贴和 TXT/Markdown 导入现在就能用；平台导出解析器仍是实验性：ChatGPT 已于 2026-12-31 通过真实官方导出验证（267 条对话 / 28,508 条消息全部导入，重复导入 0 新增，中文搜索通过，唯一警告 `empty_message_content`；`status=experimental`、`evidence=real_export_verified`、`real_export_verified=true`）；DeepSeek 与 Claude 目前只用合成样本测过，尚未验证真实导出文件（`status=experimental`、`evidence=synthetic_only`、`real_export_verified=false`），见[支持能力矩阵](docs/COMPATIBILITY_MATRIX.md)。

---

## 开源协议

本项目基于 [Apache License 2.0](LICENSE) 开源。
