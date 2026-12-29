#!/usr/bin/env bash
# 比對文件、版本、集合、標籤、回收桶和發布。
# 讀取用平常的資料，平常的 Rust 版要先啟動（BASE_URL）；會改資料的部分在兩份複製出來的資料上做。
PAIR=library RUST_PORT=18095 DJANGO_PORT=18096
. "$(dirname "$0")/pair.sh"
failed=0
python3 contract-tests/compare_library.py & reading=$!
python3 contract-tests/compare_documents.py || { failed=1; tail -20 "$files/log"; docker logs --tail 5 "km-rust-$PAIR-django" 2>&1 | cut -c1-300; }
wait $reading || failed=1
exit $failed
