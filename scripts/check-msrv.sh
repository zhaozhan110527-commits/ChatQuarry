#!/bin/sh
# Run with the declared Rust release, without changing rustup defaults.
set -eu
cd "$(dirname "$0")/.."
msrv=$(sed -n 's/^rust-version = "\([0-9]*\.[0-9]*\)"$/\1/p' Cargo.toml)
test -n "$msrv"
case "$(rustc --version)" in
    "rustc $msrv.0 "*) cargo check --workspace --locked ;;
    *) rustup run "$msrv.0" cargo check --workspace --locked ;;
esac
