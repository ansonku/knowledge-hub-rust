#!/usr/bin/env bash
# 啟動 Rust 版後端（正式最佳化的版本），連到自己的資料庫。
# 加上參數就改成執行那個指令，例如 scripts/run.sh backup-worker。
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f ~/.cargo/env ] && . ~/.cargo/env
[ -f .env ] || { echo "先執行 scripts/copy-dev-data.sh 建立資料庫"; exit 1; }
. ./.env
export DATABASE_URL="postgres://hub:${POSTGRES_PASSWORD}@127.0.0.1:15433/hub"
export DJANGO_SECRET_KEY
# 文件、信件和狀態檔都放在專案自己的 data/，不碰 Django 版的檔案。
export DOCUMENT_STORAGE="${DOCUMENT_STORAGE:-$PWD/data/documents}" STATE_DIR="${STATE_DIR:-$PWD/data/state}" MAIL_DIR="${MAIL_DIR:-$PWD/data/mail}"
export BACKUP_ROOT="${BACKUP_ROOT:-$PWD/data/backups}"
mkdir -p "$DOCUMENT_STORAGE" "$STATE_DIR"
cargo build --release
exec ./target/release/km-rust "$@"
