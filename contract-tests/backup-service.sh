#!/usr/bin/env bash
# 比對 backup 指令（預設）、備份服務和自動備份（參數 service），還原（參數 restore），或重設（參數 reset）。只動複製出來的資料庫和檔案。
part="${1:-store}"
PAIR="service_$part"
case "$part" in
  store) RUST_PORT=18124 DJANGO_PORT=18125 ;;
  service) RUST_PORT=18128 DJANGO_PORT=18129 ;;
  restore) RUST_PORT=18126 DJANGO_PORT=18127 ;;
  reset) RUST_PORT=18130 DJANGO_PORT=18131 ;;
esac
export HUB_REVISION=0123456789abcdef HUB_VERSION=sha-test
DJANGO_ARGS=(-e HUB_REVISION -e HUB_VERSION -e BACKUP_ROOT=/files/backups -v /etc/localtime:/etc/localtime:ro)
. "$(dirname "$0")/pair.sh"
# 主機沒有安裝 PostgreSQL 的工具，借用資料庫容器裡的。
mkdir "$files/bin"
DB_CONTAINER="$(docker compose ps -q db)"
for tool in pg_dump psql; do
  cat > "$files/bin/$tool" <<EOF
#!/bin/bash
args=(); while ((\$#)); do case "\$1" in -h|-p) shift 2 ;; *) args+=("\$1"); shift ;; esac; done
exec docker exec -i "$DB_CONTAINER" $tool "\${args[@]}"
EOF
  chmod +x "$files/bin/$tool"
done
KM_BINARY="$(realpath "$binary")"
export KM_BINARY
python3 contract-tests/compare_backup_service.py "$part" || { tail -n 30 "$files/log" "$files"/*/worker.log; exit 1; }
