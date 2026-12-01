#!/usr/bin/env bash
# ============================================================
# build-auth-wasm.sh
# Builds the browser OPAQUE client from the hmmly-auth library at a pinned release and writes the
# artifacts to ui/scripts/opaque-client/ (they are committed; CI does not rebuild).
#
# The size-optimized recipe (wasm-bindgen with the name section removed, then wasm-opt -Oz) belongs
# to the library, so this script only fetches the pinned version and runs the library's own
# scripts/build-wasm.sh.
#
# Run manually only when bumping the library version (keep it equal to the one in
# services/auth-adapter/Cargo.toml, otherwise browser and server can drift apart).
#
#   scripts/build-auth-wasm.sh                      # builds HMMLY_AUTH_REF below
#   HMMLY_AUTH_REF=v0.2.1 scripts/build-auth-wasm.sh   # a tag or a full commit hash
#
# Needs: git, a Rust toolchain with the wasm32-unknown-unknown target, wasm-bindgen-cli at EXACTLY the
# version the library's Cargo.lock resolves, and wasm-opt (binaryen; e.g. `npm i binaryen`, then put
# node_modules/binaryen/bin on PATH). The library's script checks the versions and stops on a mismatch.
# ============================================================
set -euo pipefail

HMMLY_AUTH_REF="${HMMLY_AUTH_REF:-baeebd3d1ffe68c99ffd422668e5421a1ec47213}"   # v0.2.0
REPO="https://github.com/biffjezos/hmmly-auth"

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="$ROOT_DIR/ui/scripts/opaque-client"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

command -v wasm-opt >/dev/null || { echo "[auth-wasm] wasm-opt (binaryen) is required for the size-optimized build." >&2; exit 1; }
rustup target add wasm32-unknown-unknown >/dev/null 2>&1 || true

echo "[auth-wasm] Fetching $REPO at $HMMLY_AUTH_REF..."
git init --quiet "$WORK/src"
git -C "$WORK/src" fetch --quiet --depth 1 "$REPO" "$HMMLY_AUTH_REF"
git -C "$WORK/src" checkout --quiet FETCH_HEAD
COMMIT="$(git -C "$WORK/src" rev-parse HEAD)"

echo "[auth-wasm] Building with the library's scripts/build-wasm.sh..."
# (the library's script expects its default target/ directory inside the checkout)
(cd "$WORK/src" && cargo fetch --locked --quiet && scripts/build-wasm.sh "$WORK/out")

BINDGEN="$(wasm-bindgen --version | awk '{print $2}')"
rm -f "$OUT_DIR"/*
cp "$WORK/out"/hmmly_auth_wasm* "$OUT_DIR"/

cat > "$OUT_DIR/VERSION" <<EOF
hmmly-auth $HMMLY_AUTH_REF
commit $COMMIT
wasm-bindgen $BINDGEN
EOF

echo "[auth-wasm] Done. Artifacts written to ui/scripts/opaque-client/:"
ls -lh "$OUT_DIR"
