#!/usr/bin/env bash
# Install just enough Android SDK to build the smoke-test APK:
#   cmdline-tools + platforms;android-35 + build-tools;35.0.0
# Idempotent. Defaults to $ANDROID_HOME or $HOME/android-sdk.
# Requires: curl (or wget), unzip, a JDK (java/keytool on PATH), network access.
set -euo pipefail

SDK_DIR="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/android-sdk}}"
PLATFORM="${LITEBOX_ANDROID_PLATFORM:-platforms;android-35}"
BUILD_TOOLS="${LITEBOX_ANDROID_BUILD_TOOLS:-build-tools;35.0.0}"
CMDLINE_URL="${LITEBOX_CMDLINE_TOOLS_URL:-https://dl.google.com/android/repository/commandlinetools-linux-11076708_latest.zip}"

die() {
    echo "error: $*" >&2
    exit 1
}

command -v java >/dev/null 2>&1 || die "java not found; install a JDK 17+ first"
if command -v curl >/dev/null 2>&1; then
    fetch() { curl -fsSL -o "$2" "$1"; }
elif command -v wget >/dev/null 2>&1; then
    fetch() { wget -q -O "$2" "$1"; }
else
    die "curl or wget is required"
fi

SDKMANAGER="$SDK_DIR/cmdline-tools/latest/bin/sdkmanager"
if [ ! -x "$SDKMANAGER" ]; then
    echo "installing Android command-line tools into $SDK_DIR"
    mkdir -p "$SDK_DIR/cmdline-tools"
    TMP="$(mktemp -d)"
    trap 'rm -rf "$TMP"' EXIT
    fetch "$CMDLINE_URL" "$TMP/cmdtools.zip"
    unzip -q "$TMP/cmdtools.zip" -d "$TMP"
    rm -rf "$SDK_DIR/cmdline-tools/latest"
    mv "$TMP/cmdline-tools" "$SDK_DIR/cmdline-tools/latest"
fi

echo "accepting SDK licenses"
yes | "$SDKMANAGER" --sdk_root="$SDK_DIR" --licenses >/dev/null 2>&1 || true

echo "installing $PLATFORM and $BUILD_TOOLS into $SDK_DIR"
"$SDKMANAGER" --sdk_root="$SDK_DIR" "$PLATFORM" "$BUILD_TOOLS"

echo
echo "Android SDK ready: $SDK_DIR"
echo "Now run: ANDROID_HOME=\"$SDK_DIR\" examples/smoke/build.sh"
