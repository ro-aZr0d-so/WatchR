#!/usr/bin/env bash
# Builds dist/WatchR-rust-x86_64.AppImage.
# Portable by default: compiled in a Debian 12 container (glibc 2.36) with libmpv bundled,
# so it runs on most distros from 2023 on. WATCHR_PORTABLE=0 builds on the host instead
# (needs the host's libmpv.so.2 and glibc at runtime).
# WATCHR_PUBLISH_TO=<path> also copies the result where watchr-server serves it.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APPDIR="$ROOT_DIR/build/AppDir"
DIST_DIR="$ROOT_DIR/dist"
ARCH="${WATCHR_ARCH:-x86_64}"
case "$ARCH" in
  x86_64|aarch64) ;;
  *) echo "Erreur : architecture AppImage non supportée : $ARCH (attendu x86_64 ou aarch64)." >&2; exit 1 ;;
esac

OUT="$DIST_DIR/WatchR-rust-${ARCH}.AppImage"
TOOLS_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/watchr-appimage"

APPIMAGETOOL_VERSION="1.9.1"
RUNTIME_VERSION="20251108"
if [[ "$ARCH" == "x86_64" ]]; then
  APPIMAGETOOL_SHA256="ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0"
  RUNTIME_SHA256="2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"
  APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/${APPIMAGETOOL_VERSION}/appimagetool-x86_64.AppImage"
  RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/${RUNTIME_VERSION}/runtime-x86_64"
else
  APPIMAGETOOL_SHA256="${WATCHR_APPIMAGETOOL_SHA256:-}"
  RUNTIME_SHA256="${WATCHR_RUNTIME_SHA256:-}"
  [[ -n "$APPIMAGETOOL_SHA256" && -n "$RUNTIME_SHA256" ]] || {
    echo "Erreur : pour ARCH=aarch64, définissez WATCHR_APPIMAGETOOL_SHA256 et WATCHR_RUNTIME_SHA256." >&2
    exit 1
  }
  APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/${APPIMAGETOOL_VERSION}/appimagetool-aarch64.AppImage"
  RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/${RUNTIME_VERSION}/runtime-aarch64"
fi

[[ "$(uname -s)" == "Linux" ]] || { echo "Erreur : AppImage uniquement sous Linux." >&2; exit 1; }
PORTABLE="${WATCHR_PORTABLE:-1}"
if [[ "$PORTABLE" == "1" ]]; then
  command -v docker >/dev/null || { echo "Erreur : docker introuvable (ou WATCHR_PORTABLE=0)." >&2; exit 1; }
else
  command -v cargo >/dev/null || { echo "Erreur : cargo introuvable." >&2; exit 1; }
fi
command -v sha256sum >/dev/null || { echo "Erreur : sha256sum introuvable." >&2; exit 1; }

verify_sha256() {
  local file="$1"
  local expected="$2"
  local actual
  actual="$(sha256sum "$file" | awk '{print $1}')"
  if [[ "$actual" != "$expected" ]]; then
    echo "Erreur : somme SHA-256 invalide pour $file (attendu $expected, obtenu $actual)." >&2
    return 1
  fi
}

fetch_verified() {
  local url="$1"
  local dest="$2"
  local expected_sha="$3"
  local executable="${4:-0}"

  if [[ -f "$dest" ]]; then
    if verify_sha256 "$dest" "$expected_sha"; then
      if [[ "$executable" == "1" ]]; then
        chmod +x "$dest"
      fi
      return 0
    fi
    echo "[WatchR] Cache corrompu pour $(basename "$dest"), re-téléchargement..." >&2
    rm -f "$dest"
  fi

  command -v curl >/dev/null || { echo "Erreur : curl introuvable pour télécharger $url." >&2; exit 1; }
  echo "[WatchR] Téléchargement de $(basename "$dest")..."
  mkdir -p "$(dirname "$dest")"
  curl -fsSL -o "${dest}.part" "$url"
  if ! verify_sha256 "${dest}.part" "$expected_sha"; then
    rm -f "${dest}.part"
    exit 1
  fi
  if [[ "$executable" == "1" ]]; then
    chmod +x "${dest}.part"
  fi
  mv "${dest}.part" "$dest"
}

APPIMAGETOOL="$TOOLS_DIR/appimagetool-${APPIMAGETOOL_VERSION}-${ARCH}.AppImage"
fetch_verified "$APPIMAGETOOL_URL" "$APPIMAGETOOL" "$APPIMAGETOOL_SHA256" 1

RUNTIME_FILE="$TOOLS_DIR/runtime-${RUNTIME_VERSION}-${ARCH}"
fetch_verified "$RUNTIME_URL" "$RUNTIME_FILE" "$RUNTIME_SHA256" 0

PORTABLE_OUT="$ROOT_DIR/build/portable"
if [[ "$PORTABLE" == "1" ]]; then
  echo "[WatchR] Compilation portable (Debian 12)..."
  rm -rf "$PORTABLE_OUT"
  mkdir -p "$PORTABLE_OUT" "$TOOLS_DIR/cargo"
  docker run --rm \
    -v "$ROOT_DIR:/work" -w /work \
    -v "$TOOLS_DIR/cargo:/cargo" -e CARGO_HOME=/cargo \
    -e OUT_DIR=/work/build/portable -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)" \
    -e WATCHR_STANDALONE="${WATCHR_STANDALONE:-}" \
    -e WATCHR_UPDATE_PUBKEY="${WATCHR_UPDATE_PUBKEY:-}" \
    rust:1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc bash /work/scripts/appimage-container-build.sh
  BIN="$PORTABLE_OUT/watchr-rust"
else
  echo "[WatchR] Compilation release..."
  cargo build --release --locked --manifest-path "$ROOT_DIR/Cargo.toml"
  BIN="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/release/watchr-rust"
fi
[[ -x "$BIN" ]] || { echo "Erreur : binaire introuvable : $BIN" >&2; exit 1; }

echo "[WatchR] Assemblage de l'AppDir..."
rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" "$APPDIR/usr/share/icons/hicolor/512x512/apps" "$DIST_DIR"
install -m 755 "$BIN" "$APPDIR/usr/bin/watchr-rust"
if [[ "$PORTABLE" == "1" ]]; then
  mkdir -p "$APPDIR/usr/lib"
  cp -a "$PORTABLE_OUT/lib/." "$APPDIR/usr/lib/"
fi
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
ARCH="$ARCH" "$APPIMAGETOOL" --appimage-extract-and-run --no-appstream --runtime-file "$RUNTIME_FILE" "$APPDIR" "$OUT"
chmod +x "$OUT"
(cd "$DIST_DIR" && sha256sum "$(basename "$OUT")" > "$(basename "$OUT").sha256")
ls -lh "$OUT"

# Optional: publish to a watchr-server (WATCHR_CLIENT_APPIMAGE) so clients update themselves.
if [[ -n "${WATCHR_PUBLISH_TO:-}" ]]; then
  install -m 644 "$OUT" "${WATCHR_PUBLISH_TO}.tmp"
  mv -f "${WATCHR_PUBLISH_TO}.tmp" "$WATCHR_PUBLISH_TO"
  echo "[WatchR] Publié pour les mises à jour : $WATCHR_PUBLISH_TO"
fi
