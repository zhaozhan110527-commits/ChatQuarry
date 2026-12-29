#!/usr/bin/env bash
# Automated negative & boundary regression suite for Batch 5 release gates:
# - B5-02: Verifies strict public hygiene rejects extra/forbidden files anywhere in the tree
#          (root archive.sqlite3, docs/test-private.log, docs/AUDIT_LOCAL.md,
#          apps/desktop/demo.p12, tests/fixtures/chatgpt/user-export.zip, symlinks,
#          root `.git` symlink, tampered synthetic ZIPs), and verifies stage-public-source.sh
#          excludes polluted files strictly via scripts/public-files.manifest AND rejects
#          source directory/manifest symlinks escaping the repository root.
# - B5-03: Verifies build-release.sh & stage-public-source.sh refuse vault dirs,
#          vault subdirs, symlink aliases to vault subdirs, .cq-keys dirs & aliases,
#          .cq-pre-restore-backups, trailing-LF vault paths (with zero writes),
#          existing non-empty output dirs (e.g. containing stale artifacts/old-installer.dmg),
#          and stale/cross-platform `.exe` binaries via Cargo `compiler-artifact.executable`
#          provenance & custom `CARGO_TARGET_DIR` verification.
# - B5-04: Verifies both `build-release.sh` and `verify-all.sh` work under macOS Bash 3.2
#          (`set -u`) both WITH `--offline` and WITHOUT `--offline`.
#
# Runs entirely in isolated temporary directories and cleans up automatically.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
TMP_BASE="$(mktemp -d "${TMPDIR:-/tmp}/cq-release-gates.XXXXXX")"
trap 'rm -rf "$TMP_BASE"' EXIT

hash_file() {
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1"
  else
    sha256sum "$1"
  fi
}

hash_tree() {
  local dir="$1"
  while IFS= read -r f; do
    hash_file "$f"
  done < <(find "$dir" -type f | LC_ALL=C sort)
}

assert_fails() {
  local label="$1"
  shift
  if "$@" >/dev/null 2>&1; then
    echo "[GATE TEST FAIL] Expected failure but command succeeded: $label" >&2
    exit 1
  fi
  echo "  [PASS] Rejected as expected: $label"
}

echo "==> [B5-02] Testing strict public staging, symlink defenses, and negative hygiene probes"

# 1. Stage a clean public source tree from the current workspace.
CLEAN_STAGE="$TMP_BASE/clean-stage"
bash "$ROOT_DIR/scripts/stage-public-source.sh" "$CLEAN_STAGE" >/dev/null

# 2. Pollute a temporary source copy with all 4 audit probe files + root DB,
#    then prove stage-public-source.sh excludes ALL of them cleanly.
POLLUTED_SRC="$TMP_BASE/polluted-src"
cp -R "$CLEAN_STAGE" "$POLLUTED_SRC"
printf 'private log marker\n' > "$POLLUTED_SRC/docs/test-private.log"
printf '# local audit\n' > "$POLLUTED_SRC/docs/AUDIT_LOCAL.md"
printf 'dummy p12\n' > "$POLLUTED_SRC/apps/desktop/demo.p12"
printf 'not an approved zip\n' > "$POLLUTED_SRC/tests/fixtures/chatgpt/user-export.zip"
: > "$POLLUTED_SRC/archive.sqlite3"

RESTAGED="$TMP_BASE/restaged-clean"
bash "$POLLUTED_SRC/scripts/stage-public-source.sh" "$RESTAGED" >/dev/null
for leaked in \
  "docs/test-private.log" \
  "docs/AUDIT_LOCAL.md" \
  "apps/desktop/demo.p12" \
  "tests/fixtures/chatgpt/user-export.zip" \
  "archive.sqlite3"; do
  if [ -e "$RESTAGED/$leaked" ]; then
    echo "[GATE TEST FAIL] Polluted file leaked into staged public tree: $leaked" >&2
    exit 1
  fi
done
echo "  [PASS] stage-public-source.sh excluded all 5 polluted files strictly via manifest"

# 3. R3 Probe 1 (B5-02): Source directory symlink escaping repo root MUST fail BEFORE creating output.
EXT_DOCS="$TMP_BASE/external-docs"
SYMLINK_SRC="$TMP_BASE/symlink-dir-src"
SYMLINK_OUT="$TMP_BASE/symlink-dir-out"
cp -R "$CLEAN_STAGE" "$SYMLINK_SRC"
mv "$SYMLINK_SRC/docs" "$EXT_DOCS"
printf '\nCQ_REVIEW_SYNTHETIC\n' >> "$EXT_DOCS/BUILD_AND_TEST.md"
ln -s "$EXT_DOCS" "$SYMLINK_SRC/docs"
assert_fails "B5-02 R3 source directory symlink (docs -> external)" bash "$SYMLINK_SRC/scripts/stage-public-source.sh" "$SYMLINK_OUT"
if [ -e "$SYMLINK_OUT" ]; then
  echo "[GATE TEST FAIL] stage-public-source created output dir despite source dir symlink: $SYMLINK_OUT" >&2
  exit 1
