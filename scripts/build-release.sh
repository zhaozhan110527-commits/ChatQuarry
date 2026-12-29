#!/usr/bin/env bash
# Local production release build & SHA-256 checksum generator (unsigned technical preview).
# - Compatible with macOS system Bash 3.2 (`set -u` safe without empty-array expansion).
# - Rejects newlines/control characters (in `--out-dir` and `CARGO_TARGET_DIR`), `..` traversal
#   after non-existent path segments (`missing/../vault`), existing non-empty directories,
#   symlinks, and any vault/key/pre-restore ancestor or alias BEFORE creating any directory.
# - Builds Vite frontend first, then compiles `chatquarry-desktop` with `--features custom-protocol`
#   and captures Cargo's authoritative `compiler-artifact.executable` (respecting `CARGO_TARGET_DIR`
#   and host binary convention — never picking up stale or cross-platform `.exe` leftovers).
# - For `--bundle`, allocates an exclusive clean temporary Cargo target directory created by this
#   run and removes ONLY that temporary directory on exit (never deleting user/external files).
# - Verifies active `custom-protocol` feature and embedded frontend entrypoint bytes.
# - Hashes ONLY artifacts explicitly built by this run into `<out-dir>/SHA256SUMS.txt` using
#   `artifacts/<file>` relative paths verifiable directly from `<out-dir>`.
# - Does NOT sign binaries or publish to GitHub.
#
# Usage:
#   bash scripts/build-release.sh [--out-dir <dir>] [--bundle] [--offline]
set -euo pipefail

CALLER_PWD="$(pwd)"
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"

RAW_OUT_DIR=""
RUN_BUNDLE=0
CARGO_EXTRA_FLAGS=()

while [ "$#" -gt 0 ]; do
  case "$1" in
    --out-dir)
      RAW_OUT_DIR="$2"
      shift 2
      ;;
    --bundle)
      RUN_BUNDLE=1
      shift
      ;;
    --offline)
      CARGO_EXTRA_FLAGS+=("--offline")
      export CARGO_NET_OFFLINE=true
      shift
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

# Reject newline / carriage-return control characters immediately before any command substitution.
case "$RAW_OUT_DIR" in
  *$'\n'*|*$'\r'*)
    echo "Refusing --out-dir containing newline or carriage-return characters." >&2
    exit 1
    ;;
esac

if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  case "$CARGO_TARGET_DIR" in
    *$'\n'*|*$'\r'*)
      echo "Refusing CARGO_TARGET_DIR containing newline or carriage-return characters." >&2
      exit 1
      ;;
  esac
fi

PYTHON_BIN=""
if command -v python3 >/dev/null 2>&1; then
  PYTHON_BIN="python3"
elif command -v python >/dev/null 2>&1; then
  PYTHON_BIN="python"
else
  echo "python3 (or python) is required." >&2
  exit 1
fi

# Windows Python prints CRLF line endings; command substitution strips only the
# trailing LF, leaving a CR glued to the end of every captured path (which then
# breaks `cp "$path"` on Windows). Strip CR from Python-captured values below.
# This cannot mangle a legitimate path: CR in paths is rejected above and in
# each Python helper before it prints.
strip_cr() {
  printf '%s' "$1" | tr -d '\r'
}

