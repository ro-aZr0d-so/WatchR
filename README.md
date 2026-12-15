# WatchR Rust

Application desktop **100 % Rust native** (zéro WebView, zéro React, zéro Node.js) basée sur **Slint** (`renderer-femtovg` OpenGL) et **libmpv** intégré dans un FBO OpenGL unique.

## Prérequis système (Linux CachyOS / Arch)

```bash
sudo pacman -S --needed base-devel rust mpv pkgconf
```

## Commandes

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

## Deep links `stremio://`

WatchR accepte les liens Stremio directement en arguments CLI au lancement (déclaré via `MimeType=x-scheme-handler/stremio;` dans `packaging/watchr-rust.desktop`) :

```bash
watchr-rust "stremio://v3-cinemeta.strem.io/manifest.json"
watchr-rust "stremio:///detail/movie/tt0133093"
watchr-rust "stremio:///detail/series/tt0944947/tt0944947%3A1%3A2"
```

## Packaging

### Linux AppImage (`x86_64`)

Le script `scripts/build-appimage.sh` épingle les versions et vérifie les empreintes SHA-256 d'`appimagetool` (`1.9.1`) et de `type2-runtime` (`20251108`) avant d'assembler `dist/WatchR-rust-x86_64.AppImage` :

```bash
./scripts/build-appimage.sh
```

> `libmpv.so.2` est chargée dynamiquement depuis le système hôte (`mpv` requis).

### Windows (`x86_64`)

Sous Windows, `watchr-rust.exe` charge `libmpv-2.dll` (à placer dans `vendor\windows\libmpv-2.dll`, à côté de l'exécutable, ou via le `PATH`). Le script `scripts/build-windows.ps1` automatise la compilation release, la vérification de présence de `libmpv-2.dll` et l'empaquetage dans `dist\WatchR-rust-windows-x86_64.zip` :

```powershell
.\scripts\build-windows.ps1
# ou avec un chemin explicite :
.\scripts\build-windows.ps1 -LibMpvDll C:\chemin\vers\libmpv-2.dll
```

Obtenez `libmpv-2.dll` depuis les builds `mpv-dev-x86_64` (`zhongfly/mpv-winbuild` sur GitHub Releases) ou via Scoop / Chocolatey (`scoop install mpv`).

## Stockage local

- **Linux** : base SQLite `~/.local/share/watchr/watchr.db`, réglages/sauvegardes `~/.config/watchr/`, cache images `~/.cache/watchr-rust/images/`
- **Windows** : `%LOCALAPPDATA%\watchr\watchr.db`, `%APPDATA%\watchr\`, cache images `%LOCALAPPDATA%\watchr-rust\images\`
