#!/usr/bin/env bash
# 比對主機上的指令。只動複製出來的資料庫和檔案。
PAIR=commands RUST_PORT=18135 DJANGO_PORT=18136
. "$(dirname "$0")/pair.sh"
KM_BINARY="$(realpath "$binary")"
export KM_BINARY
python3 contract-tests/compare_commands.py || { tail -n 20 "$files/log"; exit 1; }