VERSION="$(sed -n 's/^version = "\([^"]*\)"$/\1/p' "$ROOT_DIR/Cargo.toml" | head -n 1)"
if [ -z "$VERSION" ]; then
  echo "Failed to read workspace version from Cargo.toml" >&2
  exit 1
fi

if [ -z "$RAW_OUT_DIR" ]; then
  RAW_OUT_DIR="$ROOT_DIR/dist-release/v$VERSION"
fi

# Resolve --out-dir relative to caller's CWD using forward component walk (rejecting `..`/`.`
# after non-existent segments) and enforce canonical ancestor/symlink/non-empty/newline guards
# BEFORE creating any directory or running any build.
OUT_DIR="$("$PYTHON_BIN" - "$CALLER_PWD" "$RAW_OUT_DIR" <<'PY'
import os
import stat
import sys
from pathlib import Path

caller_cwd = Path(sys.argv[1])
raw_out_str = sys.argv[2]

if not raw_out_str or any(ch in raw_out_str for ch in ("\n", "\r", "\x00")):
    print("Refusing empty --out-dir or path containing newline/NUL control characters.", file=sys.stderr)
    sys.exit(1)

raw_out = Path(raw_out_str)
abs_out = raw_out if raw_out.is_absolute() else (caller_cwd / raw_out)


def resolve_safe_dest(path: Path) -> Path:
    parts = path.parts
    if not parts:
        print("Refusing empty --out-dir path.", file=sys.stderr)
        sys.exit(1)
    cur = Path(parts[0])
    in_missing_tail = False
    total = len(parts)
    for idx in range(1, total):
        part = parts[idx]
        is_last = idx == total - 1
        if part == ".":
            if in_missing_tail:
                print(f"Refusing '.' after non-existent path segment: {path}", file=sys.stderr)
                sys.exit(1)
            continue
        if part == "..":
            if in_missing_tail:
                print(f"Refusing '..' traversal after non-existent path segment: {path}", file=sys.stderr)
                sys.exit(1)
            cur = Path(os.path.realpath(cur)).parent
            continue

        nxt = cur / part
        if in_missing_tail:
            cur = nxt
            continue

        if os.path.lexists(nxt):
            st = os.lstat(nxt)
            if stat.S_ISLNK(st.st_mode):
                if is_last:
                    print(f"Refusing symlink output directory: {nxt}", file=sys.stderr)
                    sys.exit(1)
                resolved_link = Path(os.path.realpath(nxt))
                if not resolved_link.exists():
                    print(f"Refusing dangling symlink component in output path: {nxt}", file=sys.stderr)
                    sys.exit(1)
                cur = resolved_link
            else:
                cur = Path(os.path.realpath(nxt))
        else:
            cur = Path(os.path.realpath(cur)) / part
            in_missing_tail = True

    if ".." in cur.parts or "." in cur.parts:
        print(f"Refusing unnormalized output path: {cur}", file=sys.stderr)
        sys.exit(1)
    return cur


resolved = resolve_safe_dest(abs_out)
resolved_str = str(resolved)
if any(ch in resolved_str for ch in ("\n", "\r", "\x00")):
    print("Refusing resolved output path containing newline/NUL control characters.", file=sys.stderr)
    sys.exit(1)

if os.path.lexists(resolved):
    st_res = os.lstat(resolved)
    if stat.S_ISLNK(st_res.st_mode):
        print(f"Refusing symlink output directory: {resolved}", file=sys.stderr)
        sys.exit(1)
    if not stat.S_ISDIR(st_res.st_mode):
        print(f"Output path exists and is not a directory: {resolved}", file=sys.stderr)
        sys.exit(1)
    if any(resolved.iterdir()):
        print(
            f"Refusing non-empty output directory to prevent stale artifact mixing: {resolved}",
            file=sys.stderr,
        )
        sys.exit(1)

VAULT_MARKERS = {"archive.sqlite3", "archive.sqlite3-wal", "archive.sqlite3-shm", "vault.lock", "ipc.token", "ipc.sock", "ipc.lock"}
FORBIDDEN_DIR_NAMES = {".cq-keys", ".cq-pre-restore-backups", ".cq-runtime"}

for anc in [resolved, *resolved.parents]:
    anc_low = anc.name.casefold()
    if anc_low in FORBIDDEN_DIR_NAMES or anc_low.startswith(".cq-runtime-"):
        print(f"Refusing output directory inside protected ChatQuarry directory: {anc}", file=sys.stderr)
        sys.exit(1)
    if anc.exists() and anc.is_dir():
        for m in VAULT_MARKERS:
            if (anc / m).exists():
                print(f"Refusing output directory inside active vault directory: {anc}", file=sys.stderr)
                sys.exit(1)
        try:
            entries = list(anc.iterdir())
        except PermissionError:
            entries = []
        for entry in entries:
            low = entry.name.casefold()
            if low in VAULT_MARKERS:
                print(f"Refusing output directory inside active vault directory: {anc}", file=sys.stderr)
                sys.exit(1)
            if low.startswith("vault-") and low.endswith(".key"):
                print(f"Refusing output directory inside key directory: {anc}", file=sys.stderr)
                sys.exit(1)

print(resolved_str)
PY
)"
OUT_DIR="$(strip_cr "$OUT_DIR")"

cd "$ROOT_DIR"

sha256_tree() {
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$@"
  elif command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$@"
  else
    echo "Neither shasum nor sha256sum is available." >&2
    exit 1
  fi
}

OS_NAME="$(uname -s)"
ARCH_NAME="$(uname -m)"
OS_LOWER="$(printf '%s' "$OS_NAME" | tr '[:upper:]' '[:lower:]')"
case "$OS_LOWER" in
  darwin*|linux*)
    EXPECTED_BIN_NAME="chatquarry-desktop"
    ;;
  mingw*|msys*|cygwin*|windows*)
    EXPECTED_BIN_NAME="chatquarry-desktop.exe"
    ;;
  *)
    echo "Unsupported host OS for release binary naming: $OS_NAME" >&2
    exit 1
    ;;