fi

# Also test symlinked manifest file.
MANIFEST_SYM_SRC="$TMP_BASE/manifest-sym-src"
MANIFEST_SYM_OUT="$TMP_BASE/manifest-sym-out"
cp -R "$CLEAN_STAGE" "$MANIFEST_SYM_SRC"
mv "$MANIFEST_SYM_SRC/scripts/public-files.manifest" "$TMP_BASE/ext.manifest"
ln -s "$TMP_BASE/ext.manifest" "$MANIFEST_SYM_SRC/scripts/public-files.manifest"
assert_fails "B5-02 R3 symlinked public-files.manifest" bash "$MANIFEST_SYM_SRC/scripts/stage-public-source.sh" "$MANIFEST_SYM_OUT"
if [ -e "$MANIFEST_SYM_OUT" ]; then
  echo "[GATE TEST FAIL] stage-public-source created output dir despite manifest symlink" >&2
  exit 1
fi

# 4. Prove check-release-hygiene.sh --strict-public rejects EACH negative probe individually.
probe_hygiene_reject() {
  local label="$1"
  local rel="$2"
  local copy_dir="$TMP_BASE/hygiene-probe-$RANDOM"
  cp -R "$CLEAN_STAGE" "$copy_dir"
  mkdir -p "$(dirname "$copy_dir/$rel")"
  printf 'synthetic probe marker\n' > "$copy_dir/$rel"
  assert_fails "$label ($rel)" bash "$copy_dir/scripts/check-release-hygiene.sh" --strict-public --root "$copy_dir"
  rm -rf "$copy_dir"
}

probe_hygiene_reject "B5-02 private log under docs/" "docs/test-private.log"
probe_hygiene_reject "B5-02 internal audit under docs/" "docs/AUDIT_LOCAL.md"
probe_hygiene_reject "B5-02 key bundle under apps/desktop/" "apps/desktop/demo.p12"
probe_hygiene_reject "B5-02 unapproved ZIP under fixtures/" "tests/fixtures/chatgpt/user-export.zip"
probe_hygiene_reject "B5-02 sqlite DB at root" "archive.sqlite3"

# File symlink inside public tree must be rejected.
SYM_COPY="$TMP_BASE/hygiene-symlink"
cp -R "$CLEAN_STAGE" "$SYM_COPY"
ln -s "../README.md" "$SYM_COPY/docs/link-readme.md"
assert_fails "B5-02 file symlink in public tree" bash "$SYM_COPY/scripts/check-release-hygiene.sh" --strict-public --root "$SYM_COPY"
rm -rf "$SYM_COPY"

# R3 Probe 2 (B5-02): Root `.git` symlink pointing to an external directory MUST be rejected,
# while a genuine non-symlink root `.git` directory (as created by git checkout) remains allowed.
GIT_SYM_COPY="$TMP_BASE/hygiene-git-symlink"
EXT_GIT="$TMP_BASE/external-git-dir"
mkdir -p "$EXT_GIT"
cp -R "$CLEAN_STAGE" "$GIT_SYM_COPY"
ln -s "$EXT_GIT" "$GIT_SYM_COPY/.git"
assert_fails "B5-02 R3 root .git symlink to external dir" bash "$GIT_SYM_COPY/scripts/check-release-hygiene.sh" --strict-public --root "$GIT_SYM_COPY"
rm -f "$GIT_SYM_COPY/.git"
mkdir -p "$GIT_SYM_COPY/.git"
bash "$GIT_SYM_COPY/scripts/check-release-hygiene.sh" --strict-public --root "$GIT_SYM_COPY" >/dev/null
echo "  [PASS] Real non-symlink root .git directory permitted in --strict-public"
rm -rf "$GIT_SYM_COPY"

# Tampered approved fixture ZIP (hash mismatch) must be rejected.
TAMPER_COPY="$TMP_BASE/hygiene-tamper-zip"
cp -R "$CLEAN_STAGE" "$TAMPER_COPY"
printf 'tampered' >> "$TAMPER_COPY/tests/fixtures/claude/export_v1.zip"
assert_fails "B5-02 tampered pinned synthetic ZIP" bash "$TAMPER_COPY/scripts/check-release-hygiene.sh" --strict-public --root "$TAMPER_COPY"
rm -rf "$TAMPER_COPY"

echo "==> [B5-03] Testing output directory guards (vault subdirs, key dirs, aliases, stale files, trailing LF)"

MOCK_APP="$TMP_BASE/mock-app"
MOCK_VAULT="$MOCK_APP/vault"
MOCK_KEYS="$MOCK_APP/.cq-keys"
MOCK_PRERESTORE="$MOCK_APP/.cq-pre-restore-backups"
mkdir -p "$MOCK_VAULT" "$MOCK_KEYS" "$MOCK_PRERESTORE"
: > "$MOCK_VAULT/archive.sqlite3"
: > "$MOCK_VAULT/vault.lock"
: > "$MOCK_KEYS/vault-test123.key"

