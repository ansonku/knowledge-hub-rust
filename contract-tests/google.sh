#!/usr/bin/env bash
# 比對 Google 登入、綁定和解除綁定。用假的 Google，只動複製出來的資料庫和檔案。
PAIR=google RUST_PORT=18132 DJANGO_PORT=18133
export GOOGLE_CLIENT_ID=test-client GOOGLE_CLIENT_SECRET=test-secret GOOGLE_TOKEN_URL=http://127.0.0.1:18134/token
DJANGO_ARGS=(-e GOOGLE_CLIENT_ID -e GOOGLE_CLIENT_SECRET -e DJANGO_SETTINGS_MODULE=google_settings -e PYTHONPATH=/tests
  -v "$(realpath "$(dirname "$0")"):/tests:ro")
docker rm -f km-rust-google-fake >/dev/null 2>&1 || true
docker run -d --rm --name km-rust-google-fake --network km-rust_default -p 127.0.0.1:18134:8000 -v "$(realpath "$(dirname "$0")"):/tests:ro" \
  km-backend python /tests/fake_google.py >/dev/null
. "$(dirname "$0")/pair.sh"
trap 'docker rm -f km-rust-google-fake >/dev/null 2>&1 || true; finish' EXIT
python3 contract-tests/compare_google.py || { tail -n 20 "$files/log"; exit 1; }
