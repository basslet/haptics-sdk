#!/bin/bash
# SPDX-License-Identifier: MIT
#
# Builds libhaptics_sdk.so for Android apps.
#   ANDROID_NDK_HOME=<folder of the NDK> build_android.sh <output folder> <ABI>...
# An ABI is arm64-v8a or armeabi-v7a. Each gets a folder of its name in the output folder.
set -eu -o pipefail

fail() {
  echo "error: $1" >&2
  exit 1
}

[ $# -ge 2 ] || fail "usage: build_android.sh <output folder> <ABI>..."
out=$1
shift
sdk="$(cd "$(dirname "$0")/../.." && pwd)"
built="${CARGO_TARGET_DIR:-$sdk/target}"
# The oldest Android with waveforms that have a strength
api=26

command -v cargo >/dev/null || fail "Rust is not installed. Get it from https://rustup.rs"
[ -d "${ANDROID_NDK_HOME:-}" ] || fail "ANDROID_NDK_HOME has to name the folder of the Android NDK."
tools="$(echo "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*)"
[ -d "$tools" ] || fail "No Android NDK in $ANDROID_NDK_HOME"

for abi in "$@"; do
  case $abi in
    arm64-v8a) target=aarch64-linux-android clang=$target ;;
    armeabi-v7a) target=armv7-linux-androideabi clang=armv7a-linux-androideabi ;;
    *) fail "The Haptics SDK is not built for $abi." ;;
  esac
  [ -d "$(rustc --print sysroot)/lib/rustlib/$target" ] ||
    fail "Rust cannot build for $abi yet. Run: rustup target add $target"
  name=$(echo $target | tr - _)
  linker=CARGO_TARGET_$(echo "$name" | tr '[:lower:]' '[:upper:]')_LINKER
  # Rust writes the paths of its sources into the library, and they begin with the builder's name.
  # Android 15 can have memory pages of 16 KB, for which older NDKs do not link by themselves.
  env "CC_$name=$tools/bin/$clang$api-clang" "AR_$name=$tools/bin/llvm-ar" \
    "$linker=$tools/bin/$clang$api-clang" \
    "BINDGEN_EXTRA_CLANG_ARGS_$name=--sysroot=$tools/sysroot" \
    "CARGO_ENCODED_RUSTFLAGS=--remap-path-prefix=$HOME=/home"$'\x1f-Clink-arg=-Wl,-z,max-page-size=16384' \
    cargo rustc --release --locked --package haptics_sdk_mobile --features android --lib \
    --crate-type cdylib --target "$target" --manifest-path "$sdk/Cargo.toml" --target-dir "$built"
  mkdir -p "$out/$abi"
  cp "$built/$target/release/libhaptics_sdk.so" "$out/$abi/"
done
