#!/usr/bin/env bash
# 用隨機樣本和真實文件，比對 Rust 和 Django 處理 HTML 的結果。可以給一個數字換一組樣本。
set -euo pipefail
cd "$(dirname "$0")/.."
export HTML_CASES
HTML_CASES="$(mktemp)"
trap 'rm -f "$HTML_CASES"' EXIT
sed "s/^rng = .*/rng = random.Random(${1:-7})/" contract-tests/html_cases.py |
  docker compose --profile reference exec -T django python manage.py shell -c "import sys; exec(sys.stdin.read())" |
  sed -n 's/^CASES//p' > "$HTML_CASES"
cargo test --quiet reading_copy::tests::same_as_django -- --ignored --nocapture
