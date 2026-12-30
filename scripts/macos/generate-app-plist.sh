#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 4 ]; then
  echo "usage: $0 <app-bundle> <executable> <version> <minimum-macos-version>" >&2
  exit 2
fi

app="$1"
binary="$2"
version="$3"
minimumSystemVersion="$4"

mkdir -p "$app/Contents/Resources"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>Rusty Teams</string>
    <key>CFBundleDisplayName</key>
    <string>Rusty Teams</string>
    <key>CFBundleIdentifier</key>
    <string>app.rusty-teams.teams</string>
    <key>CFBundleExecutable</key>
    <string>$binary</string>
    <key>CFBundleIconFile</key>
    <string>icon</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>LSMinimumSystemVersion</key>
    <string>$minimumSystemVersion</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleURLName</key>
            <string>app.rusty-teams.teams.msteams</string>
            <key>CFBundleURLSchemes</key>
            <array>
                <string>msteams</string>
                <string>web+msteams</string>
            </array>
        </dict>
    </array>
    <key>NSMicrophoneUsageDescription</key>
    <string>Rusty Teams uses your microphone for calls.</string>
    <key>NSBluetoothAlwaysUsageDescription</key>
    <string>Rusty Teams uses Bluetooth to find meeting rooms close to you.</string>
    <key>NSCameraUsageDescription</key>
    <string>Rusty Teams uses your camera for video calls.</string>
    <key>NSScreenCaptureUsageDescription</key>
    <string>Rusty Teams shares your screen in meetings.</string>
    <key>NSAudioCaptureUsageDescription</key>
    <string>Rusty Teams shares your computer sound in meetings when you turn that on.</string>
    <key>NSBluetoothAlwaysUsageDescription</key>
    <string>Rusty Teams' sign-in browser uses Bluetooth to reach your phone when you sign in with a passkey.</string>
</dict>
</plist>
PLIST
