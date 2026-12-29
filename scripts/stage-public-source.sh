#!/usr/bin/env bash
# Stage a clean public source tree STRICTLY from `scripts/public-files.manifest`,
# refusing symlinks (including intermediate source directories and manifest paths),
# control characters/newlines in destination paths, `..` traversal after non-existent
# path segments (`missing/../vault`), unsafe destination paths (vault/key/pre-restore/
# repo-inside), or non-empty targets BEFORE creating any output, then verifying the
# staged tree with `scripts/check-release-hygiene.sh --strict-public`.
#
# Usage:
#   bash scripts/stage-public-source.sh <destination-dir>
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "Usage: bash scripts/stage-public-source.sh <destination-dir>" >&2
  exit 2
fi

CALLER_PWD="$(pwd)"
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
RAW_DEST="$1"

# Reject newline / carriage-return control characters immediately before any command substitution.
case "$RAW_DEST" in
  *$'\n'*|*$'\r'*)
    echo "Refusing destination path containing newline or carriage-return characters." >&2
    exit 1
    ;;
esac

PYTHON_BIN=""
if command -v python3 >/dev/null 2>&1; then
  PYTHON_BIN="python3"
elif command -v python >/dev/null 2>&1; then
  PYTHON_BIN="python"
else
  echo "python3 (or python) is required." >&2
  exit 1
fi

# Perform ALL destination guards AND ALL source manifest/symlink/containment validations
# atomically in Python BEFORE creating any destination directory or copying a single file.
DEST_DIR="$("$PYTHON_BIN" - "$ROOT_DIR" "$CALLER_PWD" "$RAW_DEST" <<'PY'
import os
import shutil
import stat
import sys
from pathlib import Path

root_raw = Path(sys.argv[1])
caller_cwd = Path(sys.argv[2])
raw_dest_str = sys.argv[3]

if not raw_dest_str or any(ch in raw_dest_str for ch in ("\n", "\r", "\x00")):
    print("Refusing empty destination or path containing newline/NUL control characters.", file=sys.stderr)
    sys.exit(1)

root_real = Path(os.path.realpath(root_raw))
if not root_real.is_dir():
    print(f"Repository root is not a directory: {root_real}", file=sys.stderr)
    sys.exit(1)

raw_dest = Path(raw_dest_str)
abs_dest = raw_dest if raw_dest.is_absolute() else (caller_cwd / raw_dest)


def resolve_safe_dest(path: Path) -> Path:
    """Walk path components forward from root like POSIX namei.
    - Resolves `.` / `..` ONLY across already-existing real directories.
    - Follows existing symlinks via realpath so symlink aliases to vault/key/repo dirs are caught.
    - Rejects any `..` or `.` component appearing AFTER the first non-existent component
      (preventing `missing/../vault` from bypassing target checks before `mkdir`).
    - Refuses a final component that is itself a symlink.
    """
    parts = path.parts
    if not parts:
        print("Refusing empty destination path.", file=sys.stderr)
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
                    print(f"Refusing symlink destination: {nxt}", file=sys.stderr)
                    sys.exit(1)
                resolved_link = Path(os.path.realpath(nxt))
                if not resolved_link.exists():
                    print(f"Refusing dangling symlink component in destination path: {nxt}", file=sys.stderr)
                    sys.exit(1)
                cur = resolved_link
            else:
                cur = Path(os.path.realpath(nxt))
        else:
            cur = Path(os.path.realpath(cur)) / part
            in_missing_tail = True

    if ".." in cur.parts or "." in cur.parts:
        print(f"Refusing unnormalized destination path: {cur}", file=sys.stderr)
        sys.exit(1)
    return cur


resolved_dest = resolve_safe_dest(abs_dest)
resolved_dest_str = str(resolved_dest)
if any(ch in resolved_dest_str for ch in ("\n", "\r", "\x00")):
    print("Refusing resolved destination path containing newline/NUL control characters.", file=sys.stderr)
    sys.exit(1)

# Re-check final resolved target itself (symlink, non-dir, non-empty).
if os.path.lexists(resolved_dest):
    st_dest = os.lstat(resolved_dest)
    if stat.S_ISLNK(st_dest.st_mode):
        print(f"Refusing symlink destination: {resolved_dest}", file=sys.stderr)
        sys.exit(1)
    if not stat.S_ISDIR(st_dest.st_mode):
        print(f"Destination exists and is not a directory: {resolved_dest}", file=sys.stderr)
        sys.exit(1)
    if any(resolved_dest.iterdir()):
        print(
            f"Destination already exists and is non-empty (refusing to mix files): {resolved_dest}",
            file=sys.stderr,
        )
        sys.exit(1)

# Refuse inside repository root (both lexical canonical path AND physical device/inode samefile
# check so case-insensitive APFS/NTFS aliases like `SRC/nested` for `src` cannot escape, R5-01).
root_stat = os.stat(root_real)
root_dev_ino = (root_stat.st_dev, root_stat.st_ino)
if resolved_dest == root_real or root_real in resolved_dest.parents:
    print(f"Destination must be outside the repository root: {resolved_dest}", file=sys.stderr)
    sys.exit(1)

