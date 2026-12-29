#!/usr/bin/env bash
# 比對 AI 工具的連線（登入、權杖、MCP）。在複製出來的資料上做，不需要先啟動平常的 Rust 版。
# 分成兩部分同時跑：1 是同意頁和換權杖，2 是工具和管理連線。也可以只跑一部分：connect.sh 1
if [ $# = 0 ]; then
  cd "$(dirname "$0")/.."
  docker compose --profile reference up -d --wait db django >/dev/null 2>&1
  [ -n "${KEEP_ACCOUNTS:-}" ] || docker compose --profile reference exec -T django python manage.py shell < contract-tests/accounts.py >/dev/null
  export KEEP_ACCOUNTS=1
  contract-tests/connect.sh 1 & first=$!
  contract-tests/connect.sh 2 & second=$!
  wait $first; one=$?; wait $second; two=$?
  exit $((one | two))
fi
part="$1" PAIR="connect$1" RUST_PORT=$((18105 + 2 * $1)) DJANGO_PORT=$((18106 + 2 * $1))
. "$(dirname "$0")/pair.sh"
python3 contract-tests/compare_connect.py "$part" || { tail -20 "$files/log"; docker logs --tail 5 "km-rust-$PAIR-django" 2>&1 | cut -c1-300; exit 1; }
