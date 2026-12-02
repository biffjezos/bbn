#!/bin/bash
# usage: run_server.sh  (kills an old one, starts the local server on 8099 with CSP enforce)
BIN="${SERVER_BIN:-/tmp/claude-0/target-c/debug/server}"   # cargo build -p server (CARGO_TARGET_DIR=/tmp/claude-0/target-c)
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
pkill -f "$BIN" 2>/dev/null; sleep 1
cd "$ROOT"
USER_TOKEN_PUBLIC_KEYS=k1:$(node "$HERE/local-keys.js") GATEWAY_URL=http://127.0.0.1:9 GATEWAY_ALLOWED_HOST=127.0.0.1 PORT=8099 CSP_MODE=enforce \
STATIC_DIR="$ROOT/ui" TEMPLATES_DIR="$ROOT/services/server/templates" I18N_DIR="$ROOT/i18n" \
nohup "$BIN" > /tmp/srv_local.log 2>&1 &
sleep 2; curl -s -o /dev/null -w "server %{http_code}\n" http://127.0.0.1:8099/health
