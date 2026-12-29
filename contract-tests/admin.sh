#!/usr/bin/env bash
# 比對網站設定與管理中心。在兩份複製出來的資料上做，不需要先啟動平常的 Rust 版。
PAIR=admin RUST_PORT=18111 DJANGO_PORT=18112
. "$(dirname "$0")/pair.sh"
python3 contract-tests/compare_admin.py || { tail -20 "$files/log"; docker logs --tail 5 "km-rust-$PAIR-django" 2>&1 | cut -c1-300; exit 1; }
