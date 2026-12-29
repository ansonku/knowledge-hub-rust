#!/usr/bin/env bash
# 比對 Telegram：設定頁和通知（預設），或 messenger 服務（參數 photos 是綁定和傳照片，service 是留言按鈕、重送和定期檢查）。連到假的 Telegram，不會送出任何真的訊息。
part="${1:-messaging}"
PAIR=$part
script=messenger
case "$part" in
  messaging) RUST_PORT=18113 DJANGO_PORT=18114 bot_port=18115 script=messaging ;;
  photos) RUST_PORT=18116 DJANGO_PORT=18117 bot_port=18118 ;;
  service) RUST_PORT=18119 DJANGO_PORT=18120 bot_port=18121 ;;
esac
cd "$(dirname "$0")/.."
docker compose --profile reference up -d --wait db django >/dev/null 2>&1
gateway="$(docker network inspect km-rust_default -f '{{(index .IPAM.Config 0).Gateway}}')"
export TELEGRAM_API_BASE="http://$gateway:$bot_port"
settings="$(mktemp -d)"
printf 'import os\nfrom hub.settings import *\nTELEGRAM_API_BASE = os.environ["TELEGRAM_API_BASE"]\n' > "$settings/contract_settings.py"
chmod 755 "$settings"
DJANGO_ARGS=(-e TELEGRAM_API_BASE -e DJANGO_SETTINGS_MODULE=contract_settings -e PYTHONPATH=/contract -e PYTHONDONTWRITEBYTECODE=1 -v "$settings:/contract:ro")
. contract-tests/pair.sh
# pair.sh 會等所有背景程式結束，所以之後才啟動。
python3 contract-tests/fake_telegram.py "$gateway" $bot_port & fake=$!
trap 'kill $fake 2>/dev/null; rm -rf -- "$settings"; finish' EXIT
export KM_BINARY="$binary"
python3 contract-tests/compare_$script.py || { tail -20 "$files/log"; docker logs --tail 8 "km-rust-$PAIR-django" 2>&1 | cut -c1-300; exit 1; }
