#!/usr/bin/env bash
# Automated release hygiene, manifest allowlist, ZIP verification, privacy, and license gate.
#
# Usage:
#   bash scripts/check-release-hygiene.sh [--strict-public] [--root <dir>]
#
# Modes:
#   - Default (dev workspace): verifies every file in `scripts/public-files.manifest`, pinned
#     fixture ZIP hashes & contents, frozen migration checksum, license, experimental notices,
#     and rejects unexpected sensitive/internal files under public directories (apps, crates,
#     docs, migrations, scripts, tests, .github) while permitting local build caches and root
#     internal handoff docs preserved in the working directory.
#   - --strict-public (CI & staged public tree): recursively walks the ENTIRE tree (fail-closed
#     on any read error or symlink, including symlinks named `.git`), enforcing exact equality
#     with `scripts/public-files.manifest` and rejecting any unknown file, symlink, archive,
#     DB, log, key, internal doc, or cache.
set -euo pipefail

STRICT_PUBLIC=0
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --strict-public)
      STRICT_PUBLIC=1
      shift
      ;;
    --root)
      ROOT_DIR="$(cd "$2" && pwd)"
      shift 2
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

PYTHON_BIN=""
if command -v python3 >/dev/null 2>&1; then
  PYTHON_BIN="python3"
elif command -v python >/dev/null 2>&1; then
  PYTHON_BIN="python"
else
  echo "[HYGIENE FAIL] python3 (or python) is required for fail-closed hygiene inspection." >&2
  exit 1
fi

echo "==> Checking release hygiene in: $ROOT_DIR (strict_public=$STRICT_PUBLIC)"

"$PYTHON_BIN" - "$ROOT_DIR" "$STRICT_PUBLIC" <<'PY'
import fnmatch
import hashlib
import os
import re
import stat
import sys
import zipfile
from pathlib import Path

root = Path(sys.argv[1]).resolve()
strict_public = sys.argv[2] == "1"

errors: list[str] = []


def fail(msg: str) -> None:
    errors.append(msg)
    print(f"[HYGIENE FAIL] {msg}", file=sys.stderr)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def verify_no_symlink_chain(rel: str) -> bool:
    parts = Path(rel).parts
    if not parts or any(p in ("", ".", "..") for p in parts):
        fail(f"Unsafe relative path: {rel}")
        return False
    walk = root
    for idx, part in enumerate(parts):
        walk = walk / part
        try:
            st = os.lstat(walk)
        except OSError as exc:
            fail(f"Path missing or unreadable ({exc}): {walk.relative_to(root)}")
            return False
        if stat.S_ISLNK(st.st_mode):
            fail(f"Symlink component forbidden in public tree: {walk.relative_to(root)}")
            return False
        is_last = idx == len(parts) - 1
        if is_last:
            if not stat.S_ISREG(st.st_mode):
                fail(f"Expected regular file: {rel}")
                return False
        else:
            if not stat.S_ISDIR(st.st_mode):
                fail(f"Expected real directory component: {walk.relative_to(root)}")
                return False
    real_target = Path(os.path.realpath(walk))
    if root not in real_target.parents:
        fail(f"Path escapes repository root: {rel}")
        return False
    return True


# Dynamically assembled patterns so this script itself never embeds literal forbidden markers.
PAT_MAC = "/" + "Users/"
PAT_WIN = "C:\\" + "Users\\"
PAT_PRIVKEY = "-----BEGIN " + "PRIVATE KEY-----"
PAT_RSAKEY = "-----BEGIN RSA " + "PRIVATE KEY-----"
PAT_ECKEY = "-----BEGIN EC " + "PRIVATE KEY-----"
PAT_OPENSSH = "-----BEGIN OPENSSH " + "PRIVATE KEY-----"
SECRET_MARKERS = (PAT_MAC, PAT_WIN, PAT_PRIVKEY, PAT_RSAKEY, PAT_ECKEY, PAT_OPENSSH)

FORBIDDEN_EXTS = {
    ".sqlite",
    ".sqlite3",
    ".sqlite3-wal",
    ".sqlite3-shm",
    ".db",
    ".db-wal",
    ".db-shm",
    ".log",
    ".key",
    ".pem",
    ".p12",
    ".pfx",
    ".patch",
    ".dmg",
    ".msi",
    ".exe",
    ".appimage",
    ".deb",
    ".rpm",
}

