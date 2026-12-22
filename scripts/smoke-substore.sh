#!/usr/bin/env bash
set -euo pipefail
dir="$(cd "$1" && pwd -P)"
data="$(cd "$(mktemp -d)" && pwd -P)"
port="$(node -e "const s=require('net').createServer();s.listen(0,'127.0.0.1',()=>{console.log(s.address().port);s.close()})")"
base="http://127.0.0.1:$port"
cd "$data"
export SUB_STORE_BACKEND_MERGE=1 SUB_STORE_FRONTEND_BACKEND_PATH=/ci-session
export SUB_STORE_DATA_BASE_PATH="$data" SUB_STORE_FRONTEND_PATH="$dir/web"
export SUB_STORE_BACKEND_API_HOST=127.0.0.1 SUB_STORE_BACKEND_API_PORT="$port" SUB_STORE_CORS_ALLOWED_ORIGINS="$base"
export CW_PARENT=$$
"$dir/node" --permission --require "$dir/parent.cjs" --allow-fs-read="$dir" --allow-fs-read="$data" --allow-fs-write="$data" "$dir/backend.cjs" >service.log 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; wait "$pid" || true; rm -rf "$data"' EXIT
for i in {1..50}; do
  if curl -fs --max-time 2 "$base/ci-session/api/subs" -o response.json; then break; fi
  sleep 0.2
done
test -s response.json || { tail -40 service.log; exit 1; }
node -e "if(!Array.isArray(require('./response.json').data))process.exit(1)"
curl -fsS "$base/" -o index.html
grep -iq '<html' index.html
test "$(curl -s -o /dev/null -w '%{http_code}' "$base/api/subs")" = 404
curl -fsS "$base/ci-session/api/collections" -o collections.json
node -e "if(!Array.isArray(require('./collections.json').data))process.exit(1)"
curl -fsS -H 'Content-Type: application/json' -d '{"name":"sample","source":"local","content":"proxies:\n  - {name: ci-proxy, type: http, server: 127.0.0.1, port: 1080}"}' "$base/ci-session/api/subs" -o saved.json
curl -fsS --max-time 10 "$base/ci-session/download/sample?target=ClashMeta" -o sample.yaml
grep -q 'ci-proxy' sample.yaml
grep -q 'proxies:' sample.yaml
echo 'Sub-Store UI, subscriptions, collections and route isolation passed'
