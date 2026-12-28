#!/usr/bin/env bash
# Build the smoke-test APK with the real Android toolchain:
#   javac -> d8 -> aapt2 -> (zip classes.dex) -> zipalign -> apksigner
# Finds the SDK via ANDROID_HOME, ANDROID_SDK_ROOT, or common install paths.
set -euo pipefail
cd "$(dirname "$0")"

die() {
    echo "error: $*" >&2
    exit 1
}

# --- locate the Android SDK -------------------------------------------------
SDK=""
for candidate in \
    "${ANDROID_HOME:-}" \
    "${ANDROID_SDK_ROOT:-}" \
    /opt/android-sdk \
    /usr/local/lib/android/sdk \
    "$HOME/Android/Sdk" \
    "$HOME/android-sdk"; do
    if [ -n "$candidate" ] && [ -d "$candidate" ]; then
        SDK="$candidate"
        break
    fi
done
if [ -z "$SDK" ]; then
    die "Android SDK not found. Set ANDROID_HOME or run scripts/setup-android-sdk.sh"
fi

BT_ROOT="$SDK/build-tools"
PLAT_ROOT="$SDK/platforms"
[ -d "$BT_ROOT" ] || die "no build-tools in $SDK (run scripts/setup-android-sdk.sh)"
[ -d "$PLAT_ROOT" ] || die "no platforms in $SDK (run scripts/setup-android-sdk.sh)"

BT_VERSION="$(ls "$BT_ROOT" | sort -V | tail -1)"
BT="$BT_ROOT/$BT_VERSION"
PLAT_VERSION="$(ls "$PLAT_ROOT" | grep -E '^android-[0-9]+$' | sort -V | tail -1 || true)"
[ -n "$PLAT_VERSION" ] || die "no android-N platform in $PLAT_ROOT"
AJ="$PLAT_ROOT/$PLAT_VERSION/android.jar"
[ -f "$AJ" ] || die "missing $AJ"

for tool in d8 aapt2 zipalign apksigner; do
    [ -x "$BT/$tool" ] || die "missing $tool in $BT"
done
command -v javac >/dev/null 2>&1 || die "javac not found (install a JDK 17+)"
command -v keytool >/dev/null 2>&1 || die "keytool not found (install a JDK 17+)"
command -v python3 >/dev/null 2>&1 || die "python3 not found (used to add classes.dex to the APK)"
# Build-tools native binaries (aapt2, zipalign) ship as x86-64 executables.
# On other hosts (e.g. arm64 Linux) run them through qemu-user when available.
EMU=()
if [ "$(uname -m)" != "x86_64" ]; then
    MACHINE="$(od -An -tx1 -j18 -N2 "$BT/aapt2" 2>/dev/null | tr -d ' \n')"
    if [ "$MACHINE" = "3e00" ]; then
        if command -v qemu-x86_64-static >/dev/null 2>&1 && [ -d /usr/x86_64-linux-gnu/lib ]; then
            EMU=(qemu-x86_64-static -L /usr/x86_64-linux-gnu)
            echo "note: host $(uname -m); running x86-64 build-tools through qemu-user"
        else
            die "build-tools are x86-64 binaries and this host is $(uname -m). Install qemu-user-static and libc6-amd64-cross (Debian/Ubuntu), or build on an x86-64 host."
        fi
    fi
fi
run_bt() {
    if [ ${#EMU[@]} -gt 0 ]; then
        "${EMU[@]}" "$@"
    else
        "$@"
    fi
}

echo "SDK: $SDK (build-tools $BT_VERSION, platform $PLAT_VERSION)"

# --- debug signing key ------------------------------------------------------
KEYSTORE="${LITEBOX_DEBUG_KEYSTORE:-$HOME/.android/debug.keystore}"
if [ ! -f "$KEYSTORE" ]; then
    echo "[0/5] generating debug keystore at $KEYSTORE"
    mkdir -p "$(dirname "$KEYSTORE")"
    keytool -genkeypair -v \
        -keystore "$KEYSTORE" \
        -storepass android -alias androiddebugkey -keypass android \
        -keyalg RSA -keysize 2048 -validity 10000 \
        -dname "CN=Android Debug,O=Android,C=US" >/dev/null 2>&1
fi

rm -rf build
mkdir -p build/classes build/dex

echo "[1/5] javac"
javac --release 11 -cp "$AJ" -d build/classes java/com/litebox/smoke/*.java

echo "[2/5] d8"
"$BT/d8" --release --lib "$AJ" --min-api 24 --output build/dex \
    $(find build/classes -name '*.class')

echo "[3/5] aapt2 link"
run_bt "$BT/aapt2" link -I "$AJ" --manifest AndroidManifest.xml \
    -o build/smoke-unsigned.apk --auto-add-overlay \
    --min-sdk-version 24 --target-sdk-version 35

echo "[4/5] package dex"
python3 - "$PWD/build/smoke-unsigned.apk" "$PWD/build/dex/classes.dex" <<'PY'
import sys, zipfile
apk, dex = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(apk, "a", compression=zipfile.ZIP_DEFLATED) as z:
    z.write(dex, "classes.dex")
PY

echo "[5/5] align + sign"
run_bt "$BT/zipalign" -f 4 build/smoke-unsigned.apk build/smoke-aligned.apk
"$BT/apksigner" sign \
    --ks "$KEYSTORE" \
    --ks-pass pass:android \
    --ks-key-alias androiddebugkey \
    --out build/smoke.apk \
    build/smoke-aligned.apk
"$BT/apksigner" verify build/smoke.apk
echo "built: $(pwd)/build/smoke.apk"
