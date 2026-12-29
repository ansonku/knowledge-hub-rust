#!/usr/bin/env bash
# 用 deploy/nas/start.sh 在暫時的資料夾安裝、更新、備份、還原、重設，測完刪除。先執行 docker build -t km-rust .
#   contract-tests/deploy.sh             在這台電腦執行（start.sh 需要 root，所以放在容器裡執行）
#   sudo IMAGE=… contract-tests/deploy.sh    已經是 root 時直接執行，CI 用這個
set -Eeuo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
export IMAGE="${IMAGE:-km-rust:latest}"
if ((EUID)); then
  work="$(mktemp -d)"
  docker run --rm --network host -v /var/run/docker.sock:/var/run/docker.sock -v /etc/localtime:/etc/localtime:ro \
    -v "$here:$here:ro" -v "$work:$work" -e IMAGE -e WORK="$work" docker:cli \
    sh -c 'apk add -q bash curl coreutils tar util-linux findutils grep gawk sed && exec bash "$0"' "$here/contract-tests/deploy.sh" && status=0 || status=$?
  rm -rf -- "$work"; exit "$status"
fi
work="${WORK:-$(mktemp -d)}/site"
# 不用正式的名稱、埠和網段，才不會碰到同一台主機上的網站。
export COMPOSE_PROJECT_NAME=kmrustdeploy HUB_PORT=18196 HUB_SUBNET=172.31.253.0/24 KM_NO_PULL=1
export HUB_IMAGE="${IMAGE%:*}" HUB_VERSION="${IMAGE##*:}" HUB_PUBLIC_ORIGIN=https://hub.example.test
mkdir -p "$work"; cp "$here"/deploy/nas/{compose.yaml,start.sh} "$work/"; cd "$work"
compose() { docker compose --project-directory "$work" -f "$work/compose.yaml" "$@"; }
finish() { local status=$?; set +e; ((status == 0)) || compose logs --no-color --tail 40; compose down -v >/dev/null 2>&1; cd /; rm -rf -- "$work"; exit "$status"; }
trap finish EXIT
trap 'echo "沒有通過：第 $LINENO 行：$BASH_COMMAND" >&2' ERR
pass() { echo "PASS $*"; }
refused() { if "$@" >/dev/null 2>&1; then echo "應該要拒絕：$*" >&2; return 1; fi; }
database() { compose exec -T db sh -c 'psql -v ON_ERROR_STOP=1 -U "$POSTGRES_USER" -d "$POSTGRES_DB" -Atqc "$0"' "$1" </dev/null; }
marked() { database "select to_regclass('test_marker') is not null"; }

./start.sh
curl -fsS http://127.0.0.1:$HUB_PORT/api/health | grep -qx '{"status":"ok"}'
curl -fsS http://127.0.0.1:$HUB_PORT/api/setup/ | grep -q '"required":true'
curl -fsS http://127.0.0.1:$HUB_PORT/app/ | grep -q '<script type="module"'
pass "安裝：後端和前端都有回應"
[[ $(stat -c '%a' .env) == 600 ]]; pass ".env 只有自己能讀"
for service in backend backup messenger faces ai nginx; do [[ -n $(compose ps --status running -q $service) ]]; done
[[ $(docker inspect --format '{{.RestartCount}}' $(compose ps -q) | sort -u) == 0 ]]; pass "所有服務都在執行，沒有重新啟動"
./start.sh status | tee status.txt
[[ -z ${REVISION:-} ]] || { grep -q "^commit: *${REVISION::12}$" status.txt; pass "commit 正確"; }
./start.sh; ls backups/pre-deploy-*.sql.gz >/dev/null; pass "更新前先匯出資料庫"
mkdir "$work/../wrong"; cp compose.yaml start.sh "$work/../wrong/"
(cd "$work/../wrong" && refused ./start.sh && [[ $(ls -A | wc -l) == 2 ]]); rm -r "$work/../wrong"; pass "另一個資料夾不會接管網站"

./start.sh backup | tee backup.txt; name="$(sed -n 's/^完成：//p' backup.txt)"; [[ $name == full-* ]]
./start.sh backup-list > list.txt; grep -q "^$name" list.txt; grep -q '"mode": "link"' "backups/site/$name/manifest.json"; pass "備份：$name"
database 'create table test_marker()'
refused ./start.sh backup-restore "$name" <<<nope; [[ $(marked) == t ]]; pass "沒有輸入名稱就不還原"
./start.sh backup-restore "$name" <<<"$name" | tee restore.txt
grep -q '缺少的檔案 0 個' restore.txt; [[ $(marked) == f ]]; pass "還原到備份時的狀態"
before="$(sed -n 's/.*還原前的狀態：\(pre-restore-[0-9-]*\).*/\1/p' restore.txt)"
./start.sh backup-restore "$before" <<<"$before" >/dev/null; [[ $(marked) == t ]]; pass "再換回還原前的狀態"

mkdir out; ./start.sh backup-export "$name" out; tar="out/knowledge-hub-$name.tar"
(cd out && sha256sum -c "knowledge-hub-$name.tar.sha256")
./start.sh backup-delete "$name" <<<"$name"; [[ ! -e backups/site/$name ]]
./start.sh backup-import "$tar"; ./start.sh backup-list > list.txt; grep -q "^$name *匯入" list.txt; pass "匯出、刪除、再匯入"

./start.sh reset <<<hub.example.test | tee reset.txt
grep -q '設定碼：' reset.txt; [[ $(marked) == f ]]; pass "重設後可以重新設定"
before="$(sed -n 's/.*重設前的狀態：\(pre-reset-[0-9-]*\).*/\1/p' reset.txt)"
./start.sh backup-restore "$before" <<<"$before" >/dev/null; [[ $(marked) == t ]]; pass "用重設前的備份換回來"
./start.sh stop; [[ -d postgres && -d documents ]]; pass "停止後資料還在"
echo "全部通過"
