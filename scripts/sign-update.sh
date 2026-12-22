#!/usr/bin/env bash
set -euo pipefail
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
build="src-tauri/target/$TARGET/release"
version="$(node -p "require('./src-tauri/tauri.conf.json').version")"
out="$build/bundle/updates"
mkdir -p "$out"
archive="$out/clash-way-$version-${TARGET%%-*}.app.tar.gz"
COPYFILE_DISABLE=1 tar -czf "$archive" -C "$build/bundle/macos" 'Clash Way.app'
if [[ "$DISTRIBUTE" == true ]]; then
  test -n "$TAURI_SIGNING_PRIVATE_KEY" && test -n "$CLASH_WAY_UPDATER_PUBKEY" || exit 1
  printf '%s' "$CLASH_WAY_UPDATER_PUBKEY" | base64 -D > "$scratch/public"
  pnpm tauri signer sign "$archive" >/dev/null
else
  unset TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD
  pnpm tauri signer generate -w "$scratch/test.key" -p ci-test >/dev/null
  base64 -D -i "$scratch/test.key.pub" -o "$scratch/public"
  pnpm tauri signer sign -f "$scratch/test.key" -p ci-test "$archive" >/dev/null
fi
base64 -D -i "$archive.sig" -o "$scratch/signature"
lib="$(find "$build/deps" -name 'libminisign_verify-*.rlib' -print -quit)"
test -n "$lib"
rustc --edition 2021 --target "$TARGET" -O -L "dependency=$build/deps" --extern "minisign_verify=$lib" scripts/verify-update.rs -o "$scratch/check"
"$scratch/check" "$scratch/public" "$scratch/signature" "$archive"
