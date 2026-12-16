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
#
# Auto-update: the script also writes dist/appcast.xml, the Sparkle feed the
# app reads. Attach it to the GitHub release next to the zip; the app looks
# for it at releases/latest/download/appcast.xml. The feed is signed with the
# EdDSA key in the login keychain (account "theatertalk", made once with
# Sparkle's generate_keys --account theatertalk). Back that key up with
# generate_keys --account theatertalk -x <file>: without it, apps already
# installed cannot accept any later update. Never commit the exported key.
# Optional: NOTES=<file> with release notes (HTML) shown in the update prompt.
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
  CODE_SIGN_INJECT_BASE_ENTITLEMENTS=NO \
  build | grep -E "error:|BUILD" || true
[ -d "$APP" ] || { echo "build failed" >&2; exit 1; }

# Xcode copies Sparkle's helpers with Sparkle's own signatures; notarization
# needs every piece signed with our Developer ID, hardened runtime and a
# timestamp. Inside out, then the app again.
sign() { codesign -f -s "$IDENTITY" -o runtime --timestamp "$@"; }
SPK="$APP/Contents/Frameworks/Sparkle.framework/Versions/B"
sign "$SPK/XPCServices/Installer.xpc"
sign --preserve-metadata=entitlements "$SPK/XPCServices/Downloader.xpc"
sign "$SPK/Autoupdate"
sign "$SPK/Updater.app"
sign "$APP/Contents/Frameworks/Sparkle.framework"
sign --preserve-metadata=entitlements,requirements,flags "$APP"

codesign --verify --strict --deep --verbose=2 "$APP"
sig="$(codesign -dvv "$APP" 2>&1)"
grep -q "Authority=Developer ID Application" <<<"$sig" && grep -q "flags=.*runtime" <<<"$sig" ||
  { echo "not signed with Developer ID and hardened runtime" >&2; exit 1; }
if codesign -d --entitlements - "$APP" 2>/dev/null | grep -q get-task-allow; then
  echo "get-task-allow is set; notarization would reject it" >&2; exit 1
fi

VERSION="$(defaults read "$APP/Contents/Info.plist" CFBundleShortVersionString)"
BUILD_NUMBER="$(defaults read "$APP/Contents/Info.plist" CFBundleVersion)"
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

# Sparkle feed for this release.
SIGN_UPDATE="$BUILD/SourcePackages/artifacts/sparkle/Sparkle/bin/sign_update"
ATTRS="$("$SIGN_UPDATE" --account theatertalk "$ZIP")" # sparkle:edSignature="…" length="…"
[[ "$ATTRS" == *edSignature* ]] || { echo "sign_update failed: $ATTRS" >&2; exit 1; }
DESC=""
[ -n "${NOTES:-}" ] && DESC="<description><![CDATA[$(cat "$NOTES")]]></description>"
REPO="https://github.com/ericdano/theatertalk-server"
cat > "$DIST/appcast.xml" <<EOF
<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
  <channel>
    <title>TheaterTalk Server</title>
    <item>
      <title>TheaterTalk Server $VERSION</title>
      <pubDate>$(LC_ALL=C date -u "+%a, %d %b %Y %H:%M:%S +0000")</pubDate>
      <sparkle:version>$BUILD_NUMBER</sparkle:version>
      <sparkle:shortVersionString>$VERSION</sparkle:shortVersionString>
      <sparkle:minimumSystemVersion>14.0</sparkle:minimumSystemVersion>
      <sparkle:fullReleaseNotesLink>$REPO/releases/tag/v$VERSION</sparkle:fullReleaseNotesLink>
      $DESC
      <enclosure url="$REPO/releases/download/v$VERSION/TheaterTalk-Server-$VERSION.zip" $ATTRS type="application/octet-stream"/>
    </item>
  </channel>
</rss>
EOF
echo "Notarized: $ZIP"
echo "Feed: $DIST/appcast.xml (attach both to release v$VERSION)"
