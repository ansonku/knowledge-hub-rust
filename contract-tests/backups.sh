#!/usr/bin/env bash
# 比對備份頁、維護頁和首次設定的還原（只有網頁的部分，不執行備份服務）。只動複製出來的資料庫和檔案。
PAIR=backups RUST_PORT=18122 DJANGO_PORT=18123
export HUB_REVISION=0123456789abcdef
DJANGO_ARGS=(-e HUB_REVISION)
. "$(dirname "$0")/pair.sh"
python3 contract-tests/compare_backups.py || { tail -20 "$files/log"; docker logs --tail 12 "km-rust-$PAIR-django" 2>&1 | cut -c1-300; exit 1; }
