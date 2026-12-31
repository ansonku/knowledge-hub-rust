#!/usr/bin/env bash
# 比對網頁剪藏（登入、收藏、管理連線）。在複製出來的資料上做，不需要先啟動平常的 Rust 版。需要 Python 的 Pillow。
PAIR=clipper RUST_PORT=18151 DJANGO_PORT=18152
. "$(dirname "$0")/pair.sh"
python3 contract-tests/compare_clipper.py || { tail -20 "$files/log"; docker logs --tail 5 "km-rust-$PAIR-django" 2>&1 | cut -c1-300; exit 1; }
