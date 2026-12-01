#!/usr/bin/env bash
# Regenerates the Kotlin bindings of rust/crates/voicetrans-ffi into
# app/src/main/java/io/github/thanhngochoang/voicetrans/core/ffi/ (committed; CI checks they are current).
# Builds the host cdylib and reads the UniFFI metadata from it, so it needs only cargo, not the NDK.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT/rust"

cargo build --release -p voicetrans-ffi --lib
case "$(uname -s)" in
  Darwin) LIB=libvoicetrans_ffi.dylib ;;
  MINGW* | MSYS* | CYGWIN*) LIB=voicetrans_ffi.dll ;;
  *) LIB=libvoicetrans_ffi.so ;;
esac

cargo run --release -p voicetrans-ffi --features bindgen --bin uniffi-bindgen -- \
  generate --library "target/release/$LIB" --language kotlin \
  --out-dir "$ROOT/app/src/main/java" --no-format
