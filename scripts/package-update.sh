#!/usr/bin/env bash
# Build and sign a universal Nib update and its Sparkle feed on macOS.
set -euo pipefail
cd "$(dirname "$0")/.."

: "${NIB_SPARKLE_DIR:?Set NIB_SPARKLE_DIR to the extracted Sparkle distribution}"
: "${NIB_UPDATE_FEED_URL:?Set NIB_UPDATE_FEED_URL to the hosted HTTPS appcast.xml URL}"
: "${NIB_UPDATE_PUBLIC_KEY:?Set NIB_UPDATE_PUBLIC_KEY to the Sparkle EdDSA public key}"

generator="$NIB_SPARKLE_DIR/bin/generate_appcast"
key_tool="$NIB_SPARKLE_DIR/bin/generate_keys"
account="${NIB_UPDATE_KEY_ACCOUNT:-ed25519}"
if [[ ! -x "$generator" || ! -x "$key_tool" ]]; then
  echo "Sparkle generate_appcast or generate_keys is missing" >&2
  exit 2
fi
if [[ "$("$key_tool" --account "$account" -p)" != "$NIB_UPDATE_PUBLIC_KEY" ]]; then
  echo "The Sparkle key in Keychain does not match NIB_UPDATE_PUBLIC_KEY" >&2
  exit 2
fi

version="$(awk -F'"' '/^version *=/{print $2; exit}' nib/Cargo.toml)"
destination="dist/updates/$version"
if [[ -e "$destination" ]]; then
  echo "$destination already exists. Use a new version for a new update." >&2
  exit 2
fi

scripts/bundle-app.sh --universal
mkdir -p dist/updates
stage="$(mktemp -d dist/updates/.nib-update.XXXXXX)"
trap 'rm -rf "$stage"' EXIT

archive="$stage/Nib-$version-macos-universal.zip"
ditto -c -k --sequesterRsrc --keepParent dist/Nib.app "$archive"

"$generator" --account "$account" \
  --maximum-deltas 0 \
  --download-url-prefix "${NIB_UPDATE_FEED_URL%/*}/" \
  -o "$stage/appcast.xml" "$stage"

# The generator warns about some per-archive issues without failing.
if ! grep -Fq "Nib-$version-macos-universal.zip" "$stage/appcast.xml" ||
   ! grep -Fq 'sparkle:edSignature=' "$stage/appcast.xml"; then
  echo "Sparkle did not generate a signed feed entry for the update archive" >&2
  exit 1
fi

mv "$stage" "$destination"
echo "Upload the archive in $destination beside the hosted appcast.xml, then upload appcast.xml."
