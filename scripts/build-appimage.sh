#!/usr/bin/env bash
# Builds dist/WatchR-rust-x86_64.AppImage. libmpv is not bundled: it is dlopen'ed from the host (libmpv.so.2).
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APPDIR="$ROOT_DIR/build/AppDir"
DIST_DIR="$ROOT_DIR/dist"
OUT="$DIST_DIR/WatchR-rust-x86_64.AppImage"
TOOLS_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/watchr-appimage"
APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage"

[[ "$(uname -s)" == "Linux" ]] || { echo "Erreur : AppImage uniquement sous Linux." >&2; exit 1; }
command -v cargo >/dev/null || { echo "Erreur : cargo introuvable." >&2; exit 1; }

APPIMAGETOOL="$(command -v appimagetool || true)"
if [[ -z "$APPIMAGETOOL" ]]; then
  APPIMAGETOOL="$TOOLS_DIR/appimagetool-x86_64.AppImage"
  if [[ ! -x "$APPIMAGETOOL" ]]; then
    echo "[WatchR] Téléchargement d'appimagetool..."
    mkdir -p "$TOOLS_DIR"
    curl -fsSL -o "$APPIMAGETOOL.part" "$APPIMAGETOOL_URL"
    chmod +x "$APPIMAGETOOL.part"
    mv "$APPIMAGETOOL.part" "$APPIMAGETOOL"
  fi
fi

echo "[WatchR] Compilation release..."
cargo build --release --locked --manifest-path "$ROOT_DIR/Cargo.toml"
BIN="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/release/watchr-rust"
[[ -x "$BIN" ]] || { echo "Erreur : binaire introuvable : $BIN" >&2; exit 1; }

echo "[WatchR] Assemblage de l'AppDir..."
rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" "$APPDIR/usr/share/icons/hicolor/512x512/apps" "$DIST_DIR"
install -m 755 "$BIN" "$APPDIR/usr/bin/watchr-rust"
install -m 644 "$ROOT_DIR/packaging/watchr-rust.desktop" "$APPDIR/watchr-rust.desktop"
install -m 644 "$ROOT_DIR/packaging/watchr-rust.desktop" "$APPDIR/usr/share/applications/watchr-rust.desktop"
install -m 644 "$ROOT_DIR/assets/icon.png" "$APPDIR/watchr.png"
install -m 644 "$ROOT_DIR/assets/icon.png" "$APPDIR/usr/share/icons/hicolor/512x512/apps/watchr.png"
ln -sf watchr.png "$APPDIR/.DirIcon"

cat > "$APPDIR/AppRun" <<'APPRUN'
#!/usr/bin/env bash
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export XDG_DATA_DIRS="$HERE/usr/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
export LC_NUMERIC=C  # libmpv requires the C numeric locale
exec "$HERE/usr/bin/watchr-rust" "$@"
APPRUN
chmod 755 "$APPDIR/AppRun"

echo "[WatchR] Génération de $OUT..."
rm -f "$OUT"
# --appimage-extract-and-run avoids needing FUSE (CI containers, fresh installs).
ARCH=x86_64 "$APPIMAGETOOL" --appimage-extract-and-run --no-appstream "$APPDIR" "$OUT"
chmod +x "$OUT"
ls -lh "$OUT"
