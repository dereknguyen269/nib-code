#!/usr/bin/env bash
# Build dist/Nib.app from the release binary, ad-hoc signed and ready to copy
# into /Applications. Optional DMG for handing the app to someone else.
#
#   scripts/bundle-app.sh             # build dist/Nib.app
#   scripts/bundle-app.sh --dmg       # ... and dist/Nib-<version>.dmg
#   scripts/bundle-app.sh --install   # ... and copy it into /Applications
#   scripts/bundle-app.sh --universal # arm64 + x86_64 (needs both targets)
#
# Flags combine. --no-build reuses target/release/nib (fast iteration).
set -euo pipefail
cd "$(dirname "$0")/.."

APP_NAME="Nib"
BUNDLE_ID="dev.nibcode.nib"
EXEC_NAME="nib"
DIST="dist"
APP="$DIST/$APP_NAME.app"

DMG=0
INSTALL=0
UNIVERSAL=0
BUILD=1

for arg in "$@"; do
  case "$arg" in
    --dmg) DMG=1 ;;
    --install) INSTALL=1 ;;
    --universal) UNIVERSAL=1 ;;
    --no-build) BUILD=0 ;;
    -h|--help) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown flag: $arg (try --help)" >&2; exit 2 ;;
  esac
done

[ "$(uname -s)" = "Darwin" ] || { echo "bundling requires macOS" >&2; exit 1; }

SPARKLE_DIR="${NIB_SPARKLE_DIR:-}"
UPDATE_FEED="${NIB_UPDATE_FEED_URL:-}"
UPDATE_KEY="${NIB_UPDATE_PUBLIC_KEY:-}"
if [[ -n "$SPARKLE_DIR$UPDATE_FEED$UPDATE_KEY" ]]; then
  if [[ ! -f "$SPARKLE_DIR/Sparkle.framework/Sparkle" ||
        ! -f "$SPARKLE_DIR/LICENSE" ||
        ! "$UPDATE_FEED" =~ ^https://[^/[:space:]]+/(.+/)?appcast\.xml$ ||
        ! "$UPDATE_KEY" =~ ^[A-Za-z0-9+/]{43}=$ ]]; then
    echo "Set NIB_SPARKLE_DIR to an extracted Sparkle distribution, NIB_UPDATE_FEED_URL to its public HTTPS appcast.xml URL, and NIB_UPDATE_PUBLIC_KEY to its EdDSA public key." >&2
    exit 2
  fi
fi

VERSION="$(awk -F'"' '/^version *=/{print $2; exit}' nib/Cargo.toml)"
[ -n "$VERSION" ] || { echo "could not read version from nib/Cargo.toml" >&2; exit 1; }

BIN="target/release/$EXEC_NAME"
if [ "$BUILD" = 1 ]; then
  if [ "$UNIVERSAL" = 1 ]; then
    for target in aarch64-apple-darwin x86_64-apple-darwin; do
      if ! rustup target list --installed | grep -qx "$target"; then
        echo "missing rust target $target — run: rustup target add $target" >&2
        exit 1
      fi
      cargo build --release --locked -p nib --target "$target"
    done
    mkdir -p "$DIST"
    BIN="$DIST/$EXEC_NAME-universal"
    lipo -create \
      "target/aarch64-apple-darwin/release/$EXEC_NAME" \
      "target/x86_64-apple-darwin/release/$EXEC_NAME" \
      -output "$BIN"
    echo "lipo: $(lipo -archs "$BIN")"
  else
    cargo build --release --locked -p nib
    BIN="target/release/$EXEC_NAME"
  fi
fi
[ -x "$BIN" ] || { echo "missing binary $BIN (run without --no-build)" >&2; exit 1; }

# --- icon -------------------------------------------------------------------
if [ ! -f packaging/AppIcon.icns ] && [ -f packaging/AppIcon.svg ]; then
  scripts/make-icon.sh
fi

# --- assemble the bundle ----------------------------------------------------
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/$EXEC_NAME"
cp nib-ui/assets/fonts/Inter-OFL.txt "$APP/Contents/Resources/Inter-OFL.txt"
cp nib-ui/assets/fonts/JetBrainsMono-OFL.txt "$APP/Contents/Resources/JetBrainsMono-OFL.txt"
cp THIRD_PARTY_NOTICES.md "$APP/Contents/Resources/THIRD_PARTY_NOTICES.md"
chmod +x "$APP/Contents/MacOS/$EXEC_NAME"
sed "s/__VERSION__/$VERSION/g" packaging/Info.plist > "$APP/Contents/Info.plist"
printf 'APPL????' > "$APP/Contents/PkgInfo"
if [ -f packaging/AppIcon.icns ]; then
  cp packaging/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
fi

if [[ -n "$SPARKLE_DIR" ]]; then
  mkdir -p "$APP/Contents/Frameworks"
  ditto "$SPARKLE_DIR/Sparkle.framework" "$APP/Contents/Frameworks/Sparkle.framework"
  cp "$SPARKLE_DIR/LICENSE" "$APP/Contents/Resources/Sparkle-LICENSE"
  plist="$APP/Contents/Info.plist"
  plutil -insert SUFeedURL -string "$UPDATE_FEED" "$plist"
  plutil -insert SUPublicEDKey -string "$UPDATE_KEY" "$plist"
  plutil -insert SUVerifyUpdateBeforeExtraction -bool YES "$plist"
  plutil -insert SURequireSignedFeed -bool YES "$plist"
  plutil -insert SUEnableAutomaticChecks -bool NO "$plist"
fi

plutil -lint "$APP/Contents/Info.plist" >/dev/null
codesign --force --sign - --timestamp=none "$APP" >/dev/null 2>&1
codesign --verify --deep --strict "$APP"

echo "bundle: $APP (version $VERSION, $(du -sh "$APP" | cut -f1))"

# --- optional dmg -----------------------------------------------------------
if [ "$DMG" = 1 ]; then
  dmg="$DIST/$APP_NAME-$VERSION.dmg"
  stage="$(mktemp -d)"
  trap 'rm -rf "$stage"' EXIT
  ditto "$APP" "$stage/$APP_NAME.app"
  ln -s /Applications "$stage/Applications"
  rm -f "$dmg"
  hdiutil create -quiet -volname "$APP_NAME" -srcfolder "$stage" \
    -ov -format UDZO "$dmg"
  echo "dmg:    $dmg ($(du -sh "$dmg" | cut -f1))"
  echo "install: open \"$dmg\" and drag $APP_NAME to Applications"
fi

# --- optional install -------------------------------------------------------
if [ "$INSTALL" = 1 ]; then
  if [ -w /Applications ]; then
    DEST="/Applications/$APP_NAME.app"
  else
    mkdir -p "$HOME/Applications"
    DEST="$HOME/Applications/$APP_NAME.app"
  fi
  rm -rf "$DEST"
  ditto "$APP" "$DEST"
  echo "installed: $DEST"
  echo "launch:    open -a \"$DEST\""
fi