esac

echo "==> [1/6] Running release hygiene gate"
bash scripts/check-release-hygiene.sh

echo "==> [2/6] Building desktop production frontend (apps/desktop/dist)"
pnpm build:desktop

FRONTEND_ENTRY="$("$PYTHON_BIN" - "$ROOT_DIR/apps/desktop/dist/index.html" <<'PY'
import re
import sys
from pathlib import Path

html_path = Path(sys.argv[1])
if not html_path.is_file():
    print(f"Missing built frontend entrypoint: {html_path}", file=sys.stderr)
    sys.exit(1)
html = html_path.read_text(encoding="utf-8")
m = re.search(r'src="(/assets/index-[^"]+\.js)"', html)
if not m:
    print("Could not find hashed Vite JS entry (/assets/index-*.js) in dist/index.html", file=sys.stderr)
    sys.exit(1)
print(m.group(1))
PY
)"
FRONTEND_ENTRY="$(strip_cr "$FRONTEND_ENTRY")"
echo "    Frontend production entry: $FRONTEND_ENTRY"

echo "==> [3/6] Verifying Tauri custom-protocol production feature graph and Cargo target dir"
FEATURE_TREE="$(cargo tree -p chatquarry-desktop --features custom-protocol -f '{p} [{f}]' --depth 1 --locked ${CARGO_EXTRA_FLAGS[@]+"${CARGO_EXTRA_FLAGS[@]}"})"
if ! printf '%s\n' "$FEATURE_TREE" | grep -q 'chatquarry-desktop .*\[.*custom-protocol.*\]'; then
  echo "chatquarry-desktop missing custom-protocol feature" >&2
  exit 1
fi
if ! printf '%s\n' "$FEATURE_TREE" | grep -q 'tauri .*\[.*custom-protocol.*\]'; then
  echo "tauri dependency missing custom-protocol feature" >&2
  exit 1
fi

CARGO_TARGET_ROOT="$("$PYTHON_BIN" - "$(cargo metadata --no-deps --format-version 1 --locked ${CARGO_EXTRA_FLAGS[@]+"${CARGO_EXTRA_FLAGS[@]}"})" <<'PY'
import json
import os
import sys

meta = json.loads(sys.argv[1])
tdir = meta.get("target_directory")
if not tdir or any(ch in tdir for ch in ("\n", "\r", "\x00")):
    print("cargo metadata returned missing or unsafe target_directory", file=sys.stderr)
    sys.exit(1)
