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
EXCLUDE='^(ld-linux|libc|libm|libdl|libpthread|librt|libresolv|libutil|libanl|libnsl|libstdc\+\+|libgcc_s|libGL|libGLX|libGLdispatch|libEGL|libOpenGL|libgbm|libdrm|libvulkan|libX|libxcb|libxkbcommon|libwayland|libasound|libpulse|libjack|libpipewire|libfontconfig|libfreetype|libharfbuzz|libexpat|libz|libuuid|libdbus|libsystemd|libudev|libgpg-error|libcom_err)[.-]'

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
