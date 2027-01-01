#!/usr/bin/env bash
# 用真的瀏覽器操作 Vue 前端加 Rust 版後端：執行 km 的 tests/ui 和這裡的 ui/，網站是 deploy/compose.yaml 啟動的暫時一份，測完刪除。
#   contract-tests/ui.sh [測試 …]      預設全部；先執行 docker build -t km-rust .
# KM_BACKEND 指定用來建立測試帳號的 Django 映像檔，預設是這台電腦的 km-backend。
# 同時執行兩份時，用 UI_PORT 和 UI_PROJECT 分開。截圖放在 UI_OUT。
set -euo pipefail
cd "$(dirname "$0")/.."
root="$PWD" km="$(realpath ../km)" port="${UI_PORT:-18097}" project="${UI_PROJECT:-kmrustui}" django="${KM_BACKEND:-km-backend}"
source "$km/scripts/playwright.sh"
tests=("$@")
if ((!$#)); then
  for file in "$km"/tests/ui/*.py contract-tests/ui/*.py; do
    name="$(basename "$file" .py)"
    [[ $name == harness || $name == fixtures ]] || tests+=("$name")
  done
fi
work="$(mktemp -d)" out="${UI_OUT:-$(mktemp -d)}"
mkdir -p "$out"
compose() { docker compose -p "$project" --env-file "$work/env" -f "$root/deploy/compose.yaml" -f "$work/ai.yaml" "$@"; }
cleanup() { set +e; docker rm -f "$project-ai" >/dev/null 2>&1; compose down -v --rmi local >/dev/null 2>&1; rm -rf -- "$work"; }
trap cleanup EXIT
umask 077
password="$(openssl rand -hex 16)"
cat > "$work/env" <<EOF
HUB_PORT=$port
POSTGRES_PASSWORD=$(openssl rand -hex 16)
DJANGO_SECRET_KEY=$(openssl rand -hex 32)
LOCAL_HTML_PREVIEW=true
EOF
for role in admin editor viewer; do echo "$role uitest-$role@example.test $password"; done > "$work/credentials"
# faces 服務連到假的 ai 服務。
printf 'services:\n  faces:\n    environment:\n      AI_URL: http://%s-ai:8000/ui\n' "$project" > "$work/ai.yaml"
fetch_playwright
step "啟動暫時的網站"
compose up -d --wait --wait-timeout 120 db backend nginx > "$work/up.log" 2>&1 || { tail -n 40 "$work/up.log"; compose logs --no-color --tail 40; exit 1; }
# 測試帳號由 Django 建立在同一個資料庫裡，也順便確認它認得 Rust 版建立的結構。
set -a; . "$work/env"; set +a
manage=(docker run --rm -i --network "${project}_default" -e POSTGRES_HOST=db -e POSTGRES_DB=hub -e POSTGRES_USER=hub -e POSTGRES_PASSWORD -e DJANGO_SECRET_KEY
  -e UI_PASSWORD="$password" "$django" python manage.py)
"${manage[@]}" migrate --check
"${manage[@]}" shell < "$km/tests/ui/fixtures.py"
if [[ " ${tests[*]} " == *" people "* ]]; then
  docker run -d --name "$project-ai" --network "${project}_default" -v "$root/contract-tests:/contract:ro" "$django" python /contract/fake_ai.py 0.0.0.0 8000 >/dev/null
  # 兩張照片裡有同一個人。
  docker exec -i "$project-ai" python - <<'PY'
import base64, json, math, random, struct, time, urllib.request
def face(seed, x):
    numbers = random.Random(seed)
    vector = [numbers.gauss(0, 1) for _ in range(512)]
    size = math.sqrt(sum(n * n for n in vector))
    return {"box": [x, 0.2, 0.25, 0.4], "landmarks": [[0.2, 0.2]] * 5, "score": 0.9, "quality": {"size": 80.0, "blur": 200.0, "yaw": 1.0},
            "embedding": base64.b64encode(struct.pack("<512f", *(n / size for n in vector))).decode()}
state = {"mode": "ok", "faces": {"320x240": [face(1, 0.1), face(2, 0.6)], "321x240": [face(1, 0.3)]}}
for _ in range(50):
    try:
        urllib.request.urlopen("http://127.0.0.1:8000/control/ui", json.dumps(state).encode()).read()
        break
    except OSError:
        time.sleep(0.2)
PY
  # 網頁後端也要連得到，才看得到模型的狀態。
  printf '  backend:\n    environment:\n      AI_URL: http://%s-ai:8000/ui\n' "$project" >> "$work/ai.yaml"
  compose up -d --wait backend >/dev/null 2>&1
  compose up -d --no-deps faces >/dev/null 2>&1
fi
step "測試"
status=0
docker run --rm --network host --ipc=host -v "$km/tests/ui:/tests:ro" -v "$root/contract-tests/ui:/own:ro" -v "$km/extension:/extension:ro" -v "$km/tests/clipper/pages:/pages:ro" \
  -v "$km/backend/documents/pdf_samples.py:/samples/pdf_samples.py:ro" -e PYTHONPATH=/tests -v "$work/credentials:/credentials:ro" -v "$wheels:/wheels:ro" -v "$out:/out" \
  -e UI_BASE="http://127.0.0.1:$port" -e OWNER="$(id -u):$(id -g)" -e PYTHONDONTWRITEBYTECODE=1 "$playwright_image" bash -c "$playwright_install"'
    failed=()
    for name in "$@"; do
      echo "--- $name"; start=$SECONDS
      file="/tests/$name.py"; [ -f "$file" ] || file="/own/$name.py"
      timeout 300 python "$file" /credentials /out || failed+=("$name")
      echo "    $name: $((SECONDS - start))s"
    done
    chown -R "$OWNER" /out
    ((${#failed[@]} == 0)) || { echo "失敗：${failed[*]}"; exit 1; }
    echo "$# 套全部通過"' tests "${tests[@]}" || status=$?
((status == 0)) || compose logs --no-color --tail 200 backend > "$out/backend.log" 2>&1
step ""
echo "截圖：$out"
exit "$status"
