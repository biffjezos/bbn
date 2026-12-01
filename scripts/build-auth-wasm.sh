#!/usr/bin/env bash
# ============================================================
# build-auth-wasm.sh
# Builds the browser OPAQUE client from the hmmly-auth library at a pinned release tag and
# writes the artifacts to ui/scripts/opaque-client/ (they are committed; CI does not rebuild).
#
# Run manually only when bumping the library tag (keep it equal to the tag in
# services/auth-adapter/Cargo.toml, otherwise browser and server can drift apart).
#
#   scripts/build-auth-wasm.sh              # builds HMMLY_AUTH_TAG below
#   HMMLY_AUTH_TAG=v0.2.0 scripts/build-auth-wasm.sh
#
# Needs: git, a Rust toolchain with the wasm32-unknown-unknown target, and wasm-bindgen-cli at
# EXACTLY the version the library's Cargo.lock resolves (`cargo install wasm-bindgen-cli
# --version <v> --locked`). The script checks it and stops on a mismatch.
# ============================================================
set -euo pipefail

HMMLY_AUTH_TAG="${HMMLY_AUTH_TAG:-v0.1.0}"
REPO="https://github.com/biffjezos/hmmly-auth"

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="$ROOT_DIR/ui/scripts/opaque-client"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

echo "[auth-wasm] Cloning $REPO at $HMMLY_AUTH_TAG..."
git clone --quiet --depth 1 --branch "$HMMLY_AUTH_TAG" "$REPO" "$WORK/src"
COMMIT="$(git -C "$WORK/src" rev-parse HEAD)"

BINDGEN_WANT="$(awk '/^name = "wasm-bindgen"$/{getline; gsub(/[version = "]/,""); print; exit}' "$WORK/src/Cargo.lock")"
BINDGEN_HAVE="$(wasm-bindgen --version 2>/dev/null | awk '{print $2}' || true)"
if [ "$BINDGEN_WANT" != "$BINDGEN_HAVE" ]; then
  echo "[auth-wasm] wasm-bindgen-cli $BINDGEN_WANT is required, found '${BINDGEN_HAVE:-none}'." >&2
  echo "[auth-wasm] cargo install wasm-bindgen-cli --version $BINDGEN_WANT --locked" >&2
  exit 1
fi

echo "[auth-wasm] Building hmmly-auth-wasm (release, locked)..."
rustup target add wasm32-unknown-unknown >/dev/null 2>&1 || true
(cd "$WORK/src" && CARGO_TARGET_DIR="$WORK/target" \
  cargo build --locked -p hmmly-auth-wasm --target wasm32-unknown-unknown --release)

echo "[auth-wasm] Generating browser bindings..."
rm -f "$OUT_DIR"/*
wasm-bindgen --target web --out-dir "$OUT_DIR" --out-name hmmly_auth_wasm \
  "$WORK/target/wasm32-unknown-unknown/release/hmmly_auth_wasm.wasm"

cat > "$OUT_DIR/VERSION" <<EOF
hmmly-auth $HMMLY_AUTH_TAG
commit $COMMIT
wasm-bindgen $BINDGEN_WANT
EOF

echo "[auth-wasm] Done. Artifacts written to ui/scripts/opaque-client/:"
ls -lh "$OUT_DIR"