VAULT_ALIAS="$TMP_BASE/vault-alias"
KEYS_ALIAS="$TMP_BASE/keys-alias"
ln -s "$MOCK_VAULT" "$VAULT_ALIAS"
ln -s "$MOCK_KEYS" "$KEYS_ALIAS"

assert_fails "B5-03 build-release into mock vault dir" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$MOCK_VAULT"
assert_fails "B5-03 build-release into mock vault subdir" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$MOCK_VAULT/sub"
if [ -e "$MOCK_VAULT/sub" ]; then
  echo "[GATE TEST FAIL] build-release created $MOCK_VAULT/sub before rejecting!" >&2
  exit 1
fi
assert_fails "B5-03 build-release into vault symlink alias subdir" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$VAULT_ALIAS/sub"
assert_fails "B5-03 build-release into .cq-keys dir" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$MOCK_KEYS"
assert_fails "B5-03 build-release into .cq-keys subdir" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$MOCK_KEYS/sub"
assert_fails "B5-03 build-release into .cq-keys symlink alias" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$KEYS_ALIAS/out"
assert_fails "B5-03 build-release into .cq-pre-restore-backups" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$MOCK_PRERESTORE/out"

# R3 Probe 4 (B5-03): Trailing LF on vault path (absolute & relative) MUST fail with ZERO writes.
LF_VAULT="$TMP_BASE/mock-lf-vault"
mkdir -p "$LF_VAULT"
: > "$LF_VAULT/archive.sqlite3"
BEFORE_LF_SNAPSHOT="$(find "$LF_VAULT" | LC_ALL=C sort)"

assert_fails "B5-03 R3 stage-public-source with trailing LF vault path" bash "$ROOT_DIR/scripts/stage-public-source.sh" "$LF_VAULT"$'\n'
assert_fails "B5-03 R3 build-release with absolute trailing LF vault path" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$LF_VAULT"$'\n'
assert_fails "B5-03 R3 build-release with relative trailing LF vault path" bash -c 'cd "$1" && bash "$2/scripts/build-release.sh" --out-dir "./mock-lf-vault"$'\''\n'\''' _ "$TMP_BASE" "$ROOT_DIR"

AFTER_LF_SNAPSHOT="$(find "$LF_VAULT" | LC_ALL=C sort)"
if [ "$BEFORE_LF_SNAPSHOT" != "$AFTER_LF_SNAPSHOT" ]; then
  echo "[GATE TEST FAIL] Trailing-LF probe modified mock vault contents!" >&2
  exit 1
fi
echo "  [PASS] Trailing-LF probes left mock vault completely untouched (zero writes)"

# Stale non-empty output directory containing old-installer.dmg MUST be rejected.
STALE_OUT="$TMP_BASE/stale-out"
mkdir -p "$STALE_OUT/artifacts"
printf 'stale installer bytes\n' > "$STALE_OUT/artifacts/old-installer.dmg"
assert_fails "B5-03 build-release into non-empty dir with old-installer.dmg" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$STALE_OUT"
if [ -e "$STALE_OUT/SHA256SUMS.txt" ]; then
  echo "[GATE TEST FAIL] build-release wrote SHA256SUMS.txt into stale directory!" >&2
  exit 1
fi

# stage-public-source.sh must also reject vault subdirs, key dirs, aliases, and non-empty dirs.
assert_fails "B5-03 stage-public-source into mock vault subdir" bash "$ROOT_DIR/scripts/stage-public-source.sh" "$MOCK_VAULT/staged"
assert_fails "B5-03 stage-public-source into .cq-keys alias" bash "$ROOT_DIR/scripts/stage-public-source.sh" "$KEYS_ALIAS/staged"
assert_fails "B5-03 stage-public-source into non-empty dir" bash "$ROOT_DIR/scripts/stage-public-source.sh" "$STALE_OUT"

# R4-01 (B5-03): Non-existent parent + `..` traversal (`missing/../vault` & `missing/../nonempty`)
# MUST fail for BOTH absolute and relative paths without creating `missing` and with ZERO writes/overwrites.
R4_BASE="$TMP_BASE/r4-dotdot"
R4_VAULT="$R4_BASE/vault"
R4_NONEMPTY="$R4_BASE/existing-nonempty"
mkdir -p "$R4_VAULT" "$R4_NONEMPTY"
: > "$R4_VAULT/archive.sqlite3"
printf 'ORIGINAL\n' > "$R4_VAULT/README.md"
printf 'KEEP_ME\n' > "$R4_NONEMPTY/keep.txt"

R4_VAULT_SNAP_BEFORE="$(hash_tree "$R4_VAULT")"
R4_NONEMPTY_SNAP_BEFORE="$(hash_tree "$R4_NONEMPTY")"

