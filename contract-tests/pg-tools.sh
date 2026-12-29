# 由其他腳本載入：主機沒有安裝 PostgreSQL 的工具，借用資料庫容器裡的。pg_tools <資料夾> 之後要把資料夾放進 PATH。
pg_tools() {
  local container tool
  container="$(docker compose ps -q db)"
  mkdir -p "$1"
  for tool in pg_dump psql; do
    cat > "$1/$tool" <<EOF
#!/bin/bash
args=(); while ((\$#)); do case "\$1" in -h|-p) shift 2 ;; *) args+=("\$1"); shift ;; esac; done
exec docker exec -i "$container" $tool "\${args[@]}"
EOF
    chmod +x "$1/$tool"
  done
}