# Refuse active vault, key, or pre-restore backup directories (and any descendants/aliases),
# using casefolded name checks so case-insensitive volumes cannot bypass via `.CQ-KEYS` etc. (R5-01).
VAULT_MARKERS = {"archive.sqlite3", "archive.sqlite3-wal", "archive.sqlite3-shm", "vault.lock", "ipc.token", "ipc.sock", "ipc.lock"}
FORBIDDEN_DIR_NAMES = {".cq-keys", ".cq-pre-restore-backups", ".cq-runtime"}

for anc in [resolved_dest, *resolved_dest.parents]:
    anc_low = anc.name.casefold()
    if anc_low in FORBIDDEN_DIR_NAMES or anc_low.startswith(".cq-runtime-"):
        print(f"Refusing destination inside protected ChatQuarry directory: {anc}", file=sys.stderr)
        sys.exit(1)
    if anc.exists() and anc.is_dir():
        try:
            anc_stat = os.stat(anc)
        except OSError as exc:
            print(f"Cannot stat ancestor directory {anc}: {exc}", file=sys.stderr)
            sys.exit(1)
        if (anc_stat.st_dev, anc_stat.st_ino) == root_dev_ino:
            print(f"Destination resolves inside the repository root (physical match): {anc}", file=sys.stderr)
            sys.exit(1)
        for m in VAULT_MARKERS:
            if (anc / m).exists():
                print(f"Refusing destination inside active vault directory: {anc}", file=sys.stderr)
                sys.exit(1)
        try:
            entries = list(anc.iterdir())
        except PermissionError:
            entries = []
        for entry in entries:
            low = entry.name.casefold()
            if low in VAULT_MARKERS:
                print(f"Refusing destination inside active vault directory: {anc}", file=sys.stderr)
                sys.exit(1)
            if low.startswith("vault-") and low.endswith(".key"):
                print(f"Refusing destination inside key directory: {anc}", file=sys.stderr)
                sys.exit(1)


def verify_source_rel_path(rel: str) -> Path:
    if not rel or rel.startswith("/") or "\\" in rel or any(ch in rel for ch in ("\n", "\r", "\x00")):
        print(f"Unsafe manifest path: {rel!r}", file=sys.stderr)
        sys.exit(1)
    parts = Path(rel).parts
    if not parts or any(p in ("", ".", "..") for p in parts):
        print(f"Unsafe manifest path components: {rel!r}", file=sys.stderr)
        sys.exit(1)
    walk = root_real
    for idx, part in enumerate(parts):
        walk = walk / part
        try:
            st = os.lstat(walk)
        except OSError as exc:
            print(f"Source path missing or unreadable ({exc}): {walk.relative_to(root_real)}", file=sys.stderr)
            sys.exit(1)
        if stat.S_ISLNK(st.st_mode):
            print(f"Refusing symlink component in source tree: {walk.relative_to(root_real)}", file=sys.stderr)
            sys.exit(1)
        is_last = idx == len(parts) - 1
        if is_last:
            if not stat.S_ISREG(st.st_mode):
                print(f"Refusing non-regular source file: {rel}", file=sys.stderr)
                sys.exit(1)
        else:
            if not stat.S_ISDIR(st.st_mode):
                print(f"Expected directory component in source tree: {walk.relative_to(root_real)}", file=sys.stderr)
                sys.exit(1)
    real_file = Path(os.path.realpath(walk))
    if root_real not in real_file.parents:
        print(f"Source path escapes repository root: {rel} -> {real_file}", file=sys.stderr)
        sys.exit(1)
    return walk


# Validate scripts/public-files.manifest itself (including parent `scripts/`) before reading it.
manifest_file = verify_source_rel_path("scripts/public-files.manifest")

validated_sources: list[tuple[str, Path]] = []
seen: set[str] = set()
for raw in manifest_file.read_text(encoding="utf-8").splitlines():
    rel = raw.strip()
    if not rel or rel.startswith("#"):
        continue
    if rel in seen:
        print(f"Duplicate entry in scripts/public-files.manifest: {rel}", file=sys.stderr)
        sys.exit(1)
    seen.add(rel)
    src = verify_source_rel_path(rel)
    validated_sources.append((rel, src))

if not validated_sources:
    print("Manifest scripts/public-files.manifest is empty.", file=sys.stderr)
    sys.exit(1)

# Only create destination and copy files AFTER every single source & destination check passed.
resolved_dest.mkdir(parents=True, exist_ok=True)
for rel, src in validated_sources:
    dst = resolved_dest / rel
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src, dst, follow_symlinks=False)

print(f"==> Staged {len(validated_sources)} allowlisted public files into: {resolved_dest}", file=sys.stderr)
print(resolved_dest_str)
PY
)"

echo "==> Verifying staged public tree with --strict-public"
bash "$DEST_DIR/scripts/check-release-hygiene.sh" --strict-public --root "$DEST_DIR"

echo "==> Clean public source tree staged at: $DEST_DIR"