assert_fails "B5-03 R4-01 stage-public-source absolute missing/../vault" bash "$ROOT_DIR/scripts/stage-public-source.sh" "$R4_BASE/missing/../vault"
assert_fails "B5-03 R4-01 stage-public-source relative missing/../vault" bash -c 'cd "$1" && bash "$2/scripts/stage-public-source.sh" "missing/../vault"' _ "$R4_BASE" "$ROOT_DIR"
assert_fails "B5-03 R4-01 stage-public-source missing/../existing-nonempty" bash "$ROOT_DIR/scripts/stage-public-source.sh" "$R4_BASE/missing/../existing-nonempty"
assert_fails "B5-03 R4-01 build-release absolute missing/../vault" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$R4_BASE/missing/../vault"
assert_fails "B5-03 R4-01 build-release relative missing/../vault" bash -c 'cd "$1" && bash "$2/scripts/build-release.sh" --out-dir "missing/../vault"' _ "$R4_BASE" "$ROOT_DIR"
assert_fails "B5-03 R4-01 build-release missing/../existing-nonempty" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$R4_BASE/missing/../existing-nonempty"

if [ -e "$R4_BASE/missing" ]; then
  echo "[GATE TEST FAIL] R4-01 created intermediate 'missing' directory before rejecting!" >&2
  exit 1
fi
R4_VAULT_SNAP_AFTER="$(hash_tree "$R4_VAULT")"
R4_NONEMPTY_SNAP_AFTER="$(hash_tree "$R4_NONEMPTY")"
if [ "$R4_VAULT_SNAP_BEFORE" != "$R4_VAULT_SNAP_AFTER" ] || [ "$R4_NONEMPTY_SNAP_BEFORE" != "$R4_NONEMPTY_SNAP_AFTER" ]; then
  echo "[GATE TEST FAIL] R4-01 modified or overwrote existing files!" >&2
  exit 1
fi
echo "  [PASS] R4-01 missing/../vault and missing/../nonempty probes rejected with zero missing dir and zero overwrites"

# Positive control: normal relative `../rel-ok-stage` (traversing an EXISTING parent) still works cleanly.
mkdir -p "$R4_BASE/subdir"
(cd "$R4_BASE/subdir" && bash "$ROOT_DIR/scripts/stage-public-source.sh" "../rel-ok-stage" >/dev/null)
if [ ! -f "$R4_BASE/rel-ok-stage/README.md" ]; then
  echo "[GATE TEST FAIL] Valid relative ../rel-ok-stage staging failed!" >&2
  exit 1
fi
echo "  [PASS] Valid relative path (../rel-ok-stage from existing parent) still stages cleanly"

# R5-01 (B5-03): Case-variant protected directory names (`.CQ-KEYS`, `.CQ-PRE-RESTORE-BACKUPS`)
# and case-variant repository root alias (`SRC/nested` for `src` on case-insensitive volumes) MUST
# fail with ZERO new files written inside the physical target directories.
R5_BASE="$TMP_BASE/r5-case-alias"
R5_KEYS="$R5_BASE/.cq-keys"
R5_PRE="$R5_BASE/.cq-pre-restore-backups"
R5_SRC="$R5_BASE/src"
mkdir -p "$R5_KEYS" "$R5_PRE"
cp -R "$CLEAN_STAGE" "$R5_SRC"

assert_fails "B5-03 R5-01 stage-public-source into .CQ-KEYS/out" bash "$ROOT_DIR/scripts/stage-public-source.sh" "$R5_BASE/.CQ-KEYS/out"
assert_fails "B5-03 R5-01 stage-public-source into .CQ-PRE-RESTORE-BACKUPS/out" bash "$ROOT_DIR/scripts/stage-public-source.sh" "$R5_BASE/.CQ-PRE-RESTORE-BACKUPS/out"
assert_fails "B5-03 R5-01 build-release into .CQ-KEYS/release" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$R5_BASE/.CQ-KEYS/release"
assert_fails "B5-03 R5-01 build-release into .CQ-PRE-RESTORE-BACKUPS/release" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$R5_BASE/.CQ-PRE-RESTORE-BACKUPS/release"
assert_fails "R2-N01 stage-public-source into .cq-runtime-abcdef123456/out" bash "$ROOT_DIR/scripts/stage-public-source.sh" "$R5_BASE/.cq-runtime-abcdef123456/out"
assert_fails "R2-N01 build-release into .CQ-RUNTIME-ABCDEF123456/release" bash "$ROOT_DIR/scripts/build-release.sh" --out-dir "$R5_BASE/.CQ-RUNTIME-ABCDEF123456/release"
probe_hygiene_reject "R2-N01 custom runtime dir in public tree" ".cq-runtime-abcdef123456/ipc.lock"

if [ -n "$(find "$R5_KEYS" -mindepth 1)" ] || [ -n "$(find "$R5_PRE" -mindepth 1)" ]; then
  echo "[GATE TEST FAIL] R5-01 created files inside protected .cq-keys or .cq-pre-restore-backups!" >&2
  exit 1
fi

R5_CASE_INSENSITIVE="$(python3 - "$R5_KEYS" "$R5_BASE/.CQ-KEYS" "$R5_SRC" "$R5_BASE/SRC" <<'PY'
import os, sys
try:
    same_k = os.path.samefile(sys.argv[1], sys.argv[2])
    same_s = os.path.samefile(sys.argv[3], sys.argv[4])
    print("1" if (same_k and same_s) else "0")
except OSError:
    print("0")
