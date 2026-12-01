#!/usr/bin/env bash
# Archive the iOS app and (optionally) upload it to TestFlight, from a Mac whose Xcode is signed in to the
# Apple Developer team that owns the app. Run it by hand on that Mac; CI does not run it.
#
#   BRAGI_APPLE_TEAM_ID=XXXXXXXXXX scripts/testflight-ios.sh archive   # build and sign the archive only
#   BRAGI_APPLE_TEAM_ID=XXXXXXXXXX scripts/testflight-ios.sh upload    # archive, then send it to App Store Connect
#
# BRAGI_APPLE_TEAM_ID  the 10-character team id (Xcode > Settings > Accounts, or developer.apple.com > Membership).
# BRAGI_IOS_BUILD_NUMBER  optional CFBundleVersion; it must be higher than any build already uploaded for
#                      this version (default: the number after the + in app/pubspec.yaml).
#
# Signing is automatic: `xcodebuild -allowProvisioningUpdates` uses the account Xcode is signed in to, and may
# register the App ID and create a distribution certificate and profile in that team the first time. The app
# record (bundle id org.weirdbrains.bragi) must already exist in App Store Connect. `upload` needs no API key:
# the export step uploads with Xcode's signed-in account. (docs/RELEASES.md, "TestFlight")
set -euo pipefail
mode="${1:-archive}"
case "$mode" in archive | upload) ;; *) echo "usage: $0 archive|upload" >&2; exit 2 ;; esac
: "${BRAGI_APPLE_TEAM_ID:?set BRAGI_APPLE_TEAM_ID to your Apple Developer team id}"
[ "$(uname -s)" = Darwin ] || { echo "needs macOS with Xcode" >&2; exit 1; }
cd "$(dirname "$0")/.."
root=$(pwd)
build_number="${BRAGI_IOS_BUILD_NUMBER:-$(sed -n 's/^version: *[0-9][^+ ]*+\([0-9]*\).*/\1/p' app/pubspec.yaml)}"
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-15.0}"
out="$root/build-ios-testflight"
rm -rf "$out"
mkdir -p "$out"

# Flutter first: it builds the Rust bridge and writes the config the Xcode project reads.
( cd app && flutter build ios --release --no-codesign --build-number "$build_number" )

xcodebuild -workspace app/ios/Runner.xcworkspace -scheme Runner -configuration Release \
  -destination 'generic/platform=iOS' -archivePath "$out/Bragi.xcarchive" \
  -allowProvisioningUpdates \
  DEVELOPMENT_TEAM="$BRAGI_APPLE_TEAM_ID" CODE_SIGN_STYLE=Automatic \
  archive

if [ "$mode" = archive ]; then
  echo "archive: $out/Bragi.xcarchive (not uploaded)"
  exit 0
fi

cat > "$out/ExportOptions.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>method</key><string>app-store-connect</string>
  <key>destination</key><string>upload</string>
  <key>teamID</key><string>$BRAGI_APPLE_TEAM_ID</string>
  <key>signingStyle</key><string>automatic</string>
  <key>uploadSymbols</key><true/>
  <key>manageAppVersionAndBuildNumber</key><false/>
</dict>
</plist>
PLIST
xcodebuild -exportArchive -archivePath "$out/Bragi.xcarchive" -exportOptionsPlist "$out/ExportOptions.plist" \
  -exportPath "$out/export" -allowProvisioningUpdates
echo "uploaded build $build_number; it shows in App Store Connect > TestFlight after Apple finishes processing it"
