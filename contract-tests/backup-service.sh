#!/usr/bin/env bash
# 比對 backup 指令（預設）、備份服務和自動備份（參數 service），還原（參數 restore）、還原較舊結構的備份（參數 older），或重設（參數 reset）。只動複製出來的資料庫和檔案。
part="${1:-store}"
PAIR="service_$part"
case "$part" in
  store) RUST_PORT=18124 DJANGO_PORT=18125 ;;
  service) RUST_PORT=18128 DJANGO_PORT=18129 ;;
  restore) RUST_PORT=18126 DJANGO_PORT=18127 ;;
  older) RUST_PORT=18137 DJANGO_PORT=18138 ;;
  reset) RUST_PORT=18130 DJANGO_PORT=18131 ;;
esac
export HUB_REVISION=0123456789abcdef HUB_VERSION=sha-test
DJANGO_ARGS=(-e HUB_REVISION -e HUB_VERSION -e BACKUP_ROOT=/files/backups -v /etc/localtime:/etc/localtime:ro)
. "$(dirname "$0")/pair.sh"
. contract-tests/pg-tools.sh
pg_tools "$files/bin"
if [ "$part" = older ]; then
  # 把複製出來的資料庫退回第一版備份功能時的結構，匯出成備份的內容。
  old=km_service_older_old
  names+=("$old")
  sql -d postgres -c "DROP DATABASE IF EXISTS $old WITH (FORCE)" -c "CREATE DATABASE $old" 2>/dev/null
  sql -d "$old" < "$files/data.sql" >/dev/null
  docker run --rm --network km-rust_default -e POSTGRES_HOST=db -e POSTGRES_DB=$old -e POSTGRES_USER=hub -e POSTGRES_PASSWORD -e DJANGO_SECRET_KEY km-backend \
    sh -ec 'for step in "clipper zero" "linkbooks zero" "mistakes zero" "messaging zero" "faces zero" "comments zero" "documents 0026" "backups 0001"; do python manage.py migrate -v 0 $step; done'
  docker compose exec -T db pg_dump -U hub -d $old --no-owner | gzip > "$files/old.sql.gz"
  sql -d $old -Atc "SELECT app || '.' || name FROM django_migrations ORDER BY 1" > "$files/old.migrations"
fi
KM_BINARY="$(realpath "$binary")"
export KM_BINARY
python3 contract-tests/compare_backup_service.py "$part" || { tail -n 30 "$files/log" "$files"/*/worker.log; exit 1; }
