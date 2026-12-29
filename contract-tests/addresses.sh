#!/usr/bin/env bash
# 用兩萬多個樣本，比對 Rust 和 Django 檢查連結本網址的結果。
set -euo pipefail
cd "$(dirname "$0")/.."
export ADDRESSES
ADDRESSES="$(mktemp)"
trap 'rm -f "$ADDRESSES"' EXIT
docker compose --profile reference exec -T django python manage.py shell -c "import sys; exec(sys.stdin.read())" < contract-tests/addresses.py |
  sed -n 's/^JSON//p' > "$ADDRESSES"
cargo test --quiet addresses::tests::same_as_django -- --ignored --nocapture