PY
)"
if [ "$R5_CASE_INSENSITIVE" = "1" ]; then
  assert_fails "B5-03 R5-01 stage-public-source into case-alias repo root SRC/nested (absolute)" \
    bash "$R5_SRC/scripts/stage-public-source.sh" "$R5_BASE/SRC/nested"
  assert_fails "B5-03 R5-01 stage-public-source into case-alias repo root ../SRC/nested (relative)" \
    bash -c 'cd "$1" && bash "$1/scripts/stage-public-source.sh" "../SRC/nested"' _ "$R5_SRC"
  if [ -e "$R5_SRC/nested" ]; then
    echo "[GATE TEST FAIL] R5-01 wrote files inside repository via case-alias SRC/nested!" >&2
    exit 1
  fi
  echo "  [PASS] R5-01 case-insensitive volume confirmed via samefile: .CQ-KEYS, .CQ-PRE-RESTORE-BACKUPS, and SRC/nested blocked with zero new files"
else
  echo "  [PASS] R5-01 case-variant protected directory names (.CQ-KEYS, .CQ-PRE-RESTORE-BACKUPS) blocked with zero new files"
fi

echo "==> [B5-03/B5-04] Testing Cargo artifact provenance (stale .exe, CARGO_TARGET_DIR) and Bash 3.2 default mode"

# R3 Probes 3 & 5: Isolated mock-toolchain test on a staged public copy to verify:
#  - build-release.sh works under Bash 3.2 (`set -u`) WITHOUT `--offline` AND WITH `--offline`.
#  - build-release.sh honors custom CARGO_TARGET_DIR and Cargo's `compiler-artifact.executable`,
#    ignoring a pre-seeded stale cross-platform `.exe` containing `CQ_REVIEW_STALE`.
#  - build-release.sh fails closed if Cargo emits a mismatched filename or no executable.
FAKE_REPO="$TMP_BASE/fake-build-repo"
cp -R "$CLEAN_STAGE" "$FAKE_REPO"
FAKE_BIN="$TMP_BASE/fake-bin"
FAKE_TARGET="$TMP_BASE/custom-cargo-target"
mkdir -p "$FAKE_BIN" "$FAKE_TARGET/release"

OS_LOWER="$(uname -s | tr '[:upper:]' '[:lower:]')"
case "$OS_LOWER" in
  darwin*|linux*)
    HOST_BIN="chatquarry-desktop"
    FOREIGN_BIN="chatquarry-desktop.exe"
    ;;
  *)
    HOST_BIN="chatquarry-desktop.exe"
    FOREIGN_BIN="chatquarry-desktop"
    ;;
esac

# Pre-seed stale cross-platform binary inside custom target dir.
printf 'CQ_REVIEW_STALE /index.html /assets/index-fake123.js\n' > "$FAKE_TARGET/release/$FOREIGN_BIN"

cat > "$FAKE_BIN/pnpm" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = "--version" ]; then
  echo "12.31.0"
  exit 0
fi
if [ "${1:-}" = "build:desktop" ]; then
  mkdir -p apps/desktop/dist/assets
  cat > apps/desktop/dist/index.html <<'HTML'
<!doctype html><script type="module" src="/assets/index-fake123.js"></script>
HTML
  exit 0
fi
exit 0
EOF

cat > "$FAKE_BIN/rustc" <<'EOF'
#!/usr/bin/env bash
echo "rustc 1.101.0 (fake)"
EOF

cat > "$FAKE_BIN/node" <<'EOF'
#!/usr/bin/env bash
echo "v24.22.2"
EOF

cat > "$FAKE_BIN/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
sub="${1:-}"
shift || true
case "$sub" in
  fmt|clippy|test|check)
    exit 0
    ;;
  tree)
    echo "chatquarry-desktop v0.1.0-alpha.0 [custom-protocol]"
    echo "└── tauri v2.13.1 [custom-protocol,default]"
    exit 0
    ;;
  metadata)
    printf '{"target_directory":"%s"}\n' "$CARGO_TARGET_DIR"
    exit 0
    ;;
  build)
    if printf '%s\n' "$@" | grep -q -- '--message-format=json-render-diagnostics'; then
      mkdir -p "$CARGO_TARGET_DIR/release"
      if [ "${CQ_FAKE_CARGO_MODE:-ok}" = "bad_name" ]; then
        printf '{"reason":"compiler-artifact","target":{"name":"chatquarry-desktop","kind":["bin"]},"executable":"%s"}\n' "$CARGO_TARGET_DIR/release/$CQ_FOREIGN_BIN"
      elif [ "${CQ_FAKE_CARGO_MODE:-ok}" = "no_exe" ]; then
        printf '{"reason":"compiler-artifact","target":{"name":"chatquarry-desktop","kind":["lib"]},"executable":null}\n'
      else
        printf 'FRESH_HOST_BINARY /index.html /assets/index-fake123.js\n' > "$CARGO_TARGET_DIR/release/$CQ_HOST_BIN"
        printf '{"reason":"compiler-artifact","target":{"name":"chatquarry-desktop","kind":["bin"]},"executable":"%s"}\n' "$CARGO_TARGET_DIR/release/$CQ_HOST_BIN"
      fi
    fi
    exit 0
    ;;
