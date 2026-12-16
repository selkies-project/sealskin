#!/bin/bash
# Build the Android APK from the shared client build.
set -euo pipefail
cd "$(dirname "$0")"

REPO_DIR="$(cd .. && pwd)"
VERSION="$(tr -d '[:space:]' < "${REPO_DIR}/VERSION")"
if [[ -z "$VERSION" ]]; then
    echo "Error: VERSION file is empty"
    exit 1
fi
echo "Detected Version: $VERSION"
# Android versionCode must be an increasing integer: 0.3.0 -> 300.
VERSION_CODE="${ANDROID_VERSION_CODE:-$(echo "$VERSION" | awk -F. '{printf "%d", $1*10000 + $2*100 + $3}')}"

[[ -d node_modules ]] || npm ci --ignore-scripts --no-audit --no-fund

# Stamp the package version so Capacitor and the stores agree with VERSION.
npm version --no-git-tag-version --allow-same-version "$VERSION" > /dev/null

# Capacitor refuses to add a platform until the web dir has an index.html.
mkdir -p www && [[ -f www/index.html ]] || echo "<html></html>" > www/index.html
[[ -d android ]] || node_modules/.bin/cap add android

npm run build
node_modules/.bin/cap sync android

# The barcode scanner wants the camera and Android 8 (SDK 26); the generated project declares neither.
MANIFEST=android/app/src/main/AndroidManifest.xml
grep -q 'android.permission.CAMERA' "$MANIFEST" \
    || sed -i 's|    <uses-permission android:name="android.permission.INTERNET" />|&\n    <uses-permission android:name="android.permission.CAMERA" />|' "$MANIFEST"
sed -i 's/minSdkVersion = 2[0-5]$/minSdkVersion = 26/' android/variables.gradle

# Stamp the app version into the generated gradle project.
sed -i "s/versionCode [0-9]*/versionCode ${VERSION_CODE}/; s/versionName \"[^\"]*\"/versionName \"${VERSION}\"/" android/app/build.gradle

APK_FILENAME="sealskin-v${VERSION}.apk"
AAB_FILENAME="sealskin-v${VERSION}.aab"
rm -f "$APK_FILENAME" "$AAB_FILENAME"

if [[ -n "${ANDROID_KEYSTORE_BASE64:-}" ]]; then
    echo "Building release APK signed with provided keystore"
    KEYSTORE=$(mktemp)
    echo "$ANDROID_KEYSTORE_BASE64" | base64 -d > "$KEYSTORE"
    (cd android && ./gradlew assembleRelease bundleRelease)
    SDK_ROOT="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
    BUILD_TOOLS=$(ls -d "${SDK_ROOT}"/build-tools/* | sort -V | tail -n 1)
    "${BUILD_TOOLS}/apksigner" sign \
        --ks "$KEYSTORE" \
        --ks-pass "pass:${ANDROID_KEYSTORE_PASSWORD}" \
        --ks-key-alias "${ANDROID_KEY_ALIAS}" \
        --key-pass "pass:${ANDROID_KEY_PASSWORD}" \
        --out "$APK_FILENAME" \
        android/app/build/outputs/apk/release/app-release-unsigned.apk
    jarsigner -sigalg SHA256withRSA -digestalg SHA-256 \
        -keystore "$KEYSTORE" \
        -storepass "${ANDROID_KEYSTORE_PASSWORD}" \
        -keypass "${ANDROID_KEY_PASSWORD}" \
        -signedjar "$AAB_FILENAME" \
        android/app/build/outputs/bundle/release/app-release.aab \
        "${ANDROID_KEY_ALIAS}"
    rm -f "$KEYSTORE"
else
    echo "ANDROID_KEYSTORE_BASE64 not set, building debug-signed APK"
    (cd android && ./gradlew assembleDebug)
    cp android/app/build/outputs/apk/debug/app-debug.apk "$APK_FILENAME"
fi

echo "Build Complete: $APK_FILENAME${ANDROID_KEYSTORE_BASE64:+ and $AAB_FILENAME}"
