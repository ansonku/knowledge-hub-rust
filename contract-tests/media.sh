#!/usr/bin/env bash
# 比對圖片、影片和 HTML 預覽。在兩份複製出來的資料上做，不需要先啟動平常的 Rust 版。需要 Python 的 Pillow。
# 分成 reading（讀取、預覽）和 writing（上傳、清理）兩組，沒有指定時同時進行。
if [ $# = 0 ]; then
  cd "$(dirname "$0")/.."
  docker compose --profile reference up -d --wait db django >/dev/null 2>&1
  [ -n "${KEEP_ACCOUNTS:-}" ] || docker compose --profile reference exec -T django python manage.py shell < contract-tests/accounts.py >/dev/null
  export KEEP_ACCOUNTS=1
  contract-tests/media.sh reading & reading=$!
  contract-tests/media.sh writing && failed=0 || failed=1
  wait $reading || failed=1
  exit $failed
fi
case "$1" in
  reading) RUST_PORT=18097 DJANGO_PORT=18098 ;;
  writing) RUST_PORT=18099 DJANGO_PORT=18100 ;;
  *) echo "用法：media.sh [reading|writing]"; exit 1 ;;
esac
PAIR="media_$1" part="$1"
export LOCAL_HTML_PREVIEW=true
. "$(dirname "$0")/pair.sh"
python3 contract-tests/compare_media.py "$part" || { tail -20 "$files/log"; docker logs --tail 5 "km-rust-$PAIR-django" 2>&1 | cut -c1-300; exit 1; }
