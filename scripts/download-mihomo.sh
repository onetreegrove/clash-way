#!/bin/bash
set -euo pipefail

case "$(uname -m)" in
  arm64)
    target=aarch64-apple-darwin
    asset=arm64
    checksum=909d7c1be413e9f3e87990a23e7392ee48ce947ae158b23d399b97d191ac1907
    ;;
  x86_64)
    target=x86_64-apple-darwin
    asset=amd64-compatible
    checksum=98c752f8e5de8e50134ea2e377ea9d918980668b52628427f71fbd5c202a1eca
    ;;
  *) echo 'Unsupported macOS architecture' >&2; exit 1 ;;
esac

cd "$(dirname "$0")/.."
mkdir -p src-tauri/bin
temporary="$(mktemp -d)"
trap 'rm -rf "$temporary"' EXIT
curl --fail --location --silent --show-error --retry 3 \
  "https://github.com/MetaCubeX/mihomo/releases/download/v1.18.9/mihomo-darwin-${asset}-v1.18.9.gz" \
  --output "$temporary/mihomo.gz"
gunzip "$temporary/mihomo.gz"
echo "${checksum}  ${temporary}/mihomo" | shasum -a 256 -c -
install -m 0755 "$temporary/mihomo" "src-tauri/bin/mihomo-${target}"
