#!/usr/bin/env bash
# 把 Django 的資料庫遷移存成 SQL（upgrades.sql），讓 Rust 版可以更新較舊的資料庫，也能還原較舊的備份。
# 只包含備份功能出現之後的遷移；更早的資料庫要先用 Django 版更新。Django 版新增遷移時重新執行。
# 要執行 Python 的遷移（RunPython）沒有辦法自動轉換，SQL 寫在 upgrades/<app>.<名稱>.sql。
set -euo pipefail
cd "$(dirname "$0")/.."
set -a; . ./.env; set +a
docker compose up -d --wait db >/dev/null 2>&1
new="$(mktemp)"
trap 'rm -f -- "$new"' EXIT
docker run --rm -i --network km-rust_default -v "$PWD/upgrades:/upgrades:ro" -e POSTGRES_HOST=db -e POSTGRES_DB=hub -e POSTGRES_USER=hub \
  -e POSTGRES_PASSWORD -e DJANGO_SECRET_KEY km-backend python manage.py shell -v 0 < scripts/save-upgrades.py > "$new"
grep -q '^-- 遷移 ' "$new"
cp "$new" upgrades.sql
grep -c '^-- 遷移 ' upgrades.sql
