#!/bin/bash
set -euo pipefail

case "$(uname -m)" in
  arm64)
    target=aarch64-apple-darwin
    asset=arm64
    checksum=059cdc6ea7b10b4fdbf61be6541160a833a095f53ba1618aec3363a8c37c0f05
    ;;
  x86_64)
    target=x86_64-apple-darwin
    asset=amd64-compatible
    checksum=fd30b232d11f0e3c7e5ac049bbf26bf84d9aeecca5de528eb739a84e2ddb18ed
    ;;
  *) echo 'Unsupported macOS architecture' >&2; exit 1 ;;
esac

cd "$(dirname "$0")/.."
mkdir -p src-tauri/bin
temporary="$(mktemp -d)"
trap 'rm -rf "$temporary"' EXIT
curl --fail --location --silent --show-error --retry 3 \
  "https://github.com/MetaCubeX/mihomo/releases/download/v1.19.35/mihomo-darwin-${asset}-v1.19.35.gz" \
  --output "$temporary/mihomo.gz"
gunzip "$temporary/mihomo.gz"
echo "${checksum}  ${temporary}/mihomo" | shasum -a 256 -c -
install -m 0755 "$temporary/mihomo" "src-tauri/bin/mihomo-${target}"
