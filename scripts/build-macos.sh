#!/usr/bin/env bash
set -euo pipefail

# Builds dist/WatchR.app, dist/WatchR-macos-<arch>.dmg and dist/watchr-macos-<rust_arch>.zip.
# Must be executed on macOS (Apple Silicon arm64 or Intel x86_64) with Xcode CLT and `brew install mpv`.

[[ "$(uname -s)" == "Darwin" ]] || {
    echo "Erreur : ce script doit être exécuté sur macOS." >&2
    exit 1
}

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="$ROOT_DIR/dist"

HOST_ARCH="$(uname -m)"
ARCH="${WATCHR_MACOS_ARCH:-$HOST_ARCH}"
case "$ARCH" in
    arm64|aarch64)
        MAC_ARCH="arm64"
        RUST_TARGET="aarch64-apple-darwin"
        RUST_ARCH="aarch64"
        ;;
    x86_64|amd64)
        MAC_ARCH="x86_64"
        RUST_TARGET="x86_64-apple-darwin"
        RUST_ARCH="x86_64"
        ;;
    *)
        echo "Architecture macOS non supportée : $ARCH" >&2
        exit 1
        ;;
esac

resolve_libmpv() {
    if [[ -n "${WATCHR_LIBMPV_DYLIB:-}" && -f "${WATCHR_LIBMPV_DYLIB}" ]]; then
        echo "$WATCHR_LIBMPV_DYLIB"
        return 0
    fi
    for candidate in \
        "/opt/homebrew/opt/mpv/lib/libmpv.2.dylib" \
        "/opt/homebrew/lib/libmpv.2.dylib" \
        "/usr/local/opt/mpv/lib/libmpv.2.dylib" \
        "/usr/local/lib/libmpv.2.dylib"; do
        if [[ -f "$candidate" ]]; then
            echo "$candidate"
            return 0
        fi
    done
    return 1
}

LIBMPV_SRC="$(resolve_libmpv)" || {
    echo "libmpv.2.dylib introuvable. Installez mpv : brew install mpv" >&2
    exit 1
}

echo "[WatchR] Compilation release macOS ($RUST_TARGET)..."
cargo build --release --locked --target "$RUST_TARGET" --manifest-path "$ROOT_DIR/Cargo.toml"

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}"
BIN_PATH="$TARGET_DIR/$RUST_TARGET/release/watchr-rust"
[[ -f "$BIN_PATH" ]] || {
    echo "Binaire introuvable : $BIN_PATH" >&2
    exit 1
}

APP_DIR="$DIST_DIR/WatchR.app"
CONTENTS="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS/MacOS"
FRAMEWORKS_DIR="$CONTENTS/Frameworks"
RESOURCES_DIR="$CONTENTS/Resources"

rm -rf "$APP_DIR"
mkdir -p "$MACOS_DIR" "$FRAMEWORKS_DIR" "$RESOURCES_DIR"

cp "$BIN_PATH" "$MACOS_DIR/watchr-rust"
chmod +x "$MACOS_DIR/watchr-rust"
cp "$ROOT_DIR/packaging/macos/Info.plist" "$CONTENTS/Info.plist"

if command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1 && [[ -f "$ROOT_DIR/assets/icon.png" ]]; then
    ICONSET="$DIST_DIR/WatchR.iconset"
    rm -rf "$ICONSET"
    mkdir -p "$ICONSET"
    for sz in 16 32 128 256 512; do
        sips -z "$sz" "$sz" "$ROOT_DIR/assets/icon.png" --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
        sz2=$((sz * 2))
        sips -z "$sz2" "$sz2" "$ROOT_DIR/assets/icon.png" --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
    done
    iconutil -c icns "$ICONSET" -o "$RESOURCES_DIR/WatchR.icns"
    rm -rf "$ICONSET"
fi

# Recursively bundle non-system dylibs referenced by libmpv.2.dylib and rewrite rpaths.
bundle_dylib() {
    local src="$1"
    local base
    base="$(basename "$src")"
    local dest="$FRAMEWORKS_DIR/$base"
    [[ -f "$dest" ]] && return 0

    cp -L "$src" "$dest"
    chmod 755 "$dest"
    install_name_tool -id "@executable_path/../Frameworks/$base" "$dest"

    local deps
    deps="$(otool -L "$dest" | awk 'NR>1 {print $1}' | grep -E '^/(opt/homebrew|usr/local)/' || true)"
    for dep in $deps; do
        local dep_base
        dep_base="$(basename "$dep")"
        install_name_tool -change "$dep" "@executable_path/../Frameworks/$dep_base" "$dest"
        if [[ -f "$dep" ]]; then
            bundle_dylib "$dep"
        fi
    done
}

echo "[WatchR] Empaquetage de libmpv et dépendances dylib..."
bundle_dylib "$LIBMPV_SRC"
install_name_tool -add_rpath "@executable_path/../Frameworks" "$MACOS_DIR/watchr-rust" 2>/dev/null || true

SIGN_ID="${WATCHR_CODESIGN_IDENTITY:--}"
echo "[WatchR] Signature du bundle ($SIGN_ID)..."
if [[ "$SIGN_ID" == "-" ]]; then
    # Hardened Runtime (--options runtime) with ad-hoc signing enables Library
    # Validation without a Team ID, causing macOS to reject dlopen(libmpv.2.dylib).
    for dylib in "$FRAMEWORKS_DIR"/*.dylib; do
        [[ -f "$dylib" ]] && codesign --force --sign - "$dylib"
    done
    codesign --force --sign - "$APP_DIR"
else
    codesign --force --deep --options runtime --sign "$SIGN_ID" "$APP_DIR"
fi

ZIP_OUT="$DIST_DIR/watchr-macos-${RUST_ARCH}.zip"
DMG_OUT="$DIST_DIR/WatchR-macos-${MAC_ARCH}.dmg"
rm -f "$ZIP_OUT" "$DMG_OUT"

ditto -c -k --sequesterRsrc --keepParent "$APP_DIR" "$ZIP_OUT"
shasum -a 256 "$ZIP_OUT" > "${ZIP_OUT}.sha256"

DMG_STAGE="$DIST_DIR/dmg-stage"
rm -rf "$DMG_STAGE"
mkdir -p "$DMG_STAGE"
cp -R "$APP_DIR" "$DMG_STAGE/WatchR.app"
ln -s /Applications "$DMG_STAGE/Applications"
hdiutil create -volname "WatchR" -srcfolder "$DMG_STAGE" -ov -format UDZO "$DMG_OUT" >/dev/null
rm -rf "$DMG_STAGE"

echo "[WatchR] Bundle macOS prêt :"
echo "  App : $APP_DIR"
echo "  DMG : $DMG_OUT"
echo "  Zip : $ZIP_OUT"
