#!/usr/bin/env bash
# 比對首次設定。會另外建立兩個空的資料庫（km_setup_*），測完就刪除，不動原本的資料。
# KM_RUST 是要測的執行檔，預設 target/release/km-rust。
set -euo pipefail
cd "$(dirname "$0")/.."
set -a; . ./.env; set +a
binary="${KM_RUST:-target/release/km-rust}" files="$(mktemp -d)" server=""
sql() { docker compose exec -T db psql -U hub -v ON_ERROR_STOP=1 -q "$@"; }
finish() {
  if [ -n "$server" ]; then kill "$server" 2>/dev/null || true; fi
  docker rm -f km-rust-setup-django >/dev/null 2>&1 || true
  for name in km_setup_django km_setup_rust; do sql -d postgres -c "DROP DATABASE IF EXISTS $name WITH (FORCE)" >/dev/null 2>&1 || true; done
  rm -rf -- "$files"
}
trap finish EXIT
docker compose up -d --wait db >/dev/null 2>&1
for name in km_setup_django km_setup_rust; do
  sql -d postgres -c "DROP DATABASE IF EXISTS $name WITH (FORCE)" -c "CREATE DATABASE $name" 2>/dev/null
done
# 帶著更新紀錄，否則 Rust 版會認為這不是它能用的資料庫。
{ docker compose exec -T db pg_dump -U hub -d hub --schema-only --no-owner; docker compose exec -T db pg_dump -U hub -d hub --data-only -t django_migrations; } > "$files/schema.sql"
for name in km_setup_django km_setup_rust; do sql -d "$name" < "$files/schema.sql" >/dev/null & done; wait

docker run -d --name km-rust-setup-django --network km-rust_default -p 127.0.0.1:18094:8000 \
  -e POSTGRES_HOST=db -e POSTGRES_DB=km_setup_django -e POSTGRES_USER=hub -e POSTGRES_PASSWORD -e DJANGO_SECRET_KEY \
  -e PUBLIC_ORIGIN=http://localhost:18080 -e DOCUMENT_STORAGE=/tmp/documents km-backend \
  sh -ec 'mkdir -p /tmp/documents; python manage.py prepare_setup; exec gunicorn hub.wsgi:application --bind 0.0.0.0:8000 --workers 1' >/dev/null
DATABASE_URL="postgres://hub:${POSTGRES_PASSWORD}@127.0.0.1:15433/km_setup_rust" LISTEN=127.0.0.1:18093 \
  DOCUMENT_STORAGE="$files/documents" STATE_DIR="$files/state" MAIL_DIR="$files/mail" "$binary" > "$files/log" 2>&1 & server=$!
for port in 18093 18094; do
  for _ in $(seq 60); do curl -sf -o /dev/null -H 'Host: localhost' "http://127.0.0.1:$port/api/health" && break; sleep 0.5; done
done
export RUST_SETUP_URL=http://127.0.0.1:18093 DJANGO_SETUP_URL=http://127.0.0.1:18094 PYTHONDONTWRITEBYTECODE=1
RUST_CODE="$(cat "$files/documents/setup-code.txt")" DJANGO_CODE="$(docker exec km-rust-setup-django cat /tmp/documents/setup-code.txt)"
export RUST_CODE DJANGO_CODE
[ "$(stat -c %a "$files/documents/setup-code.txt")" = 600 ] || { echo "設定碼的檔案權限不是 600"; exit 1; }
python3 contract-tests/compare_setup.py || { cat "$files/log"; exit 1; }
[ ! -e "$files/documents/setup-code.txt" ] || { echo "完成後設定碼的檔案還在"; exit 1; }
