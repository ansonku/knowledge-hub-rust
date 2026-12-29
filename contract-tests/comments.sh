#!/usr/bin/env bash
# 比對留言：公開站、審核、設定、清理。在兩份複製出來的資料上做，不需要先啟動平常的 Rust 版。
PAIR=comments RUST_PORT=18101 DJANGO_PORT=18102
. "$(dirname "$0")/pair.sh"
export BINARY="$binary"
python3 contract-tests/compare_comments.py || { tail -20 "$files/log"; docker logs --tail 5 "km-rust-$PAIR-django" 2>&1 | cut -c1-300; exit 1; }
