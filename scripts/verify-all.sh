#!/usr/bin/env bash
# Reproducible end-to-end local verification suite for ChatQuarry.
# Compatible with macOS system Bash 3.2 (`set -u` safe without empty-array expansion).
# Usage:
#   bash scripts/verify-all.sh [--offline] [--skip-frontend]
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

CARGO_EXTRA_FLAGS=()
SKIP_FRONTEND=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --offline)
      CARGO_EXTRA_FLAGS+=("--offline")
      export CARGO_NET_OFFLINE=true
      shift
      ;;
    --skip-frontend)
      SKIP_FRONTEND=1
      shift
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

echo "==> [1/7] Rust format check"
cargo fmt --all -- --check

echo "==> [2/7] Rust strict Clippy lints"
cargo clippy --workspace --all-targets --locked ${CARGO_EXTRA_FLAGS[@]+"${CARGO_EXTRA_FLAGS[@]}"} -- -D warnings

echo "==> [3/7] Rust workspace tests (single-threaded deterministic)"
cargo test --workspace --locked ${CARGO_EXTRA_FLAGS[@]+"${CARGO_EXTRA_FLAGS[@]}"} -- --test-threads=1

echo "==> [4/7] Rust workspace build & MSRV check"
cargo build --workspace --locked ${CARGO_EXTRA_FLAGS[@]+"${CARGO_EXTRA_FLAGS[@]}"}
bash scripts/check-msrv.sh

if [ "$SKIP_FRONTEND" -eq 0 ]; then
  echo "==> [5/7] Frontend & Extension typecheck, unit tests, Vite builds & Tauri custom-protocol check"
  pnpm --filter @chatquarry/desktop typecheck
  pnpm --filter @chatquarry/desktop test
  pnpm build:desktop
  pnpm --filter @chatquarry/extension typecheck
  pnpm --filter @chatquarry/extension test
  pnpm build:extension
  cargo check -p chatquarry-desktop --features custom-protocol --locked ${CARGO_EXTRA_FLAGS[@]+"${CARGO_EXTRA_FLAGS[@]}"}
else
  echo "==> [5/7] Frontend checks skipped (--skip-frontend)"
fi

echo "==> [6/7] Release hygiene & privacy gate"
bash scripts/check-release-hygiene.sh

echo "==> [7/7] Release-gate negative regression tests"
bash scripts/test-release-gates.sh

echo "==> All verification checks PASSED."
