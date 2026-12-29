#!/usr/bin/env bash
# 比對登入、權限和成員管理。用法：scripts/run.sh 啟動後執行 contract-tests/accounts.sh
# 會重建 rt- 開頭的測試帳號，只動 Rust 版自己的資料庫。
set -euo pipefail
cd "$(dirname "$0")/.."
docker compose --profile reference up -d --wait django >/dev/null 2>&1
export BASE_URL="${BASE_URL:-http://127.0.0.1:18090}" PYTHONDONTWRITEBYTECODE=1
exec python3 contract-tests/compare_accounts.py
