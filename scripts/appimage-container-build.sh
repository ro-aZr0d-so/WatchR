#!/usr/bin/env bash
# Runs inside a Debian 12 container (see build-appimage.sh): builds watchr-rust against
# glibc 2.36 and copies libmpv with the libraries it needs into $OUT_DIR/lib.
set -euo pipefail

OUT_DIR="${OUT_DIR:?}"
export DEBIAN_FRONTEND=noninteractive

apt-get update -qq
apt-get install -y -qq --no-install-recommends \
  pkg-config libfontconfig1-dev libxkbcommon-dev libmpv2 patchelf ca-certificates >/dev/null

cargo build --release --locked --target-dir /work/target-portable
mkdir -p "$OUT_DIR/lib"
install -m 755 /work/target-portable/release/watchr-rust "$OUT_DIR/watchr-rust"

# Left to the host, like the AppImage excludelist: libc, C++ runtime, graphics
# drivers, display server, audio server and font stack must match the host.
HOST_EXACT='ld-linux|libc|libm|libdl|libpthread|librt|libresolv|libutil|libanl|libnsl|libstdc\+\+|libgcc_s|libz|libuuid|libexpat|libdbus|libsystemd|libudev|libgpg-error|libcom_err|libfontconfig|libfreetype|libharfbuzz|libasound|libjack|libpipewire'
# Families: every library of the name (libX11, libXext, libxcb-shm, libpulsecommon-16.1, libva-drm...).
HOST_FAMILY='libGL|libEGL|libOpenGL|libgbm|libdrm|libvulkan|libX|libxcb|libxkbcommon|libwayland|libpulse|libva|libvdpau|libdecor'
EXCLUDE="^(($HOST_EXACT)[.-]|($HOST_FAMILY)[^/]*\\.so)"
for name in libX11.so.6 libxcb-shm.so.0 libpulsecommon-16.1.so libva-drm.so.2 libvdpau.so.1 libdecor-0.so.0 libm.so.6; do
  [[ "$name" =~ $EXCLUDE ]] || { echo "Erreur : $name serait embarquée (EXCLUDE)" >&2; exit 1; }
done
for name in libmpg123.so.0 libmount.so.1 libavcodec.so.59 libvorbis.so.0 libzstd.so.1; do
  [[ "$name" =~ $EXCLUDE ]] && { echo "Erreur : $name serait exclue (EXCLUDE)" >&2; exit 1; }
done

MPV="$(dpkg -L libmpv2 | grep -E '/libmpv\.so\.2$' | head -1)"
cp -L "$MPV" "$OUT_DIR/lib/libmpv.so.2"
ldd "$MPV" | awk '/=> \//{print $1" "$3}' | while read -r name path; do
  [[ "$name" =~ $EXCLUDE ]] && continue
  cp -L "$path" "$OUT_DIR/lib/$name"
done
# Bundled libraries resolve each other first, without LD_LIBRARY_PATH leaking to child processes.
for lib in "$OUT_DIR"/lib/*.so*; do
  patchelf --set-rpath '$ORIGIN' "$lib"
done
echo "[WatchR] $(ls "$OUT_DIR/lib" | wc -l) bibliothèques embarquées."
chown -R "${HOST_UID:?}:${HOST_GID:?}" "$OUT_DIR" /work/target-portable "$CARGO_HOME"
