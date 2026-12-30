#!/usr/bin/env bash
# Builds and signs the experimental Rusty Teams Android APK without Gradle,
# using cargo-ndk + javac + d8 + aapt2 + zipalign + apksigner.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR"

export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/30.0.16248370}"
if ! command -v javac >/dev/null 2>&1 && [[ -x "$HOME/.local/jdk-21/bin/javac" ]]; then
  export PATH="$HOME/.local/jdk-21/bin:$PATH"
fi
BUILD_TOOLS="$ANDROID_HOME/build-tools/37.0.0"
PLATFORM_JAR="$ANDROID_HOME/platforms/android-37.2/android.jar"
OUT_DIR="$SCRIPT_DIR/build"
CLASSES_DIR="$OUT_DIR/classes"
APK_UNALIGNED="$OUT_DIR/rusty-teams-exp-unaligned.apk"
APK_ALIGNED="$OUT_DIR/rusty-teams-exp.apk"
KEYSTORE="$OUT_DIR/debug.keystore"

echo "==> Building arm64-v8a native library with cargo-ndk..."
cargo +1.100.1 ndk -t arm64-v8a -P 26 -o "$OUT_DIR/jniLibs" build --release

echo "==> Compiling GpuiInputActivity.java with javac + d8..."
rm -rf "$CLASSES_DIR"
mkdir -p "$CLASSES_DIR" "$OUT_DIR/apk_root/lib/arm64-v8a"
javac --release 11 -classpath "$PLATFORM_JAR" -d "$CLASSES_DIR" \
  "$SCRIPT_DIR/java/dev/gpui/mobile/GpuiInputActivity.java"
"$BUILD_TOOLS/d8" --lib "$PLATFORM_JAR" --output "$OUT_DIR/apk_root" \
  $(find "$CLASSES_DIR" -name '*.class')

echo "==> Compiling resources & packaging APK with aapt2..."
cp "$OUT_DIR/jniLibs/arm64-v8a/librusty_teams_android.so" "$OUT_DIR/apk_root/lib/arm64-v8a/"
rm -f "$APK_UNALIGNED" "$APK_ALIGNED" "$OUT_DIR/res.zip"
"$BUILD_TOOLS/aapt2" compile --dir "$SCRIPT_DIR/res" -o "$OUT_DIR/res.zip"
"$BUILD_TOOLS/aapt2" link \
  -o "$APK_UNALIGNED" \
  -I "$PLATFORM_JAR" \
  --manifest "$SCRIPT_DIR/AndroidManifest.xml" \
  --min-sdk-version 26 \
  --target-sdk-version 37 \
  "$OUT_DIR/res.zip"

(cd "$OUT_DIR/apk_root" && zip -q -r -0 "$APK_UNALIGNED" lib/ classes.dex)

echo "==> Aligning APK..."
"$BUILD_TOOLS/zipalign" -f -p 4 "$APK_UNALIGNED" "$APK_ALIGNED"

if [[ ! -f "$KEYSTORE" ]]; then
  echo "==> Generating debug keystore..."
  keytool -genkeypair -v \
    -keystore "$KEYSTORE" \
    -storepass android \
    -alias androiddebugkey \
    -keypass android \
    -keyalg RSA \
    -keysize 2048 \
    -validity 10000 \
    -dname "CN=Android Debug,O=Android,C=US" >/dev/null 2>&1
fi

echo "==> Signing APK..."
"$BUILD_TOOLS/apksigner" sign \
  --ks "$KEYSTORE" \
  --ks-pass pass:android \
  --key-pass pass:android \
  "$APK_ALIGNED"

ls -lh "$APK_ALIGNED"

if [[ "${1:-}" == "--install" ]]; then
  echo "==> Installing APK via adb..."
  adb install -r "$APK_ALIGNED"
  adb shell am start -n app.rustyteams.mobile.experimental/dev.gpui.mobile.GpuiInputActivity
fi