real_tdir = os.path.realpath(tdir)
if any(ch in real_tdir for ch in ("\n", "\r", "\x00")):
    print("Resolved Cargo target_directory contains unsafe control characters", file=sys.stderr)
    sys.exit(1)
print(real_tdir)
PY
)"
CARGO_TARGET_ROOT="$(strip_cr "$CARGO_TARGET_ROOT")"

BUILT_ARTIFACTS=()
BUILT_BIN_PATH=""
BUNDLE_TARGET_DIR=""
BUILD_LOG_JSON=""

cleanup_temp_resources() {
  if [ -n "$BUILD_LOG_JSON" ]; then
    rm -f "$BUILD_LOG_JSON"
  fi
  if [ -n "$BUNDLE_TARGET_DIR" ]; then
    rm -rf "$BUNDLE_TARGET_DIR"
  fi
}
trap cleanup_temp_resources EXIT

if [ "$RUN_BUNDLE" -eq 1 ]; then
  echo "==> [4/6] Building production Tauri installers (--bundle) in isolated clean target dir"
  if ! command -v cargo-tauri >/dev/null 2>&1; then
    echo "cargo-tauri CLI is not installed; install tauri-cli to produce platform installers." >&2
    exit 1
  fi
  # Allocate an exclusive empty Cargo target directory for this invocation so we NEVER touch
  # or delete any file in the caller's target/ or custom CARGO_TARGET_DIR (R4-02).
  BUNDLE_TARGET_DIR="$(mktemp -d "${TMPDIR:-/tmp}/cq-bundle-target.XXXXXX")"
  BUNDLE_TARGET_REAL="$("$PYTHON_BIN" -c 'import os, sys; p = os.path.realpath(sys.argv[1]); assert "\n" not in p and "\r" not in p; print(p)' "$BUNDLE_TARGET_DIR")"
  BUNDLE_TARGET_REAL="$(strip_cr "$BUNDLE_TARGET_REAL")"

  (cd "$ROOT_DIR/apps/desktop/src-tauri" && CARGO_TARGET_DIR="$BUNDLE_TARGET_REAL" cargo tauri build -- --locked ${CARGO_EXTRA_FLAGS[@]+"${CARGO_EXTRA_FLAGS[@]}"})

  # Verify freshly built host binary & host installer artifacts strictly inside BUNDLE_TARGET_REAL
  # with zero symlink components escaping BUNDLE_TARGET_REAL.
  COLLECTED_BUNDLE_FILES="$("$PYTHON_BIN" - "$BUNDLE_TARGET_REAL" "$EXPECTED_BIN_NAME" "$OS_LOWER" <<'PY'
import os
import stat
import sys
from pathlib import Path

troot = Path(os.path.realpath(sys.argv[1]))
expected_bin = sys.argv[2]
os_lower = sys.argv[3]


def assert_contained_no_symlinks(target_path: Path, expect_dir: bool) -> Path:
    rel = target_path.relative_to(troot)
    walk = troot
    for idx, part in enumerate(rel.parts):
        walk = walk / part
        st = os.lstat(walk)
        if stat.S_ISLNK(st.st_mode):
            print(f"Refusing symlink inside bundle target dir: {walk}", file=sys.stderr)
            sys.exit(1)
        is_last = idx == len(rel.parts) - 1
        if is_last:
            if expect_dir and not stat.S_ISDIR(st.st_mode):
                print(f"Expected directory: {walk}", file=sys.stderr)
                sys.exit(1)
            if not expect_dir and not stat.S_ISREG(st.st_mode):
                print(f"Expected regular file: {walk}", file=sys.stderr)
                sys.exit(1)
        else:
            if not stat.S_ISDIR(st.st_mode):
                print(f"Expected intermediate directory: {walk}", file=sys.stderr)
                sys.exit(1)
    real_p = Path(os.path.realpath(walk))
    if troot not in real_p.parents:
        print(f"Path escapes isolated bundle target dir: {real_p}", file=sys.stderr)
        sys.exit(1)
    return real_p