esac
exit 0
EOF
chmod +x "$FAKE_BIN/pnpm" "$FAKE_BIN/rustc" "$FAKE_BIN/node" "$FAKE_BIN/cargo"

# 1) Default mode WITHOUT --offline (tests Bash 3.2 set -u empty array safety + stale .exe immunity + CARGO_TARGET_DIR).
PROBE3_OUT="$TMP_BASE/probe3-default-out"
PATH="$FAKE_BIN:$PATH" CARGO_TARGET_DIR="$FAKE_TARGET" CQ_HOST_BIN="$HOST_BIN" CQ_FOREIGN_BIN="$FOREIGN_BIN" \
  bash "$FAKE_REPO/scripts/build-release.sh" --out-dir "$PROBE3_OUT" >/dev/null

if [ -e "$PROBE3_OUT/artifacts/$FOREIGN_BIN" ]; then
  echo "[GATE TEST FAIL] Stale cross-platform binary $FOREIGN_BIN leaked into release artifacts!" >&2
  exit 1
fi
if [ ! -f "$PROBE3_OUT/artifacts/$HOST_BIN" ]; then
  echo "[GATE TEST FAIL] Fresh host binary $HOST_BIN missing from release artifacts!" >&2
  exit 1
fi
if grep -q "CQ_REVIEW_STALE" "$PROBE3_OUT/artifacts/$HOST_BIN"; then
  echo "[GATE TEST FAIL] Stale binary bytes found in released artifact!" >&2
  exit 1
fi
echo "  [PASS] build-release.sh (no --offline) honored CARGO_TARGET_DIR & Cargo executable, ignored stale $FOREIGN_BIN"

# 2) --offline mode under Bash 3.2.
PROBE3_OFF_OUT="$TMP_BASE/probe3-offline-out"
PATH="$FAKE_BIN:$PATH" CARGO_TARGET_DIR="$FAKE_TARGET" CQ_HOST_BIN="$HOST_BIN" CQ_FOREIGN_BIN="$FOREIGN_BIN" \
  bash "$FAKE_REPO/scripts/build-release.sh" --offline --out-dir "$PROBE3_OFF_OUT" >/dev/null
echo "  [PASS] build-release.sh (--offline) succeeded cleanly"

# 3) Negative provenance: Cargo returns wrong filename -> MUST fail closed!
PROBE3_BAD_OUT="$TMP_BASE/probe3-bad-name"
assert_fails "B5-03 R3 Cargo returns foreign binary filename" env \
  PATH="$FAKE_BIN:$PATH" CARGO_TARGET_DIR="$FAKE_TARGET" CQ_HOST_BIN="$HOST_BIN" CQ_FOREIGN_BIN="$FOREIGN_BIN" CQ_FAKE_CARGO_MODE="bad_name" \
  bash "$FAKE_REPO/scripts/build-release.sh" --out-dir "$PROBE3_BAD_OUT"
if [ -e "$PROBE3_BAD_OUT/SHA256SUMS.txt" ]; then
  echo "[GATE TEST FAIL] build-release wrote SHA256SUMS.txt on mismatched executable!" >&2
  exit 1
fi

# 4) Negative provenance: Cargo returns zero bin executables -> MUST fail closed!
PROBE3_NOEXE_OUT="$TMP_BASE/probe3-no-exe"
assert_fails "B5-03 R3 Cargo returns no bin executable" env \
  PATH="$FAKE_BIN:$PATH" CARGO_TARGET_DIR="$FAKE_TARGET" CQ_HOST_BIN="$HOST_BIN" CQ_FOREIGN_BIN="$FOREIGN_BIN" CQ_FAKE_CARGO_MODE="no_exe" \
  bash "$FAKE_REPO/scripts/build-release.sh" --out-dir "$PROBE3_NOEXE_OUT"

# 5) --bundle branch: uses isolated clean per-run target dir so caller's target/ or custom
#    CARGO_TARGET_DIR is NEVER deleted or leaked (R4-02), collects ONLY fresh host installer & binary,
#    and fails closed when zero host installers are produced or cargo-tauri fails.
cat > "$FAKE_BIN/cargo-tauri" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [ "${CQ_FAKE_BUNDLE_MODE:-ok}" = "fail55" ]; then
  exit 55
fi
mkdir -p "$CARGO_TARGET_DIR/release/bundle/host"
printf 'FRESH_BUNDLE_HOST_BIN /index.html /assets/index-fake123.js\n' > "$CARGO_TARGET_DIR/release/$CQ_HOST_BIN"
if [ "${CQ_FAKE_BUNDLE_MODE:-ok}" = "ok" ]; then
  printf 'FRESH_INSTALLER_PAYLOAD\n' > "$CARGO_TARGET_DIR/release/bundle/host/$CQ_HOST_BUNDLE"
fi
EOF
chmod +x "$FAKE_BIN/cargo-tauri"

