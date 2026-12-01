#!/usr/bin/env bash
# Hook pre-commit : format + lint + tests.
set -euo pipefail
ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT/librebot-rs"
echo "[pre-commit] cargo fmt --check"
cargo fmt --all -- --check
echo "[pre-commit] cargo clippy --all-targets -- -D warnings"
cargo clippy --all-targets -- -D warnings
echo "[pre-commit] cargo test --all-targets"
cargo test --all-targets
echo "[pre-commit] OK"