bin_path = assert_contained_no_symlinks(troot / "release" / expected_bin, expect_dir=False)
bundle_root = assert_contained_no_symlinks(troot / "release" / "bundle", expect_dir=True)

if os_lower.startswith("darwin"):
    allowed_exts = (".dmg",)
elif os_lower.startswith("linux"):
    allowed_exts = (".appimage", ".deb")
else:
    allowed_exts = (".msi", ".exe")

bundles: list[Path] = []
for dirpath, dirnames, filenames in os.walk(bundle_root, topdown=True, followlinks=False):
    cur = Path(dirpath)
    for d in list(dirnames):
        st = os.lstat(cur / d)
        if stat.S_ISLNK(st.st_mode):
            print(f"Refusing symlink directory inside bundle output: {cur / d}", file=sys.stderr)
            sys.exit(1)
    for f in sorted(filenames):
        fp = cur / f
        if f.lower().endswith(allowed_exts):
            bundles.append(assert_contained_no_symlinks(fp, expect_dir=False))

if not bundles:
    print("cargo tauri build completed but produced zero host-platform installer artifacts.", file=sys.stderr)
    sys.exit(1)

print("BIN:" + str(bin_path))
for b in sorted(bundles, key=lambda p: p.name):
    print("BUNDLE:" + str(b))
PY
)"
  COLLECTED_BUNDLE_FILES="$(strip_cr "$COLLECTED_BUNDLE_FILES")"

  mkdir -p "$OUT_DIR/artifacts"
  while IFS= read -r line; do
    case "$line" in
      BIN:*)
        BUILT_BIN_PATH="${line#BIN:}"
        ;;
      BUNDLE:*)
        bfile="${line#BUNDLE:}"
        bname="$(basename "$bfile")"
        cp "$bfile" "$OUT_DIR/artifacts/$bname"
        BUILT_ARTIFACTS+=("artifacts/$bname")
        ;;
    esac
  done <<< "$COLLECTED_BUNDLE_FILES"

  if [ -z "$BUILT_BIN_PATH" ]; then
    echo "Failed to resolve freshly built bundle binary path." >&2
    exit 1
  fi
else
  echo "==> [4/6] Building Rust production release binaries (--features custom-protocol)"
  cargo build -p cq-core --release --locked ${CARGO_EXTRA_FLAGS[@]+"${CARGO_EXTRA_FLAGS[@]}"}

  BUILD_LOG_JSON="$(mktemp "${TMPDIR:-/tmp}/cq-cargo-build.XXXXXX")"

  cargo build -p chatquarry-desktop --release --features custom-protocol --locked ${CARGO_EXTRA_FLAGS[@]+"${CARGO_EXTRA_FLAGS[@]}"} --message-format=json-render-diagnostics > "$BUILD_LOG_JSON"

  BUILT_BIN_PATH="$("$PYTHON_BIN" - "$BUILD_LOG_JSON" "$CARGO_TARGET_ROOT" "$EXPECTED_BIN_NAME" <<'PY'
import json
import os
import stat
import sys
from pathlib import Path

log_path = Path(sys.argv[1])
target_root = Path(os.path.realpath(sys.argv[2]))
expected_name = sys.argv[3]

executables: list[Path] = []
for raw in log_path.read_text(encoding="utf-8").splitlines():
    raw = raw.strip()
    if not raw or not raw.startswith("{"):
        continue
    try:
        msg = json.loads(raw)
    except json.JSONDecodeError:
        continue
    if msg.get("reason") != "compiler-artifact":
        continue
    target = msg.get("target") or {}
    if target.get("name") != "chatquarry-desktop":
        continue
    kinds = target.get("kind") or []
    if "bin" not in kinds:
        continue
    exe = msg.get("executable")
    if exe:
        executables.append(Path(exe))

if len(executables) != 1:
    print(
        f"Expected exactly 1 chatquarry-desktop bin executable from Cargo, found {len(executables)}: {executables}",
        file=sys.stderr,
    )
    sys.exit(1)

