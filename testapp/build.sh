#!/bin/bash
# Builds testapp/build/CUTestApp.app with swiftc (no Xcode project, no SwiftPM needed).
#
#   ./build.sh            build if any source is newer than the binary
#   ./build.sh --force    always rebuild
#   DEBUG=1 ./build.sh    -Onone -g instead of -O
set -euo pipefail
cd "$(dirname "$0")"

APP=build/CUTestApp.app
BIN="$APP/Contents/MacOS/CUTestApp"
FORCE=0
[[ "${1:-}" == "--force" ]] && FORCE=1

if [[ $FORCE == 0 && -x "$BIN" && -f "$APP/Contents/Info.plist" ]]; then
    newer=$(find Sources build.sh -newer "$BIN" -type f | head -n 1)
    if [[ -z "$newer" ]]; then
        echo "CUTestApp is up to date: $APP"
        exit 0
    fi
fi

ARCH=$(uname -m)
SDK=$(xcrun --sdk macosx --show-sdk-path)
OPT=(-O)
[[ -n "${DEBUG:-}" ]] && OPT=(-Onone -g)

mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
xcrun swiftc "${OPT[@]}" -swift-version 5 -module-name CUTestApp \
    -target "$ARCH-apple-macos14.0" -sdk "$SDK" \
    -framework AppKit -framework SwiftUI -framework QuartzCore \
    -o "$BIN" Sources/*.swift

VERSION=$(sed -n 's/^let appVersion = "\(.*\)"/\1/p' Sources/Config.swift)
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key><string>en</string>
    <key>CFBundleExecutable</key><string>CUTestApp</string>
    <key>CFBundleIdentifier</key><string>dev.computer-use.testapp</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleName</key><string>CUTestApp</string>
    <key>CFBundleDisplayName</key><string>CU Test App</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$VERSION</string>
    <key>LSMinimumSystemVersion</key><string>14.0</string>
    <key>NSPrincipalClass</key><string>CUTestApp.JournalApplication</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
PLIST
printf 'APPL????' > "$APP/Contents/PkgInfo"
codesign --force --sign - "$APP" >/dev/null 2>&1
echo "built $APP"
