#!/bin/bash
# Cross-compile macn-play as a static library for aarch64-apple-ios.
# IPADN+ links this in-process because iOS cannot spawn helper processes.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="${1:-$ROOT/iPadn-iOS/build/playhelper/libmacn_play.a}"
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-16.0}"

if ! command -v rustc >/dev/null 2>&1 || ! command -v cargo >/dev/null 2>&1; then
    echo "error: rustc and cargo are required to build macn-play for iOS" >&2
    exit 1
fi
if ! command -v rustup >/dev/null 2>&1; then
    echo "error: rustup is required to add the aarch64-apple-ios target" >&2
    exit 1
fi
rustup target add aarch64-apple-ios

if command -v xcrun >/dev/null 2>&1; then
    export SDKROOT="${SDKROOT:-$(xcrun --sdk iphoneos --show-sdk-path)}"
fi

cd "$ROOT/mac/PlayHelper"
cargo build --release --target aarch64-apple-ios --lib
LIB="$ROOT/mac/PlayHelper/target/aarch64-apple-ios/release/libmacn_play.a"
if [[ ! -f "$LIB" ]]; then
    echo "error: $LIB was not produced" >&2
    exit 1
fi
mkdir -p "$(dirname "$OUT")"
cp "$LIB" "$OUT"
# Drop debug symbols so force-loading the archive doesn't balloon the IPA.
if command -v xcrun >/dev/null 2>&1; then
    xcrun strip -S "$OUT" 2>/dev/null || true
fi
rustc --version > "$(dirname "$OUT")/rustc.version"
echo "built $OUT ($(wc -c < "$OUT") bytes)"