exe_path = executables[0]
try:
    st = os.lstat(exe_path)
except OSError as exc:
    print(f"Cargo executable missing or unreadable: {exe_path} ({exc})", file=sys.stderr)
    sys.exit(1)

if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
    print(f"Cargo executable is not a regular non-symlink file: {exe_path}", file=sys.stderr)
    sys.exit(1)

if exe_path.name != expected_name:
    print(
        f"Cargo executable filename mismatch for host OS: expected {expected_name}, got {exe_path.name}",
        file=sys.stderr,
    )
    sys.exit(1)

real_exe = Path(os.path.realpath(exe_path))
if target_root not in real_exe.parents:
    print(f"Cargo executable escapes active target directory ({target_root}): {real_exe}", file=sys.stderr)
    sys.exit(1)

print(str(real_exe))
PY
)"
  BUILT_BIN_PATH="$(strip_cr "$BUILT_BIN_PATH")"
fi

mkdir -p "$OUT_DIR/artifacts"
cp "$BUILT_BIN_PATH" "$OUT_DIR/artifacts/$EXPECTED_BIN_NAME"
BUILT_ARTIFACTS+=("artifacts/$EXPECTED_BIN_NAME")

echo "==> [5/6] Verifying embedded production frontend assets inside $EXPECTED_BIN_NAME"
# FRONTEND_ENTRY is a web path (/assets/index-*.js), not a filesystem path.
# Git Bash/MSYS rewrites leading-slash arguments to native Windows programs
# (e.g. C:/Program Files/Git/assets/...), so pass it without the leading
# slash and restore it in Python; also disable MSYS conversion for this
# invocation only (other native calls still need POSIX->Windows conversion).
MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' \
  "$PYTHON_BIN" - "$OUT_DIR/artifacts/$EXPECTED_BIN_NAME" "${FRONTEND_ENTRY#/}" <<'PY'
import sys
from pathlib import Path

bin_path = Path(sys.argv[1])
entry = ("/" + sys.argv[2].lstrip("/")).encode("utf-8")
data = bin_path.read_bytes()

if b"/index.html" not in data:
    print(f"Production binary {bin_path.name} does not contain embedded /index.html asset!", file=sys.stderr)
    sys.exit(1)
if entry not in data:
    print(
        f"Production binary {bin_path.name} does not contain current Vite entrypoint {entry.decode()}!",
        file=sys.stderr,
    )
    sys.exit(1)
print(f"    Verified embedded /index.html and {entry.decode()} in {bin_path.name}")
PY

echo "==> [6/6] Writing RELEASE_METADATA.txt and verifying SHA256SUMS.txt"
RUST_VER="$(rustc --version)"
NODE_VER="$(node --version)"
PNPM_VER="$(pnpm --version)"

cat > "$OUT_DIR/RELEASE_METADATA.txt" <<EOF
product=ChatQuarry
version=$VERSION
build_host_os=$OS_NAME
build_host_arch=$ARCH_NAME
rustc=$RUST_VER
node=$NODE_VER
pnpm=$PNPM_VER
tauri_production_feature=custom-protocol
embedded_frontend_entry=$FRONTEND_ENTRY
signing_status=unsigned_technical_preview
platform_adapters_status=experimental
platform_adapters_evidence=synthetic_only
real_export_verified=false
notice=Unsigned technical preview build. SHA-256 verifies file integrity only and does not replace OS code signing or notarization.
EOF

if [ "${#BUILT_ARTIFACTS[@]}" -eq 0 ]; then
  echo "No build artifacts recorded for SHA256SUMS.txt" >&2
  exit 1
fi

(
  cd "$OUT_DIR"
  sha256_tree "${BUILT_ARTIFACTS[@]}" > "$OUT_DIR/SHA256SUMS.txt"
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 -c SHA256SUMS.txt
  else
    sha256sum -c SHA256SUMS.txt
  fi
)

echo "==> Release preview artifacts ready at: $OUT_DIR"
