#!/bin/bash
# Builds TheaterTalk Server for release: universal Release build, signed with
# a Developer ID certificate (hardened runtime, secure timestamp), notarized
# and stapled, then zipped into dist/.
#
#   NOTARY_PROFILE=theatertalk scripts/release-macos.sh
#
# Store the notary credentials once with
#   xcrun notarytool store-credentials theatertalk \
#     --key ~/.appstoreconnect/private_keys/AuthKey_<KEYID>.p8 \
#     --key-id <KEYID> --issuer <ISSUER-UUID>
# Set SKIP_NOTARIZE=1 to stop after signing.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT/macos"

IDENTITY="${SIGN_IDENTITY:-Developer ID Application}"
BUILD="$ROOT/macos/build/release"
DIST="$ROOT/dist"
APP="$BUILD/Build/Products/Release/TheaterTalk Server.app"

xcodegen -q
rm -rf "$BUILD"
xcodebuild -project TheaterTalkServer.xcodeproj -scheme TheaterTalkServer \
  -configuration Release -derivedDataPath "$BUILD" \
  ARCHS="arm64 x86_64" ONLY_ACTIVE_ARCH=NO \
  CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY="$IDENTITY" \
  OTHER_CODE_SIGN_FLAGS="--timestamp" ENABLE_HARDENED_RUNTIME=YES \
  build | grep -E "error:|BUILD" || true
[ -d "$APP" ] || { echo "build failed" >&2; exit 1; }

codesign --verify --strict --deep --verbose=2 "$APP"
codesign -dv "$APP" 2>&1 | grep -E "Authority=Developer ID|flags=.*runtime" >/dev/null ||
  { echo "not signed with Developer ID and hardened runtime" >&2; exit 1; }

VERSION="$(defaults read "$APP/Contents/Info.plist" CFBundleShortVersionString)"
mkdir -p "$DIST"
ZIP="$DIST/TheaterTalk-Server-$VERSION.zip"
rm -f "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"

if [ "${SKIP_NOTARIZE:-0}" = 1 ]; then
  echo "Signed (not notarized): $ZIP"
  exit 0
fi

xcrun notarytool submit "$ZIP" --keychain-profile "${NOTARY_PROFILE:-theatertalk}" --wait
xcrun stapler staple "$APP"
rm -f "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"
spctl --assess --type execute --verbose=2 "$APP"
shasum -a 256 "$ZIP"
echo "Notarized: $ZIP"