FORBIDDEN_EXACT_NAMES = {
    "vault.lock",
    ".cq-keys",
    ".cq-pre-restore-backups",
    ".cq-runtime",
    "ipc.token",
    "ipc.sock",
    "ipc.lock",
    ".env",
    ".ds_store",
    "thumbs.db",
    "confirm_v01.md",
    "relay_note.md",
}

FORBIDDEN_NAME_GLOBS = (
    ".env.*",
    ".cq-runtime-*",
    "audit*.md",
    "batch_*.md",
    "batch_*.patch",
    "ext_*.patch",
    "framework_*.md",
)

BINARY_EXTS = {".png", ".icns", ".ico", ".zip"}

# 1. Load explicit public file manifest and pinned synthetic fixture ZIP hashes (checking parent chains).
if not verify_no_symlink_chain("scripts/public-files.manifest"):
    sys.exit(1)
if not verify_no_symlink_chain("scripts/fixture-zips.sha256"):
    sys.exit(1)

manifest_path = root / "scripts" / "public-files.manifest"
fixture_sha_path = root / "scripts" / "fixture-zips.sha256"

manifest_entries: list[str] = []
for raw_line in manifest_path.read_text(encoding="utf-8").splitlines():
    line = raw_line.strip()
    if not line or line.startswith("#"):
        continue
    if line.startswith("/") or ".." in Path(line).parts or "\\" in line:
        fail(f"Unsafe path in scripts/public-files.manifest: {line}")
        continue
    manifest_entries.append(line)

if len(manifest_entries) != len(set(manifest_entries)):
    fail("Duplicate entries detected in scripts/public-files.manifest")

manifest_set = set(manifest_entries)

pinned_zips: dict[str, str] = {}
for raw_line in fixture_sha_path.read_text(encoding="utf-8").splitlines():
    line = raw_line.strip()
    if not line or line.startswith("#"):
        continue
    parts = line.split()
    if len(parts) != 2 or not re.fullmatch(r"[0-9a-f]{64}", parts[0]):
        fail(f"Malformed line in scripts/fixture-zips.sha256: {line}")
        continue
    digest, rel = parts
    pinned_zips[rel] = digest

if not pinned_zips:
    fail("scripts/fixture-zips.sha256 has no pinned fixture entries")

for zrel in pinned_zips:
    if zrel not in manifest_set:
        fail(f"Pinned fixture ZIP missing from scripts/public-files.manifest: {zrel}")


def is_forbidden_name(name: str) -> bool:
    low = name.lower()
    if low in FORBIDDEN_EXACT_NAMES:
        return True
    for pat in FORBIDDEN_NAME_GLOBS:
        if fnmatch.fnmatch(low, pat):
            return True
    for ext in FORBIDDEN_EXTS:
        if low.endswith(ext):
            return True
    return False


def scan_text_bytes(rel: str, data: bytes) -> None:
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        if rel == "tests/fixtures/invalid/invalid_utf8.txt":
            return
        fail(f"Unexpected non-UTF-8 text file: {rel}")
        return
    for marker in SECRET_MARKERS:
        if marker in text:
            fail(f"Forbidden personal path or private key marker in: {rel}")


def verify_pinned_zip(rel: str, full: Path) -> None:
    expected = pinned_zips.get(rel)
    if expected is None:
        fail(f"Unapproved ZIP archive detected: {rel}")
        return
    actual = sha256_file(full)
    if actual != expected:
        fail(f"Pinned synthetic ZIP checksum mismatch for {rel}: expected {expected}, got {actual}")
        return
    try:
        with zipfile.ZipFile(full, "r") as zf:
            for info in zf.infolist():
                ename = info.filename
                if ename.startswith("/") or ".." in Path(ename).parts or "\\" in ename:
                    fail(f"Unsafe entry path inside ZIP {rel}: {ename}")
                    continue
                mode = (info.external_attr >> 16) & 0o170000
                if mode == stat.S_IFLNK:
                    fail(f"Symlink entry inside ZIP {rel}: {ename}")
                    continue
                if info.is_dir():
                    continue
                raw = zf.read(info)
                scan_text_bytes(f"{rel}!{ename}", raw)
    except Exception as exc:
        fail(f"Failed inspecting ZIP {rel}: {exc}")


