#!/usr/bin/env bash
# 確認 Rust 版的資料庫結構和 Django 完全相同：資料表、欄位、索引、限制、序列、擴充功能。
# 加上 --save 會把 Django 的結構存成 schema.sql，用來建立全新的資料庫。
set -euo pipefail
cd "$(dirname "$0")/.."
KM_DIR=${KM_DIR:-../km}
# \restrict 每次匯出都是隨機的，不屬於結構。
tidy() { grep -vE '^(--.*|\\(un)?restrict .*|)$'; }
django=$(docker compose --project-directory "$KM_DIR" exec -T db sh -c 'pg_dump -U "$POSTGRES_USER" -d "$POSTGRES_DB" --schema-only --no-owner --no-privileges' | tidy)
rust=$(docker compose exec -T db pg_dump -U hub -d hub --schema-only --no-owner --no-privileges | tidy)
[ "${1:-}" = --save ] && printf '%s\n' "$django" > schema.sql
diff <(printf '%s\n' "$django") <(printf '%s\n' "$rust") || { echo "資料庫結構不同"; exit 1; }
echo "資料庫結構相同：$(grep -c '^CREATE TABLE' <<<"$django") 張資料表、$(grep -cE '^CREATE (UNIQUE )?INDEX' <<<"$django") 個索引、$(grep -c 'ADD CONSTRAINT' <<<"$django") 個限制"
