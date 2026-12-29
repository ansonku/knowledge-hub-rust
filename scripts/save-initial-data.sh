#!/usr/bin/env bash
# 把 Django 在全新資料庫裡建立的資料存成 initial-data.sql：重設網站時和 schema.sql 一起使用。
# Django 版的資料庫結構有變動時，和 check-schema.sh --save 一起重新執行。
set -euo pipefail
cd "$(dirname "$0")/.."
set -a; . ./.env; set +a
name=km_initial_data
sql() { docker compose exec -T db psql -U hub -d postgres -q -c "$1"; }
trap 'sql "DROP DATABASE IF EXISTS $name WITH (FORCE)" 2>/dev/null' EXIT
docker compose up -d --wait db >/dev/null 2>&1
sql "DROP DATABASE IF EXISTS $name WITH (FORCE)" 2>/dev/null
sql "CREATE DATABASE $name"
docker run --rm --network km-rust_default -e POSTGRES_HOST=db -e POSTGRES_DB=$name -e POSTGRES_USER=hub -e POSTGRES_PASSWORD -e DJANGO_SECRET_KEY \
  km-backend sh -ec 'python manage.py migrate --noinput -v 0; python manage.py createcachetable -v 0'
docker compose exec -T db pg_dump -U hub -d $name --data-only --no-owner | grep -vE '^(--.*|\\(un)?restrict .*|)$' > initial-data.sql
# 結構也要和 schema.sql 相同。unique_authenticator_type 這個索引匯出再匯入之後寫法會變，意思一樣，所以不比。
diff <(docker compose exec -T db pg_dump -U hub -d $name --schema-only --no-owner --no-privileges | grep -vE '^(--.*|\\(un)?restrict .*|)$' | grep -v unique_authenticator_type) <(grep -v unique_authenticator_type schema.sql) >/dev/null \
  && echo "結構和 schema.sql 相同" || echo "注意：結構和 schema.sql 不同"
grep -c . initial-data.sql
