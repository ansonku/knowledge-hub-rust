#!/usr/bin/env bash
# 用法：contract-tests/run.sh [步驟]   例如 run.sh 1 只測第 1 步；不給就全部測。
# BASE_URL 指定要測的後端，預設是 Rust 版 http://127.0.0.1:18090。
set -euo pipefail
cd "$(dirname "$0")"
export PYTHONDONTWRITEBYTECODE=1
exec python3 -m unittest discover -p "test_${1:-}*.py"
