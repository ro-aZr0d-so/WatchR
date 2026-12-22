#!/usr/bin/env bash
set -euo pipefail

# Builds the Rust Android shared library (`libwatchr_rust.so`) via cargo-ndk
# and packages an APK via Gradle (supports Android mobile & Android TV).

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ANDROID_DIR="$ROOT_DIR/android"
DIST_DIR="$ROOT_DIR/dist"
JNILIBS="$ANDROID_DIR/app/src/main/jniLibs"

command -v cargo >/dev/null 2>&1 || { echo "Erreur : cargo introuvable." >&2; exit 1; }
command -v cargo-ndk >/dev/null 2>&1 || {
    echo "Erreur : cargo-ndk introuvable (cargo install cargo-ndk)." >&2
    exit 1
}
[[ -n "${ANDROID_NDK_HOME:-}${ANDROID_NDK_ROOT:-}" ]] || {
    echo "Erreur : ANDROID_NDK_HOME (ou ANDROID_NDK_ROOT) doit être défini." >&2
    exit 1
}

ABIS="${WATCHR_ANDROID_ABIS:-arm64-v8a}"
IFS=',' read -r -a ABI_LIST <<< "$ABIS"

NDK_ARGS=()
for abi in "${ABI_LIST[@]}"; do
    NDK_ARGS+=(-t "$abi")
done

echo "[WatchR] Compilation Rust Android ($ABIS)..."
mkdir -p "$JNILIBS"
cargo ndk "${NDK_ARGS[@]}" --platform 26 -o "$JNILIBS" build --release --locked --lib

echo "[WatchR] Packaging APK Gradle..."
if [[ -x "$ANDROID_DIR/gradlew" ]]; then
    GRADLE="$ANDROID_DIR/gradlew"
elif command -v gradle >/dev/null 2>&1; then
    GRADLE="gradle"
else
    echo "Erreur : gradlew ou gradle introuvable dans $ANDROID_DIR." >&2
    exit 1
fi

(cd "$ANDROID_DIR" && "$GRADLE" assembleRelease)

APK_SRC="$ANDROID_DIR/app/build/outputs/apk/release/app-release-unsigned.apk"
if [[ -f "$ANDROID_DIR/app/build/outputs/apk/release/app-release.apk" ]]; then
    APK_SRC="$ANDROID_DIR/app/build/outputs/apk/release/app-release.apk"
fi
if [[ -f "$APK_SRC" ]]; then
    mkdir -p "$DIST_DIR"
    cp "$APK_SRC" "$DIST_DIR/watchr-android-aarch64.apk"
    sha256sum "$DIST_DIR/watchr-android-aarch64.apk" > "$DIST_DIR/watchr-android-aarch64.apk.sha256"
    echo "[WatchR] APK prêt : $DIST_DIR/watchr-android-aarch64.apk"
fi
