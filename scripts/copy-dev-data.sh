#!/usr/bin/env bash
# 把 km 開發站的資料庫複製到 Rust 版自己的資料庫。只讀取開發站；Rust 版原有的資料會被換掉。
# 資料直接從一個容器流到另一個，不會在磁碟留下備份檔。
set -euo pipefail
cd "$(dirname "$0")/.."
KM_DIR=${KM_DIR:-../km}
if [ ! -f .env ]; then
  (umask 077; secret() { head -c "$1" /dev/urandom | od -An -tx1 | tr -d " \n"; }; printf "POSTGRES_PASSWORD=%s\nDJANGO_SECRET_KEY=%s\n" "$(secret 24)" "$(secret 32)" > .env)
fi
docker compose up -d --wait db
docker compose exec -T db psql -q -U hub -d postgres -v ON_ERROR_STOP=1 \
  -c 'DROP DATABASE IF EXISTS hub WITH (FORCE)' -c 'CREATE DATABASE hub'
docker compose --project-directory "$KM_DIR" exec -T db \
  sh -c 'pg_dump -U "$POSTGRES_USER" -d "$POSTGRES_DB" --no-owner --no-privileges' \
  | docker compose exec -T db psql -q -U hub -d hub -v ON_ERROR_STOP=1 >/dev/null
docker compose exec -T db psql -U hub -d hub -Atc 'ANALYZE' -c "SELECT count(*) || ' 份文件' FROM documents_document"
