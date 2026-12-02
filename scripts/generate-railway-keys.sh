#!/usr/bin/env bash
# Generates every Ed25519 key pair bbn needs and sets the variables on Railway.
#
#   scripts/generate-railway-keys.sh [--dry-run] [--force]
#
# Run it ON YOUR OWN COMPUTER from the repository root, with the Railway CLI logged in (`railway login`) and the
# project linked (`railway link`), and a Rust toolchain (the keys come from `cargo run -p bbn-auth --example
# keygen`, the same code the services use, so the format always matches).
#
# What it does
#   1. Makes six pairs in a private temp directory (mode 0700, files 0600): k1 (login tokens, authority),
#      gw1 (gateway identity assertions), and one service-token key for each of gateway, location, messages,
#      favourites.
#   2. Sets the variables with `railway variable set NAME --stdin --service X --skip-deploys` (nothing restarts):
#      private keys only on the ONE service that signs with them, public keys on every service that verifies.
#      Which variable goes where: docs/deploy/railway.md, section "Keys".
#   3. Deletes the temp directory (also when something fails). A private key is never printed, never put in an
#      argument list, and never written anywhere else.
#
# It refuses to run when the authority already has USER_TOKEN_SIGNING_KEY (new keys would sign everybody out);
# `--force` overrides that. `--dry-run` generates and lists what it WOULD set, without touching Railway.
# After it ran, merge the pull request: the deploy then starts every service with the new keys.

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
command -v cargo >/dev/null || { echo "cargo (Rust) is needed to generate the keys" >&2; exit 1; }
if [ "$DRY" = 0 ]; then
  command -v railway >/dev/null || { echo "the Railway CLI is needed (npm i -g @railway/cli), then: railway login && railway link" >&2; exit 1; }
  railway status >/dev/null 2>&1 || { echo "the Railway CLI is not logged in or the project is not linked (railway login, railway link)" >&2; exit 1; }
  if [ "$FORCE" = 0 ] && railway variable list --service authority --kv 2>/dev/null | grep -q '^USER_TOKEN_SIGNING_KEY='; then
    echo "The authority already has USER_TOKEN_SIGNING_KEY. New keys would sign everybody out; use --force if you mean it." >&2
    exit 1
  fi
fi

DIR="$(mktemp -d)"
chmod 700 "$DIR"
cleanup() { rm -rf "$DIR"; }
trap cleanup EXIT

gen() { # kid -> prints the public line `kid:base64` only
  ( cd services && cargo run -q -p bbn-auth --example keygen -- "$DIR" "$1" 2>/dev/null )
}

echo "Generating keys (private keys stay in a temporary directory and are never printed)..."
USER_PUB=$(gen k1)
GW_PUB=$(gen gw1)
SVC_PUB=$(for n in gateway location messages favourites; do gen "$n"; done | paste -sd, -)

[ "$(printf '%s' "$SVC_PUB" | tr ',' '\n' | grep -c ':')" = 4 ] && [ -n "$USER_PUB" ] && [ -n "$GW_PUB" ] || { echo "key generation failed (run: cd services && cargo run -p bbn-auth --example keygen -- /tmp/x k1)" >&2; exit 1; }

railway_set() { # NAME service  (value on stdin); the Railway API resets connections now and then: retry
  local name="$1" service="$2" value try
  value="$(cat)"
  for try in 1 2 3 4 5; do
    if printf '%s' "$value" | railway variable set "$name" --stdin --service "$service" --skip-deploys >/dev/null 2>&1; then return 0; fi
    sleep $((try * 2))
  done
  echo "FAILED to set $name on $service after 5 tries. Nothing was restarted; run the script again (it replaces every variable with a fresh consistent set)." >&2
  return 1
}

set_var() { # NAME service [file] [value] -> value from the file (private) or the given text (public)
  local name="$1" service="$2" file="${3:-}"
  if [ "$DRY" = 1 ]; then echo "  would set $name on $service"; return; fi
  if [ -n "$file" ]; then railway_set "$name" "$service" < "$file"; else printf '%s' "$4" | railway_set "$name" "$service"; fi
  echo "  set $name on $service"
}

echo "1/4 public keys"
for s in authority users blocks verification favourites location messages gateway server; do set_var USER_TOKEN_PUBLIC_KEYS "$s" "" "$USER_PUB"; done
for s in authority users blocks verification favourites location messages; do set_var SERVICE_PUBLIC_KEYS "$s" "" "$SVC_PUB"; done
for s in authority users blocks verification favourites location messages gateway; do set_var GATEWAY_ASSERTION_PUBLIC_KEYS "$s" "" "$GW_PUB"; done
echo "2/4 authority signing key"
set_var USER_TOKEN_SIGNING_KEY authority "$DIR/k1.private.b64"
echo "3/4 gateway keys"
set_var GATEWAY_ASSERTION_SIGNING_KEY gateway "$DIR/gw1.private.b64"
set_var SERVICE_TOKEN_SIGNING_KEY gateway "$DIR/gateway.private.b64"
echo "4/4 service signing keys"
for s in location messages favourites; do set_var SERVICE_TOKEN_SIGNING_KEY "$s" "$DIR/$s.private.b64"; done

if [ "$DRY" = 1 ]; then
  echo "Dry run: nothing was set on Railway."
else
  echo "Done. The variables are set (no restarts yet). Now merge the pull request: the deploy starts every service with the new keys."
fi
