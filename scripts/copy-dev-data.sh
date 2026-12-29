#!/usr/bin/env bash
# 把 km 開發站的資料庫和文件檔案複製到 Rust 版。只讀取開發站；Rust 版原有的資料庫會被換掉。
# 文件檔案放在 data/documents/，不進 git。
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
mkdir -p -m 700 data data/documents
docker compose --project-directory "$KM_DIR" exec -T backend \
  sh -c 'cd "${DOCUMENT_STORAGE:-/var/lib/knowledge-hub/documents}" && tar -cf - --exclude=./staging .' \
  | tar -xf - -C data/documents --no-same-owner --skip-old-files
du -sh data/documents
