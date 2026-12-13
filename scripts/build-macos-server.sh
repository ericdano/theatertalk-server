#!/bin/bash
# Builds the Rust server library for the macOS app (universal: Apple silicon
# and Intel) and regenerates its Swift bindings. Xcode runs this before each
# build; it can also be run by hand.
set -euo pipefail
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
export MACOSX_DEPLOYMENT_TARGET=14.0
# Xcode's build environment carries settings for its own target; give
# cargo's C builds (ring) a plain macOS SDK instead.
unset LIBRARY_PATH CPATH 2>/dev/null || true
export SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
GEN="$ROOT/macos/Generated"
LIB="$ROOT/target/macos-universal"
cd "$ROOT"

TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
installed="$(rustup target list --installed)"
for t in "${TARGETS[@]}"; do
  grep -qx "$t" <<<"$installed" || rustup target add "$t"
  cargo build --release -p mumble-server-ffi --lib --target "$t"
done

mkdir -p "$LIB" "$GEN"
lipo -create -output "$LIB/libmumble_server_ffi.a" \
  "target/aarch64-apple-darwin/release/libmumble_server_ffi.a" \
  "target/x86_64-apple-darwin/release/libmumble_server_ffi.a"

host_lib="target/aarch64-apple-darwin/release/libmumble_server_ffi.dylib"
[ "$(uname -m)" = "x86_64" ] && host_lib="target/x86_64-apple-darwin/release/libmumble_server_ffi.dylib"
cargo run -q --release -p mumble-server-ffi --bin uniffi-bindgen -- \
  generate --library "$host_lib" --language swift --out-dir "$GEN"
mv -f "$GEN/mumble_server_ffiFFI.modulemap" "$GEN/module.modulemap"
echo "Built $LIB/libmumble_server_ffi.a and Swift bindings in $GEN"
