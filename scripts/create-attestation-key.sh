#!/usr/bin/env bash
# Creates ONLY the live human check's attestation key pair and sets its three variables on Railway.
#
#   scripts/create-attestation-key.sh [--dry-run] [--force]
#
# Needs the Railway CLI (logged in, project linked) and a Rust toolchain; the verification service must exist.
#   ATTESTATION_SIGNING_KEY  (secret)  only on the `verification` service
#   ATTESTATION_PUBLIC_KEYS  (public)  on `verification` (start-up self-check), on `server` (the page pins it) and on `authority` (accepts a pass once)
# It never touches another key (unlike generate-railway-keys.sh, which replaces all of them and signs everybody out).
# The private key stays in a private temporary directory, is never printed and is deleted at the end. It refuses to
# run when the verification service already has a signing key: a new key invalidates the passes it already issued
# (they live at most 15 minutes); `--force` overrides that. `--dry-run` lists what it would set. Nothing restarts
# (`--skip-deploys`).
set -euo pipefail
umask 077

DRY=0 FORCE=0
for a in "$@"; do
  case "$a" in
    --dry-run) DRY=1 ;;
    --force) FORCE=1 ;;
    *) echo "unknown option: $a" >&2; exit 2 ;;
  esac
done

cd "$(dirname "${BASH_SOURCE[0]}")/.."
[ -f services/auth-adapter/examples/keygen.rs ] || { echo "run this from the bbn repository" >&2; exit 1; }
command -v cargo >/dev/null || { echo "cargo (Rust) is needed to generate the key" >&2; exit 1; }
if [ "$DRY" = 0 ]; then
  command -v railway >/dev/null || { echo "the Railway CLI is needed (npm i -g @railway/cli), then: railway login && railway link" >&2; exit 1; }
  railway status >/dev/null 2>&1 || { echo "the Railway CLI is not logged in or the project is not linked" >&2; exit 1; }
  if [ "$FORCE" = 0 ] && railway variable list --service verification --kv 2>/dev/null | grep -q '^ATTESTATION_SIGNING_KEY=.\{20,\}'; then
    echo "The verification service already has an ATTESTATION_SIGNING_KEY. Use --force to replace it." >&2
    exit 1
  fi
fi

DIR="$(mktemp -d)"
chmod 700 "$DIR"
trap 'rm -rf "$DIR"' EXIT

PUB=$(cd services && cargo run -q -p bbn-auth --example keygen -- "$DIR" verification 2>/dev/null)
case "$PUB" in verification:*) ;; *) echo "key generation failed" >&2; exit 1 ;; esac

railway_set() { # NAME service  (value on stdin); the Railway API resets connections now and then: retry
  local name="$1" service="$2" value try
  value="$(cat)"
  for try in 1 2 3 4 5; do
    if printf '%s' "$value" | railway variable set "$name" --stdin --service "$service" --skip-deploys >/dev/null 2>&1; then return 0; fi
    sleep $((try * 2))
  done
  echo "FAILED to set $name on $service after 5 tries; nothing was restarted, run the script again" >&2
  return 1
}
set_var() { # NAME service [file] [value]
  local name="$1" service="$2" file="${3:-}"
  if [ "$DRY" = 1 ]; then echo "  would set $name on $service"; return; fi
  if [ -n "$file" ]; then railway_set "$name" "$service" < "$file"; else printf '%s' "$4" | railway_set "$name" "$service"; fi
  echo "  set $name on $service"
}

set_var ATTESTATION_PUBLIC_KEYS verification "" "$PUB"
set_var ATTESTATION_PUBLIC_KEYS server "" "$PUB"
set_var ATTESTATION_PUBLIC_KEYS authority "" "$PUB"
set_var ATTESTATION_SIGNING_KEY verification "$DIR/verification.private.b64"
[ "$DRY" = 1 ] && echo "Dry run: nothing was set." || echo "Done. Deploy the verification service and the server to pick the variables up."