# 2. Verify all manifest entries exist with zero symlink ancestors and pass content/ZIP checks.
for rel in manifest_entries:
    if not verify_no_symlink_chain(rel):
        continue
    full = root / rel
    if is_forbidden_name(full.name):
        fail(f"Forbidden filename listed in manifest: {rel}")
        continue
    if rel.endswith(".zip"):
        verify_pinned_zip(rel, full)
    elif full.suffix.lower() not in BINARY_EXTS:
        try:
            data = full.read_bytes()
        except OSError as exc:
            fail(f"Failed reading {rel}: {exc}")
            continue
        scan_text_bytes(rel, data)


# 3. Walk tree recursively (fail-closed on any walk/stat error or symlink).
def on_walk_error(exc: OSError) -> None:
    fail(f"Directory walk failed (fail-closed): {exc}")


DEV_SKIP_DIRS = {".git", "target", "node_modules", "dist-release"}
DEV_SKIP_REL_DIRS = {"apps/desktop/dist", "apps/desktop/src-tauri/gen", "apps/extension/dist"}
DEV_ALLOWED_ROOT_INTERNAL_GLOBS = (
    "AUDIT_*.md",
    "BATCH_*.patch",
    "BATCH_*.md",
    "EXT_*.patch",
    "CONFIRM_V01.md",
    "FRAMEWORK_*.md",
    "RELAY_NOTE.md",
    "SHA256SUMS.txt",
)


def is_dev_allowed_root_internal(name: str) -> bool:
    return any(fnmatch.fnmatch(name, pat) for pat in DEV_ALLOWED_ROOT_INTERNAL_GLOBS)


discovered_public_files: set[str] = set()

for dirpath, dirnames, filenames in os.walk(root, topdown=True, onerror=on_walk_error, followlinks=False):
    cur_path = Path(dirpath)
    rel_dir = "" if cur_path == root else cur_path.relative_to(root).as_posix()

    # Inspect subdirectories first: ALWAYS reject symlinks BEFORE any `.git` or cache exemption!
    kept_dirs: list[str] = []
    for d in sorted(dirnames):
        d_full = cur_path / d
        d_rel = d if not rel_dir else f"{rel_dir}/{d}"
        try:
            st = os.lstat(d_full)
        except OSError as exc:
            fail(f"Cannot lstat directory {d_rel}: {exc}")
            continue
        if stat.S_ISLNK(st.st_mode):
            fail(f"Symlink directory forbidden in public tree: {d_rel}")
            continue
        if not stat.S_ISDIR(st.st_mode):
            fail(f"Non-directory entry encountered as directory: {d_rel}")
            continue
        if strict_public and d == ".git" and rel_dir == "":
            # GitHub Actions checkout creates a real root `.git` directory; symlinks already rejected above.
            continue
        if not strict_public and (d in DEV_SKIP_DIRS or d_rel in DEV_SKIP_REL_DIRS):
            continue
        if is_forbidden_name(d):
            fail(f"Forbidden directory in public tree: {d_rel}")
            continue
        if strict_public and (d in {"target", "node_modules", "dist-release"} or d_rel in DEV_SKIP_REL_DIRS):
            fail(f"Build/dependency cache present in strict public tree: {d_rel}")
            continue
        kept_dirs.append(d)
    dirnames[:] = kept_dirs

    for fname in sorted(filenames):
        f_full = cur_path / fname
        f_rel = fname if not rel_dir else f"{rel_dir}/{fname}"
        try:
            st = os.lstat(f_full)
        except OSError as exc:
            fail(f"Cannot lstat file {f_rel}: {exc}")
            continue

        if not strict_public and rel_dir == "" and is_dev_allowed_root_internal(fname):
            continue

        if stat.S_ISLNK(st.st_mode):
            fail(f"Symlink file forbidden in public tree: {f_rel}")
            continue
        if not stat.S_ISREG(st.st_mode):
            fail(f"Non-regular file forbidden in public tree: {f_rel}")
            continue
        if is_forbidden_name(fname):
            fail(f"Forbidden file in public tree: {f_rel}")
            continue
        if f_rel.endswith(".zip") and f_rel not in pinned_zips:
            fail(f"Unapproved ZIP archive in public tree: {f_rel}")
            continue

        discovered_public_files.add(f_rel)
        if f_rel not in manifest_set:
            fail(f"Unlisted file not in scripts/public-files.manifest: {f_rel}")

