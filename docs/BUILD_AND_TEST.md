# Build, Test & Packaging Guide / 构建、测试与打包指南

This guide describes exact, reproducible commands to verify, build, package, and stage ChatQuarry `v0.1.0-alpha.0` from source.

---

## 1. Prerequisites

| Tool | Required Version | Notes |
| --- | --- | --- |
| **Rust** | `1.101` (`rust-version = "1.101"`) | Verify with `rustc --version`; enforced by `scripts/check-msrv.sh` |
| **Node.js** | `22+` (tested locally on `24.22.2`) | Used for `node --test` and Vite build |
| **pnpm** | `12.31.0` (`packageManager`) | Run `corepack enable` or install `pnpm@12.31.0` |
| **macOS** | Xcode Command Line Tools | Required for compiling Rust + Tauri macOS desktop shell |
| **Windows** | Visual Studio Build Tools (C++) + WebView2 | Required for compiling Rust + Tauri Windows desktop shell |

---

## 2. Reproducible Verification Suite

Install locked frontend dependencies once:

```bash
pnpm install --frozen-lockfile
```

Run the complete local verification suite:

```bash
bash scripts/verify-all.sh
```

Or run each step individually:

```bash
# Rust formatting & strict Clippy lint
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings

# Single-threaded deterministic Rust workspace test suite (65 tests)
cargo test --workspace --locked -- --test-threads=1

# Rust workspace build & MSRV check
cargo build --workspace --locked
bash scripts/check-msrv.sh

# Frontend unit/safety tests (9 tests), TypeScript check, Vite build & Tauri production feature check
pnpm --filter @chatquarry/desktop typecheck
pnpm --filter @chatquarry/desktop test
pnpm build:desktop
cargo check -p chatquarry-desktop --features custom-protocol --locked

# Release hygiene, privacy & negative regression gates
bash scripts/check-release-hygiene.sh
bash scripts/test-release-gates.sh
```

> **Offline Mode:** When running with a warm local Cargo cache and no network, append `--offline` to Cargo commands and set `CARGO_NET_OFFLINE=true` for `scripts/check-msrv.sh` (or run `bash scripts/verify-all.sh --offline`).

---

## 3. Building Desktop Binaries & Verifying Checksums

To build the offline production desktop binary (which compiles `apps/desktop/dist` and enables Tauri's `custom-protocol` feature so the app does **not** require `http://localhost:1420`) and generate `SHA256SUMS.txt` into a brand-new output directory (supports both relative and absolute paths; refuses non-empty directories, symlinks, and vault/key directories or their descendants/aliases):

```bash
bash scripts/build-release.sh --out-dir /tmp/chatquarry-release-preview
# Or using a relative path from your current directory:
bash scripts/build-release.sh --out-dir ./release-preview
```

If you also have `cargo-tauri` installed and want to produce unsigned local desktop installers (`.dmg` on macOS or `.msi`/`.exe` on Windows):

```bash
bash scripts/build-release.sh --bundle --out-dir /tmp/chatquarry-release-preview
```

Every output directory includes:
- `artifacts/` containing only the freshly built binary (and freshly built installers when `--bundle` is passed), all marked **UNSIGNED TECHNICAL PREVIEW**.
- `SHA256SUMS.txt` with `artifacts/<filename>` relative paths for every artifact built in this run.
- `RELEASE_METADATA.txt` recording version, OS/arch, Rust/Node/pnpm versions, `tauri_production_feature=custom-protocol`, `embedded_frontend_entry`, signing status (`unsigned_technical_preview`), and verification reminders.

Verify checksums directly from the output directory (macOS / Linux):

```bash
cd /tmp/chatquarry-release-preview && shasum -a 256 -c SHA256SUMS.txt
```

Verify checksums on Windows PowerShell:

```powershell
Get-FileHash .\artifacts\chatquarry-desktop.exe -Algorithm SHA256
```

> [!NOTE]
> **Checksums vs. Signatures:** SHA-256 digests verify file integrity against accidental corruption or tampering in transit, but **do not replace code signing or notarization**. Until signed releases are verified on clean macOS and Windows machines, prebuilt binaries must be labeled as unsigned technical previews.

---

## 4. Staging a Clean Public Source Tree

Before pushing source code to a public repository or creating a public source tarball, stage strictly the allowlisted public files from `scripts/public-files.manifest` while preserving local internal files in your working directory:

```bash
bash scripts/stage-public-source.sh /tmp/chatquarry-public-src
```

This script:
1. Copies **strictly file-by-file** from `scripts/public-files.manifest` (refusing symlinks, repo-internal destinations, non-empty destinations, and vault/key ancestors or aliases).
2. Excludes all internal planning, audit, relay, and patch files, build caches (`target/`, `node_modules/`, `apps/desktop/dist/`), databases, logs, keys, and unapproved ZIPs.
3. Runs `scripts/check-release-hygiene.sh --strict-public` recursively over the entire staged directory, validating exact manifest equality, pinned synthetic fixture ZIP hashes & contents (`scripts/fixture-zips.sha256`), and zero hardcoded personal home directory paths.

---

## 5. Running the Desktop App (Offline Production vs. Dev HMR)

`pnpm --filter @chatquarry/desktop dev` starts **only the Vite frontend dev server** (`http://localhost:1420`) and does **not** launch the Rust Tauri desktop process. Use one of the following verified workflows to launch the actual desktop application:

### Option A: Offline Production Binary (No Dev Server Needed)

```bash
pnpm build:desktop
cargo build -p chatquarry-desktop --release --features custom-protocol --locked
./target/release/chatquarry-desktop
# Windows: .\target\release\chatquarry-desktop.exe
```

Release builds always use the OS local application data directory (ignoring `CHATQUARRY_VAULT_DIR`).

### Option B: Isolated QA Vault Without Dev Server (Debug Build + Embedded Frontend)

In debug/test builds (`#[cfg(any(test, debug_assertions))]`), `CHATQUARRY_VAULT_DIR` redirects storage to an isolated directory while `--features custom-protocol` embeds `apps/desktop/dist` offline:

```bash
pnpm build:desktop
CHATQUARRY_VAULT_DIR=/tmp/chatquarry-qa-vault cargo run -p chatquarry-desktop --features custom-protocol --locked
```

### Option C: Live Dev Mode With Vite HMR

Run Vite and the Rust desktop host in two terminals:

```bash
# Terminal 1: start Vite frontend dev server on http://localhost:1420
pnpm --filter @chatquarry/desktop dev

# Terminal 2: launch Rust desktop host pointing at http://localhost:1420 (with optional isolated vault)
CHATQUARRY_VAULT_DIR=/tmp/chatquarry-qa-vault cargo run -p chatquarry-desktop --locked
```

Or, if `cargo-tauri` CLI is installed:

```bash
(cd apps/desktop/src-tauri && CHATQUARRY_VAULT_DIR=/tmp/chatquarry-qa-vault cargo tauri dev)
```
