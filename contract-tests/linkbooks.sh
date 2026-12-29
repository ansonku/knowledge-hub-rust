#!/usr/bin/env bash
# 比對連結本。在兩份複製出來的資料上做，不需要先啟動平常的 Rust 版。
PAIR=linkbooks RUST_PORT=18105 DJANGO_PORT=18106
. "$(dirname "$0")/pair.sh"
python3 contract-tests/compare_linkbooks.py || { tail -20 "$files/log"; docker logs --tail 5 "km-rust-$PAIR-django" 2>&1 | cut -c1-300; exit 1; }