if strict_public:
    missing = sorted(manifest_set - discovered_public_files)
    for m in missing:
        fail(f"Expected manifest file missing from strict public tree: {m}")

# 4. Frozen Schema v1 migration checksum
EXPECTED_MIGRATION_SHA = "71b478f2b573f15a600e752495835e623c469d9eb25b63b1716fd9f21b1041be"
mig_path = root / "migrations" / "0001_init.sql"
if mig_path.is_file():
    actual_mig = sha256_file(mig_path)
    if actual_mig != EXPECTED_MIGRATION_SHA:
        fail(f"migrations/0001_init.sql checksum mismatch: expected {EXPECTED_MIGRATION_SHA}, got {actual_mig}")

# 5. License consistency (Apache-2.0)
cargo_toml = (root / "Cargo.toml").read_text(encoding="utf-8")
license_txt = (root / "LICENSE").read_text(encoding="utf-8")
if 'license = "Apache-2.0"' not in cargo_toml:
    fail('Cargo.toml does not declare license = "Apache-2.0"')
if "Apache License" not in license_txt or "Version 2.0, January 2004" not in license_txt:
    fail("LICENSE is not standard Apache License 2.0")

# 6. Tauri production custom-protocol feature check
tauri_cargo = (root / "apps" / "desktop" / "src-tauri" / "Cargo.toml").read_text(encoding="utf-8")
if 'custom-protocol = ["tauri/custom-protocol"]' not in tauri_cargo:
    fail('apps/desktop/src-tauri/Cargo.toml missing custom-protocol = ["tauri/custom-protocol"]')

# 7. Verbatim experimental disclosure strings & machine fields.
# ChatGPT: real official export verified 2026-12-31.
# DeepSeek / Claude: synthetic fixtures only, real exports not yet verified.
EXP_ZH = "实验性导入 · ChatGPT 已通过真实官方导出验证（2026-12-31）；DeepSeek 与 Claude 仅经合成样本测试，尚未验证真实导出文件。"
EXP_EN = "Experimental import · ChatGPT verified against a real official export (2026-12-31); DeepSeek and Claude tested with synthetic fixtures only, real exports not yet verified."

for doc in ("README.md", "docs/COMPATIBILITY_MATRIX.md", "docs/EXPORT_GUIDES.md"):
    txt = (root / doc).read_text(encoding="utf-8")
    if EXP_EN not in txt:
        fail(f"Missing verbatim English experimental notice in {doc}")

for doc in ("README.zh-CN.md", "docs/COMPATIBILITY_MATRIX.md", "docs/EXPORT_GUIDES.md"):
    txt = (root / doc).read_text(encoding="utf-8")
    if EXP_ZH not in txt:
        fail(f"Missing verbatim Chinese experimental notice in {doc}")

for doc in ("README.md", "README.zh-CN.md", "docs/COMPATIBILITY_MATRIX.md"):
    txt = (root / doc).read_text(encoding="utf-8")
    for field in (
        "status=experimental",
        "evidence=real_export_verified",
        "real_export_verified=true",
        "evidence=synthetic_only",
        "real_export_verified=false",
    ):
        if field not in txt:
            fail(f"Missing machine disclosure field '{field}' in {doc}")

# 8. Public docs must never reference internal audit/relay/framework files
internal_ref_re = re.compile(
    r"(AUDIT_BATCH|BATCH_[0-9]|RELAY_NOTE\.md|FRAMEWORK_V[0-9]|FRAMEWORK_FULL\.md|CONFIRM_V01\.md)"
)
for doc in (
    "README.md",
    "README.zh-CN.md",
    "PRIVACY.md",
    "SECURITY.md",
    "CHANGELOG.md",
    "docs/COMPATIBILITY_MATRIX.md",
    "docs/BUILD_AND_TEST.md",
    "docs/EXPORT_GUIDES.md",
    "docs/DATA_AND_BACKUP.md",
    "docs/KNOWN_LIMITATIONS.md",
):
    txt = (root / doc).read_text(encoding="utf-8")
    if internal_ref_re.search(txt):
        fail(f"Internal handoff document referenced in public doc: {doc}")

if errors:
    print(f"Release hygiene check FAILED ({len(errors)} error(s)).", file=sys.stderr)
    sys.exit(1)

print(f"==> Release hygiene check PASSED ({len(manifest_entries)} manifest files verified).")
PY
