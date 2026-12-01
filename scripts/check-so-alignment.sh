#!/usr/bin/env bash
# Fails unless every arm64-v8a .so in the APK has all its LOAD segments aligned to at least 16 KB (0x4000),
# as Android 15+ devices with 16 KB pages require. Usage: scripts/check-so-alignment.sh <apk>
set -euo pipefail

APK="${1:?usage: $0 <apk>}"
# llvm-readelf: from $ANDROID_NDK_HOME, else the newest NDK under $ANDROID_HOME, $ANDROID_SDK_ROOT or
# ~/Library/Android/sdk (the first of those that has one), else from PATH.
READELF=""
for ndks in ${ANDROID_NDK_HOME:+"$ANDROID_NDK_HOME"} ${ANDROID_HOME:+"$ANDROID_HOME/ndk/*"} \
  ${ANDROID_SDK_ROOT:+"$ANDROID_SDK_ROOT/ndk/*"} "$HOME/Library/Android/sdk/ndk/*"; do
  # $ndks is a glob on purpose.
  # shellcheck disable=SC2086
  READELF="$(ls $ndks/toolchains/llvm/prebuilt/*/bin/llvm-readelf 2>/dev/null | sort -V | tail -n 1 || true)"
  [ -z "$READELF" ] || break
done
[ -n "$READELF" ] || READELF="$(command -v llvm-readelf || true)"
[ -n "$READELF" ] || { echo "llvm-readelf not found (install the NDK)" >&2; exit 2; }

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
unzip -q -o "$APK" 'lib/arm64-v8a/*.so' -d "$WORK" || { echo "no lib/arm64-v8a/*.so in $APK" >&2; exit 1; }

status=0
for so in "$WORK"/lib/arm64-v8a/*.so; do
  name="$(basename "$so")"
  # Program header rows: Type Offset VirtAddr PhysAddr FileSiz MemSiz Flg Align (Flg may be "R E", so take
  # the last field).
  min=""
  while read -r align; do
    value=$((align))
    if [ -z "$min" ] || [ "$value" -lt "$min" ]; then min=$value; fi
  done < <("$READELF" -lW "$so" | awk '$1 == "LOAD" { print $NF }')
  if [ -z "$min" ]; then
    echo "FAIL $name: no LOAD segments"; status=1
  elif [ "$min" -lt $((0x4000)) ]; then
    printf 'FAIL %s: LOAD alignment 0x%x < 0x4000\n' "$name" "$min"; status=1
  else
    printf 'ok   %s: LOAD alignment 0x%x\n' "$name" "$min"
  fi
done
exit $status
