#!/usr/bin/env bash
# 確認映像檔可以直接換掉 Django 版的：用 km 的 deploy/nas/compose.yaml（不修改）在暫時的資料夾啟動，並執行 start.sh 會用的指令。
# 先執行 docker build -t km-rust .
set -euo pipefail
cd "$(dirname "$0")/.."
work="$(mktemp -d)" registry=km-rust-test
compose() { docker compose -p kmrustnas --project-directory "$work" --env-file "$work/.env" -f "$work/compose.yaml" "$@"; }
as_root() { docker run --rm -v "$work:/work" postgres:17-alpine sh -c "$1"; }
cleanup() { set +e; compose down -v >/dev/null 2>&1; docker rmi "$registry/knowledge-hub-backend:test" >/dev/null 2>&1; as_root 'rm -rf /work/documents /work/backups /work/state /work/postgres'; rm -rf -- "$work"; }
trap cleanup EXIT
cp ../km/deploy/nas/compose.yaml "$work/"
docker tag km-rust "$registry/knowledge-hub-backend:test"
cat > "$work/.env" <<EOF
HUB_REGISTRY=$registry
HUB_VERSION=test
HUB_SUBNET=172.31.251.0/24
POSTGRES_PASSWORD=$(openssl rand -hex 16)
DJANGO_SECRET_KEY=$(openssl rand -hex 32)
MFA_ENCRYPTION_KEY=$(openssl rand -base64 32 | tr '+/' '-_')
DJANGO_ALLOWED_HOSTS=localhost,127.0.0.1
PUBLIC_ORIGIN=http://localhost:18099
EOF
as_root 'cd /work && mkdir -p documents backups/site state postgres && chown -R 999:2101 documents backups state && chmod 755 /work'
compose up -d --wait --wait-timeout 90 db backend >/dev/null 2>&1 || { compose logs backend; exit 1; }
# --wait：start.sh 也會等所有服務，沒有網頁的服務不能被判定為不正常。
compose up -d --no-deps --wait --wait-timeout 40 backup messenger faces >/dev/null 2>&1 || { compose ps -a; exit 1; }
echo "啟動完成，backend 是 $(docker inspect --format '{{.State.Health.Status}}' "$(compose ps -q backend)")"
run() { compose exec -T "$@" </dev/null; }
run backend python manage.py check_document_storage | grep -x 'Checked 0 committed version and image files.'
run backend cat /var/lib/knowledge-hub/documents/setup-code.txt | grep -Eq '^[A-Z0-9]{4}(-[A-Z0-9]{4}){2}$' && echo "設定碼可以讀取"
run backup python manage.py backup space && echo "空間足夠"
run backup python manage.py backup create
name="$(run backup python manage.py backup list | grep -oE 'full-[0-9]{8}-[0-9]{6}' | head -n 1)"
run backup python manage.py backup check "$name"
[ "$(run backup stat -c '%u:%g' "/srv/deploy/backups/site/$name")" = 999:2101 ] && echo "檔案的擁有者正確"
for service in backup messenger faces; do
  [ "$(docker inspect --format '{{.State.Running}} {{.RestartCount}}' "$(compose ps -q $service)")" = "true 0" ] && echo "$service 正常執行"
done
