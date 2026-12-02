#!/usr/bin/env bash
# Gives a NEW service the three PUBLIC key variables an existing service already has, without generating anything.
#
#   scripts/copy-railway-public-keys.sh <from-service> <to-service> [--dry-run]
#   e.g. scripts/copy-railway-public-keys.sh blocks verification
#
# Use this when a service is added to a running project: scripts/generate-railway-keys.sh would replace EVERY key
# and sign everybody out. This script only copies USER_TOKEN_PUBLIC_KEYS, SERVICE_PUBLIC_KEYS and
# GATEWAY_ASSERTION_PUBLIC_KEYS (public, not secret). It never reads or writes a private key and restarts nothing
# (`--skip-deploys`). Run it on your own computer with the Railway CLI logged in and the project linked.
set -euo pipefail
umask 077

FROM="${1:-}" TO="${2:-}" DRY=0
[ -n "$FROM" ] && [ -n "$TO" ] || { echo "usage: $0 <from-service> <to-service> [--dry-run]" >&2; exit 2; }
[ "${3:-}" = "--dry-run" ] && DRY=1
command -v railway >/dev/null || { echo "the Railway CLI is needed (npm i -g @railway/cli), then: railway login && railway link" >&2; exit 1; }
railway status >/dev/null 2>&1 || { echo "the Railway CLI is not logged in or the project is not linked" >&2; exit 1; }

VARS="$(railway variable list --service "$FROM" --kv 2>/dev/null)" || { echo "could not read the variables of $FROM" >&2; exit 1; }
for NAME in USER_TOKEN_PUBLIC_KEYS SERVICE_PUBLIC_KEYS GATEWAY_ASSERTION_PUBLIC_KEYS; do
  VALUE="$(printf '%s\n' "$VARS" | sed -n "s/^${NAME}=//p" | head -1)"
  [ -n "$VALUE" ] || { echo "$FROM has no $NAME: nothing copied for it" >&2; exit 1; }
  if [ "$DRY" = 1 ]; then echo "  would copy $NAME from $FROM to $TO"; continue; fi
  for try in 1 2 3 4 5; do
    if printf '%s' "$VALUE" | railway variable set "$NAME" --stdin --service "$TO" --skip-deploys >/dev/null 2>&1; then echo "  set $NAME on $TO"; continue 2; fi
    sleep $((try * 2))
  done
  echo "FAILED to set $NAME on $TO after 5 tries" >&2; exit 1
done
[ "$DRY" = 1 ] && echo "Dry run: nothing was set." || echo "Done. Nothing was restarted; deploy $TO when ready."
