#!/usr/bin/env bash
# 比較 Rust 版和 Django 版的速度與記憶體。用暫時複製的資料庫和檔案，測完就刪除。
# 應用程式固定用 CPU 0–1，資料庫和產生請求的程式用 CPU 2–3。先執行 cargo build --release。
# SECONDS_EACH 是每一項量幾秒，ROUNDS 是量幾輪，結果寫到 OUT。
set -euo pipefail
cd "$(dirname "$0")/.."
set -a; . ./.env; set +a
export PYTHONDONTWRITEBYTECODE=1 BINARY="$(realpath "${KM_RUST:-target/release/km-rust}")" FILES="$(mktemp -d)"
finish() {
  docker rm -f km-bench-django km-bench-db >/dev/null 2>&1 || true
  rm -rf -- "$FILES"
}
trap finish EXIT
ss -ltn | grep -q '127.0.0.1:5432 ' && { echo "5432 已經有人使用"; exit 1; }
rustc -O --edition 2024 -o "$FILES/load" bench/load.rs
docker compose --profile reference up -d --wait db django >/dev/null 2>&1
docker compose --profile reference exec -T django python manage.py shell < contract-tests/accounts.py >/dev/null
docker run -d --name km-bench-db --network host --cpuset-cpus 2,3 --tmpfs /var/lib/postgresql/data -e POSTGRES_DB=hub -e POSTGRES_USER=hub -e POSTGRES_PASSWORD \
  postgres:17-alpine -c listen_addresses=127.0.0.1 >/dev/null
# 初始化時的暫時伺服器不接受網路連線，所以要用網路確認。
for _ in $(seq 60); do docker exec km-bench-db pg_isready -q -h 127.0.0.1 -U hub && break; sleep 0.5; done
docker compose exec -T db pg_dump -U hub -d hub --no-owner | docker exec -i km-bench-db psql -q -U hub -d hub >/dev/null
docker exec km-bench-db psql -q -U hub -d hub -c 'VACUUM ANALYZE'
cp -r data/documents "$FILES/documents"
mkdir "$FILES/state" "$FILES/settings"
printf 'from hub.settings import *\nDATABASES["default"]["CONN_MAX_AGE"] = 60\n' > "$FILES/settings/bench_settings.py"
chmod 755 "$FILES"
python3 bench/compare.py
