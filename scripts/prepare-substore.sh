#!/usr/bin/env bash
set -euo pipefail
destination="${1:?missing fresh destination}"
mkdir -p "$destination"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
fetch() {
  curl --proto '=https' --fail --location --silent --show-error --retry 3 --output "$scratch/$2" "https://github.com/sub-store-org/$1/releases/download/$3/$2"
  echo "$4  $scratch/$2" | shasum -a 256 -c -
}

fetch Sub-Store sub-store.bundle.js 2.45.0 6f608ef99e2cd518a0b86efa41980f02a1ddca91befb4ac23c915898f734159a
fetch Sub-Store-Front-End dist.zip 2.34.6 76d19dc3fcef5ee6faeefba43e44c9a983fdabad85ff792d0372da6c4d648c5f
unzip -q "$scratch/dist.zip" -d "$scratch/web"
entry="$(find "$scratch/web" -name index.html -type f -print -quit)"
test -n "$entry"
cp -R "$(dirname "$entry")" "$destination/web"
cp "$scratch/sub-store.bundle.js" "$destination/backend.cjs"
cp "$(dirname "$0")/substore-parent.cjs" "$destination/parent.cjs"
cp "$(command -v node)" "$destination/node"
chmod 755 "$destination/node"
test -z "$(find "$destination" -type l -print -quit)"
"$destination/node" --version
