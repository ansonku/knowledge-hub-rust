# 由其他腳本載入：準備兩份複製出來的資料庫和檔案，各啟動一個後端，結束時刪除，不動原本的資料。
# 兩邊啟動時都會先做同樣的整理（補索引、清掉沒有使用的檔案）。
# 先設定 PAIR（名稱）、RUST_PORT、DJANGO_PORT。KM_RUST 是要測的執行檔，預設 target/release/km-rust。
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
set -a; . ./.env; set +a
export BASE_URL="${BASE_URL:-http://127.0.0.1:18090}" REFERENCE_URL="${REFERENCE_URL:-http://127.0.0.1:18092}" PYTHONDONTWRITEBYTECODE=1
binary="${KM_RUST:-target/release/km-rust}" files="$(mktemp -d)" server=""
names=("km_${PAIR}_django" "km_${PAIR}_rust")
export PAIR RUST_URL="http://127.0.0.1:$RUST_PORT" DJANGO_URL="http://127.0.0.1:$DJANGO_PORT" FILES="$files"
sql() { docker compose exec -T db psql -U hub -v ON_ERROR_STOP=1 -q "$@"; }
finish() {
  if [ -n "$server" ]; then kill "$server" 2>/dev/null || true; fi
  docker rm -f "km-rust-$PAIR-django" >/dev/null 2>&1 || true
  for name in "${names[@]}"; do sql -d postgres -c "DROP DATABASE IF EXISTS $name WITH (FORCE)" >/dev/null 2>&1 || true; done
  rm -rf -- "$files"
}
trap finish EXIT
docker compose --profile reference up -d --wait db django >/dev/null 2>&1
# 重建測試帳號會讓正在進行的其他測試登出，同時跑多套時只由一套來做。
[ -n "${KEEP_ACCOUNTS:-}" ] || docker compose --profile reference exec -T django python manage.py shell < contract-tests/accounts.py >/dev/null

docker compose exec -T db pg_dump -U hub -d hub --no-owner > "$files/data.sql"
for name in "${names[@]}"; do sql -d postgres -c "DROP DATABASE IF EXISTS $name WITH (FORCE)" -c "CREATE DATABASE $name" 2>/dev/null; done
for name in "${names[@]}"; do sql -d "$name" < "$files/data.sql" >/dev/null & done; wait
mkdir -p "$files/django/state" "$files/rust/state"
cp -r data/documents "$files/django/documents"; cp -r data/documents "$files/rust/documents"

docker run -d --name "km-rust-$PAIR-django" --user "$(id -u):$(id -g)" --network km-rust_default -p "127.0.0.1:$DJANGO_PORT:8000" \
  -e POSTGRES_HOST=db -e POSTGRES_DB="km_${PAIR}_django" -e POSTGRES_USER=hub -e POSTGRES_PASSWORD -e DJANGO_SECRET_KEY \
  -e PUBLIC_ORIGIN=http://localhost:18080 -e LOCAL_HTML_PREVIEW="${LOCAL_HTML_PREVIEW:-false}" -e STATE_DIR=/files/state -e DOCUMENT_STORAGE=/files/documents -v "$files/django:/files" \
  ${DJANGO_ARGS[@]+"${DJANGO_ARGS[@]}"} --tmpfs /tmp/hub-mail:mode=1777 km-backend \
  sh -ec 'python manage.py shell -v 0 -c "from django.core.management import call_command as run
for name in (\"prepare_video_storage\", \"index_document_search\", \"finish_document_deletions\", \"collect_unused_images\"): run(name)"
    exec gunicorn hub.wsgi:application --bind 0.0.0.0:8000 --workers 1' >/dev/null
DATABASE_URL="postgres://hub:${POSTGRES_PASSWORD}@127.0.0.1:15433/km_${PAIR}_rust" LISTEN="127.0.0.1:$RUST_PORT" \
  DOCUMENT_STORAGE="$files/rust/documents" STATE_DIR="$files/rust/state" BACKUP_ROOT="$files/rust/backups" MAIL_DIR="$files/rust/mail" "$binary" > "$files/log" 2>&1 & server=$!
for port in $RUST_PORT $DJANGO_PORT; do
  for _ in $(seq 60); do curl -sf -o /dev/null -H 'Host: localhost' "http://127.0.0.1:$port/api/health" && break; sleep 0.5; done
done