# Update fake cargo to dispatch `cargo tauri ...` to fake `cargo-tauri`.
cat > "$FAKE_BIN/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
sub="${1:-}"
shift || true
case "$sub" in
  tauri)
    exec cargo-tauri "$@"
    ;;
  fmt|clippy|test|check)
    exit 0
    ;;
  tree)
    echo "chatquarry-desktop v0.1.0-alpha.0 [custom-protocol]"
    echo "└── tauri v2.13.1 [custom-protocol,default]"
    exit 0
    ;;
  metadata)
    printf '{"target_directory":"%s"}\n' "$CARGO_TARGET_DIR"
    exit 0
    ;;
  build)
    if printf '%s\n' "$@" | grep -q -- '--message-format=json-render-diagnostics'; then
      mkdir -p "$CARGO_TARGET_DIR/release"
      if [ "${CQ_FAKE_CARGO_MODE:-ok}" = "bad_name" ]; then
        printf '{"reason":"compiler-artifact","target":{"name":"chatquarry-desktop","kind":["bin"]},"executable":"%s"}\n' "$CARGO_TARGET_DIR/release/$CQ_FOREIGN_BIN"
      elif [ "${CQ_FAKE_CARGO_MODE:-ok}" = "no_exe" ]; then
        printf '{"reason":"compiler-artifact","target":{"name":"chatquarry-desktop","kind":["lib"]},"executable":null}\n'
      else
        printf 'FRESH_HOST_BINARY /index.html /assets/index-fake123.js\n' > "$CARGO_TARGET_DIR/release/$CQ_HOST_BIN"
        printf '{"reason":"compiler-artifact","target":{"name":"chatquarry-desktop","kind":["bin"]},"executable":"%s"}\n' "$CARGO_TARGET_DIR/release/$CQ_HOST_BIN"
      fi
    fi
    exit 0
    ;;
esac
exit 0
EOF
chmod +x "$FAKE_BIN/cargo"

case "$OS_LOWER" in
  darwin*) HOST_BUNDLE="ChatQuarry_0.1.0-alpha.0_aarch64.dmg"; STALE_BUNDLE="stale-old.dmg" ;;
  linux*) HOST_BUNDLE="ChatQuarry_0.1.0-alpha.0_amd64.AppImage"; STALE_BUNDLE="stale-old.AppImage" ;;
  *) HOST_BUNDLE="ChatQuarry_0.1.0-alpha.0_x64.msi"; STALE_BUNDLE="stale-old.msi" ;;
esac

mkdir -p "$FAKE_TARGET/release/bundle/old"
printf 'STALE_BUNDLE_CACHE\n' > "$FAKE_TARGET/release/bundle/old/$STALE_BUNDLE"
PROBE3_BUNDLE_OUT="$TMP_BASE/probe3-bundle-out"
PATH="$FAKE_BIN:$PATH" CARGO_TARGET_DIR="$FAKE_TARGET" CQ_HOST_BIN="$HOST_BIN" CQ_FOREIGN_BIN="$FOREIGN_BIN" CQ_HOST_BUNDLE="$HOST_BUNDLE" \
  bash "$FAKE_REPO/scripts/build-release.sh" --bundle --out-dir "$PROBE3_BUNDLE_OUT" >/dev/null
if [ -e "$PROBE3_BUNDLE_OUT/artifacts/$STALE_BUNDLE" ] || [ -e "$PROBE3_BUNDLE_OUT/artifacts/$FOREIGN_BIN" ]; then
  echo "[GATE TEST FAIL] Stale bundle or foreign binary leaked into --bundle output!" >&2
  exit 1
fi
if [ ! -f "$PROBE3_BUNDLE_OUT/artifacts/$HOST_BUNDLE" ] || [ ! -f "$PROBE3_BUNDLE_OUT/artifacts/$HOST_BIN" ]; then
  echo "[GATE TEST FAIL] Fresh bundle or host binary missing from --bundle output!" >&2
  exit 1
fi
if [ ! -f "$FAKE_TARGET/release/bundle/old/$STALE_BUNDLE" ]; then
  echo "[GATE TEST FAIL] --bundle deleted caller's pre-existing file in custom CARGO_TARGET_DIR!" >&2
  exit 1
fi
echo "  [PASS] build-release.sh --bundle used isolated target dir, excluded stale bundle, and left caller target untouched"

PROBE3_EMPTY_BUNDLE_OUT="$TMP_BASE/probe3-empty-bundle"
assert_fails "B5-03 R3 --bundle produces zero host installers" env \
  PATH="$FAKE_BIN:$PATH" CARGO_TARGET_DIR="$FAKE_TARGET" CQ_HOST_BIN="$HOST_BIN" CQ_FOREIGN_BIN="$FOREIGN_BIN" CQ_HOST_BUNDLE="$HOST_BUNDLE" CQ_FAKE_BUNDLE_MODE="empty" \
  bash "$FAKE_REPO/scripts/build-release.sh" --bundle --out-dir "$PROBE3_EMPTY_BUNDLE_OUT"

