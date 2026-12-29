#!/usr/bin/env bash
# 比對人臉辨識。兩邊各執行自己的 faces 服務，連到同一個假的 ai 服務。需要 Python 的 Pillow。
# real 用真的 ai 映像檔（km-ai）和開發站已經下載的模型，只讀取模型。
# 分成 people（人物頁面和操作）和 service（處理圖片、失敗與重試、設定）兩組，沒有指定時同時進行。
if [ $# = 0 ]; then
  cd "$(dirname "$0")/.."
  docker compose --profile reference up -d --wait db django >/dev/null 2>&1
  [ -n "${KEEP_ACCOUNTS:-}" ] || docker compose --profile reference exec -T django python manage.py shell < contract-tests/accounts.py >/dev/null
  export KEEP_ACCOUNTS=1
  contract-tests/faces.sh people & people=$!
  contract-tests/faces.sh service && failed=0 || failed=1
  wait $people || failed=1
  exit $failed
fi
case "$1" in
  people) RUST_PORT=18141 DJANGO_PORT=18142 ai_port=18143 ;;
  service) RUST_PORT=18144 DJANGO_PORT=18145 ai_port=18146 ;;
  real) RUST_PORT=18147 DJANGO_PORT=18148 ai_port=18149 ;;
  *) echo "用法：faces.sh [people|service|real]"; exit 1 ;;
esac
PAIR="faces_$1" part="$1"
cd "$(dirname "$0")/.."
docker compose --profile reference up -d --wait db django >/dev/null 2>&1
gateway="$(docker network inspect km-rust_default -f '{{(index .IPAM.Config 0).Gateway}}')"
if [ "$part" = real ]; then
  export AI_URL="http://127.0.0.1:$ai_port"
  DJANGO_ARGS=(-e AI_URL=http://km-rust-faces-ai:8000)
  . contract-tests/pair.sh
  docker run -d --name km-rust-faces-ai --network km-rust_default -p "127.0.0.1:$ai_port:8000" -m 1536m -v "${AI_MODELS_VOLUME:-km_ai_models}:/models:ro" km-ai >/dev/null
  trap 'docker rm -f km-rust-faces-ai >/dev/null; finish' EXIT
else
  export AI_CONTROL="http://$gateway:$ai_port" AI_URL="http://$gateway:$ai_port/rust"
  DJANGO_ARGS=(-e "AI_URL=http://$gateway:$ai_port/django")
  . contract-tests/pair.sh
  python3 contract-tests/fake_ai.py "$gateway" $ai_port & fake=$!
  trap 'kill $fake 2>/dev/null; finish' EXIT
fi
export KM_BINARY="$binary"
python3 contract-tests/compare_faces.py "$part" || { tail -n 5 "$files/log" "$files"/*/faces.log; docker logs --tail 8 "km-rust-$PAIR-django" 2>&1 | cut -c1-300; exit 1; }
