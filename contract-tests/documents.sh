#!/usr/bin/env bash
# 比對文件、版本、集合、標籤、回收桶和發布。
# 讀取用平常的資料；會改資料的部分在兩份複製出來的資料庫和檔案上做，測完就刪除，不動原本的資料。
# KM_RUST 是要測的執行檔，預設 target/release/km-rust。平常的 Rust 版要先啟動（BASE_URL）。
set -euo pipefail
cd "$(dirname "$0")/.."
set -a; . ./.env; set +a
export BASE_URL="${BASE_URL:-http://127.0.0.1:18090}" REFERENCE_URL="${REFERENCE_URL:-http://127.0.0.1:18092}" PYTHONDONTWRITEBYTECODE=1
binary="${KM_RUST:-target/release/km-rust}" files="$(mktemp -d)" server=""
names=(km_library_django km_library_rust)
sql() { docker compose exec -T db psql -U hub -v ON_ERROR_STOP=1 -q "$@"; }
finish() {
  if [ -n "$server" ]; then kill "$server" 2>/dev/null || true; fi
  docker rm -f km-rust-library-django >/dev/null 2>&1 || true
  for name in "${names[@]}"; do sql -d postgres -c "DROP DATABASE IF EXISTS $name WITH (FORCE)" >/dev/null 2>&1 || true; done
  rm -rf -- "$files"
}
trap finish EXIT
docker compose --profile reference up -d --wait db django >/dev/null 2>&1
docker compose --profile reference exec -T django python manage.py shell < contract-tests/accounts.py >/dev/null

docker compose exec -T db pg_dump -U hub -d hub --no-owner > "$files/data.sql"
for name in "${names[@]}"; do sql -d postgres -c "DROP DATABASE IF EXISTS $name WITH (FORCE)" -c "CREATE DATABASE $name" 2>/dev/null; done
for name in "${names[@]}"; do sql -d "$name" < "$files/data.sql" >/dev/null & done; wait
mkdir -p "$files/django/state" "$files/rust/state"
cp -r data/documents "$files/django/documents"; cp -r data/documents "$files/rust/documents"

docker run -d --name km-rust-library-django --user "$(id -u):$(id -g)" --network km-rust_default -p 127.0.0.1:18096:8000 \
  -e POSTGRES_HOST=db -e POSTGRES_DB=km_library_django -e POSTGRES_USER=hub -e POSTGRES_PASSWORD -e DJANGO_SECRET_KEY \
  -e PUBLIC_ORIGIN=http://localhost:18080 -e STATE_DIR=/files/state -e DOCUMENT_STORAGE=/files/documents -v "$files/django:/files" \
  --tmpfs /tmp/hub-mail:mode=1777 km-backend gunicorn hub.wsgi:application --bind 0.0.0.0:8000 --workers 1 >/dev/null
DATABASE_URL="postgres://hub:${POSTGRES_PASSWORD}@127.0.0.1:15433/km_library_rust" LISTEN=127.0.0.1:18095 \
  DOCUMENT_STORAGE="$files/rust/documents" STATE_DIR="$files/rust/state" MAIL_DIR="$files/rust/mail" "$binary" > "$files/log" 2>&1 & server=$!
for port in 18095 18096; do
  for _ in $(seq 60); do curl -sf -o /dev/null -H 'Host: localhost' "http://127.0.0.1:$port/api/health" && break; sleep 0.5; done
done
failed=0
FILES="$files" python3 contract-tests/compare_documents.py || { failed=1; tail -20 "$files/log"; docker logs --tail 5 km-rust-library-django 2>&1 | cut -c1-300; }
python3 contract-tests/compare_library.py || failed=1
exit $failed
