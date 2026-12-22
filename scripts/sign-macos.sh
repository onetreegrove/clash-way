#!/usr/bin/env bash
set -euo pipefail
# Only called on tagged release builds. Sign nested Mach-O files before
# compiling the app so the privileged supervisor pins the signed bytes.
sign() {
  codesign --force --options runtime --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$@"
}
notarize() {
  xcrun notarytool submit "$1" --apple-id "$APPLE_ID" --password "$APPLE_PASSWORD" --team-id "$APPLE_TEAM_ID" --wait --output-format json > "$RUNNER_TEMP/notary.json"
  [[ "$(plutil -extract status raw "$RUNNER_TEMP/notary.json")" == Accepted ]]
  xcrun stapler staple "$2"
  xcrun stapler validate "$2"
}
if [[ "$1" == prepare ]]; then
  version="$(node -p "require('./src-tauri/tauri.conf.json').version")"
  [[ "$GITHUB_REF_NAME" == "v$version" ]]
  [[ "$APPLE_SIGNING_IDENTITY" == 'Developer ID Application: '* ]]
  test -n "$CLASH_WAY_UPDATER_PUBKEY"
  keychain="$RUNNER_TEMP/build.keychain-db"
  password="$(openssl rand -hex 24)"
  security create-keychain -p "$password" "$keychain"
  security set-keychain-settings -lut 7200 "$keychain"
  security unlock-keychain -p "$password" "$keychain"
  security list-keychains -d user -s "$keychain" login.keychain-db
  printf '%s' "$APPLE_CERTIFICATE" | base64 -D > "$RUNNER_TEMP/developer.p12"
  security import "$RUNNER_TEMP/developer.p12" -P "$APPLE_CERTIFICATE_PASSWORD" -A -t cert -f pkcs12 -k "$keychain" >/dev/null
  rm -f "$RUNNER_TEMP/developer.p12"
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
  binary="src-tauri/bin/mihomo-$TARGET"
  echo "$SIDECAR_SHA256  $binary" | shasum -a 256 -c -
  sign "$binary"
  sign --entitlements scripts/node-entitlements.plist src-tauri/substore-runtime/node
  signed="$(shasum -a 256 "$binary" | cut -d ' ' -f1)"
  for path in src-tauri/src/tun/{paths,supervisor}.rs; do
    grep -q "$SIDECAR_SHA256" "$path"
    sed -i '' "s/$SIDECAR_SHA256/$signed/g" "$path"
  done
  echo "SIGNED_SHA=$signed" >> "$GITHUB_ENV"
elif [[ "$1" == package ]]; then
  dir="src-tauri/target/$TARGET/release/bundle"
  app="$dir/macos/Clash Way.app"
  sign --entitlements src-tauri/Entitlements.plist "$app"
  codesign --verify --deep --strict "$app"
  ditto -c -k --keepParent "$app" "$RUNNER_TEMP/notary.zip"
  notarize "$RUNNER_TEMP/notary.zip" "$app"
  spctl --assess --type execute "$app"
  mkdir -p "$dir/dmg" "$RUNNER_TEMP/disk"
  ditto "$app" "$RUNNER_TEMP/disk/Clash Way.app"
  ln -s /Applications "$RUNNER_TEMP/disk/Applications"
  dmg="$dir/dmg/Clash-Way-$GITHUB_REF_NAME-$ARCH.dmg"
  hdiutil create -volname 'Clash Way' -srcfolder "$RUNNER_TEMP/disk" -format UDZO "$dmg"
  sign "$dmg"
  notarize "$dmg" "$dmg"
else
  exit 1
fi
