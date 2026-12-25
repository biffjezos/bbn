#!/usr/bin/env bash
# ============================================================
# build-keys-wasm.sh
# Builds the browser key client (fingerprints, pins, wrapped private key) from hmmly-security at a pinned commit and writes the
# artifacts to ui/scripts/keys-client/ (they are committed; CI does not rebuild them, it VERIFIES them).
#
#   scripts/build-keys-wasm.sh            # rebuild and overwrite ui/scripts/keys-client/
#   scripts/build-keys-wasm.sh --verify   # rebuild into a temp dir and compare with the committed
#                                         # SHA256SUMS; changes nothing; exit 1 on any difference
#
# The recipe (pinned compiler, `--locked`, path remapping, wasm-bindgen without name section, wasm-opt -Oz)
# belongs to the library: this script fetches the pinned version and runs the library's own
# scripts/release-assets.sh, which also writes SHA256SUMS, SRI (sha384) and BUILD-INFO next to the files.
# Same inputs give byte-identical files, whatever directory or machine builds them.
#
# HMMLY_SECURITY_REF is the same commit as the `rev` of the hmmly crates in services/*/Cargo.toml: bump them together,
# otherwise browser and server can drift apart.
#
# Needs: git, rustup (the library pins its compiler in rust-toolchain.toml and installs it), curl, openssl,
# and wasm-bindgen-cli at EXACTLY the version in the library's Cargo.lock (`cargo install wasm-bindgen-cli
# --version <v> --locked`). binaryen (wasm-opt) is downloaded here and checked against the SHA-256 below.
# ============================================================
set -euo pipefail

HMMLY_SECURITY_REF="${HMMLY_SECURITY_REF:-3b7e83ddcbbfb447ae60a39ebf28338ff264ddca}"
REPO="https://github.com/biffjezos/hmmly-security"

# binaryen release the library pins (scripts/toolchain.env). The SHA-256 was computed from the downloaded
# tarball and equals the published .sha256 of that GitHub release (2026-12-01). Once the library fills in the
# same value in its toolchain.env, this block can call the library's scripts/install-binaryen.sh instead.
BINARYEN_VERSION=121
BINARYEN_SHA256=c90e0e295e8f8484ba5b47da92f26e5d1d18db6cd2fcc0c5cc265a5a73609f17

MODE=build
[ "${1:-}" = "--verify" ] && MODE=verify

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="$ROOT_DIR/ui/scripts/keys-client"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

if ! command -v wasm-opt >/dev/null || ! wasm-opt --version | grep -q "version ${BINARYEN_VERSION} "; then
  echo "[keys-wasm] Installing binaryen ${BINARYEN_VERSION} (checked against its SHA-256)..."
  name="binaryen-version_${BINARYEN_VERSION}-x86_64-linux.tar.gz"
  curl --fail --silent --show-error --location -o "$WORK/$name" \
    "https://github.com/WebAssembly/binaryen/releases/download/version_${BINARYEN_VERSION}/$name"
  echo "$BINARYEN_SHA256  $WORK/$name" | sha256sum --check --status || { echo "[keys-wasm] binaryen checksum mismatch" >&2; exit 1; }
  mkdir -p "$WORK/binaryen"
  tar -xzf "$WORK/$name" -C "$WORK/binaryen" --strip-components=1
  export PATH="$WORK/binaryen/bin:$PATH"
fi

echo "[keys-wasm] Fetching $REPO at $HMMLY_SECURITY_REF..."
git init --quiet "$WORK/src"
git -C "$WORK/src" fetch --quiet --depth 1 "$REPO" "$HMMLY_SECURITY_REF"
git -C "$WORK/src" checkout --quiet FETCH_HEAD
COMMIT="$(git -C "$WORK/src" rev-parse HEAD)"

echo "[keys-wasm] Building with the library's scripts/release-assets.sh..."
(cd "$WORK/src" && cargo fetch --locked --quiet && scripts/release-assets.sh hmmly-keys-wasm "$WORK/out")

if [ "$MODE" = "verify" ]; then
  # Compare the rebuilt files with what is committed (hash of every built file).
  if (cd "$OUT_DIR" && sha256sum --check --quiet SHA256SUMS) && diff -u "$OUT_DIR/SHA256SUMS" "$WORK/out/SHA256SUMS"; then
    echo "[keys-wasm] OK: the committed browser client is exactly what $HMMLY_SECURITY_REF builds."
    exit 0
  fi
  echo "[keys-wasm] MISMATCH: the committed browser client differs from a rebuild of $HMMLY_SECURITY_REF." >&2
  exit 1
fi

rm -f "$OUT_DIR"/*
cp "$WORK/out"/* "$OUT_DIR"/
cat > "$OUT_DIR/VERSION" <<EOF
hmmly-security $HMMLY_SECURITY_REF
commit $COMMIT
EOF

echo "[keys-wasm] Done. Artifacts written to ui/scripts/keys-client/:"
ls -lh "$OUT_DIR"