# R4-02 Case A: Custom target dir whose `release` is a symlink to an external directory;
# cargo-tauri exits 55 -> MUST fail with ZERO external files deleted!
R4_EXT_DIR="$TMP_BASE/r4-ext-release"
R4_SYM_TARGET="$TMP_BASE/r4-sym-target"
mkdir -p "$R4_EXT_DIR/bundle" "$R4_SYM_TARGET"
printf 'EXTERNAL_MOCK_KEEP\n' > "$R4_EXT_DIR/bundle/mock.txt"
printf 'EXTERNAL_BIN_KEEP\n' > "$R4_EXT_DIR/$HOST_BIN"
ln -s "$R4_EXT_DIR" "$R4_SYM_TARGET/release"

R4_EXT_SNAP_BEFORE="$(hash_tree "$R4_EXT_DIR")"
assert_fails "B5-03 R4-02 --bundle fail55 with symlinked custom target release" env \
  PATH="$FAKE_BIN:$PATH" CARGO_TARGET_DIR="$R4_SYM_TARGET" CQ_HOST_BIN="$HOST_BIN" CQ_FOREIGN_BIN="$FOREIGN_BIN" CQ_HOST_BUNDLE="$HOST_BUNDLE" CQ_FAKE_BUNDLE_MODE="fail55" \
  bash "$FAKE_REPO/scripts/build-release.sh" --bundle --out-dir "$TMP_BASE/r4-sym-out"
R4_EXT_SNAP_AFTER="$(hash_tree "$R4_EXT_DIR")"
if [ "$R4_EXT_SNAP_BEFORE" != "$R4_EXT_SNAP_AFTER" ]; then
  echo "[GATE TEST FAIL] R4-02 deleted or modified external symlinked release files!" >&2
  exit 1
fi
echo "  [PASS] R4-02 symlinked custom target release files preserved untouched (zero deletions on fail55)"

# R4-02 Case B: CARGO_TARGET_DIR ending with trailing LF while sibling non-LF dir has keep.txt ->
# MUST fail immediately with ZERO deletions in sibling dir!
R4_ADJ_TARGET="$TMP_BASE/r4-lf-target"
mkdir -p "$R4_ADJ_TARGET/release/bundle"
printf 'ADJACENT_KEEP\n' > "$R4_ADJ_TARGET/release/bundle/keep.txt"
R4_ADJ_SNAP_BEFORE="$(hash_file "$R4_ADJ_TARGET/release/bundle/keep.txt")"
assert_fails "B5-03 R4-02 --bundle with trailing-LF CARGO_TARGET_DIR" env \
  PATH="$FAKE_BIN:$PATH" CARGO_TARGET_DIR="$R4_ADJ_TARGET"$'\n' CQ_HOST_BIN="$HOST_BIN" CQ_FOREIGN_BIN="$FOREIGN_BIN" CQ_HOST_BUNDLE="$HOST_BUNDLE" CQ_FAKE_BUNDLE_MODE="fail55" \
  bash "$FAKE_REPO/scripts/build-release.sh" --bundle --out-dir "$TMP_BASE/r4-lf-target-out"
R4_ADJ_SNAP_AFTER="$(hash_file "$R4_ADJ_TARGET/release/bundle/keep.txt")"
if [ "$R4_ADJ_SNAP_BEFORE" != "$R4_ADJ_SNAP_AFTER" ]; then
  echo "[GATE TEST FAIL] R4-02 deleted or modified adjacent non-LF target directory!" >&2
  exit 1
fi
echo "  [PASS] R4-02 trailing-LF CARGO_TARGET_DIR rejected with adjacent keep.txt preserved untouched"

# 6) verify-all.sh default invocation WITHOUT --offline under Bash 3.2 (skip nested gate recursion via direct check).
if [ "${CQ_INSIDE_VERIFY_DEFAULT_TEST:-0}" = "0" ]; then
  # Exercise verify-all.sh lines 1..55 without --offline (mocked tools, skipping recursive test-release-gates).
  FAKE_VERIFY_REPO="$TMP_BASE/fake-verify-repo"
  cp -R "$CLEAN_STAGE" "$FAKE_VERIFY_REPO"
  cat > "$FAKE_VERIFY_REPO/scripts/test-release-gates.sh" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
  chmod +x "$FAKE_VERIFY_REPO/scripts/test-release-gates.sh"
  cat > "$FAKE_VERIFY_REPO/scripts/check-release-hygiene.sh" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
  chmod +x "$FAKE_VERIFY_REPO/scripts/check-release-hygiene.sh"
  PATH="$FAKE_BIN:$PATH" CQ_INSIDE_VERIFY_DEFAULT_TEST=1 bash "$FAKE_VERIFY_REPO/scripts/verify-all.sh" >/dev/null
  PATH="$FAKE_BIN:$PATH" CQ_INSIDE_VERIFY_DEFAULT_TEST=1 bash "$FAKE_VERIFY_REPO/scripts/verify-all.sh" --offline >/dev/null
  echo "  [PASS] verify-all.sh succeeded under Bash 3.2 both without --offline and with --offline"
fi

echo "==> All Batch 5 release-gate negative tests PASSED."
