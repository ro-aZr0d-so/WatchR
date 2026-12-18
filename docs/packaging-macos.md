# Packaging & Déploiement macOS (`arm64` & `x86_64`)

## Prérequis (sur Mac mini Apple Silicon ou Mac Intel)
- Xcode Command Line Tools (`xcode-select --install`)
- Rust stable (`rustup target add aarch64-apple-darwin` et/ou `x86_64-apple-darwin`)
- `libmpv` via Homebrew :
  ```bash
  brew install mpv
  ```

## Build du bundle `.app`, `.dmg` et `.zip`
```bash
chmod +x scripts/build-macos.sh
./scripts/build-macos.sh
```
Le script :
1. Compile `watchr-rust` en release (`--locked`).
2. Crée `dist/WatchR.app` avec `packaging/macos/Info.plist` (enregistrement `stremio://`, HiDPI).
3. Embarque `libmpv.2.dylib` et ses dépendances Homebrew dans `WatchR.app/Contents/Frameworks/` avec réécriture `@executable_path/../Frameworks` (`otool -L` / `install_name_tool`).
4. Signe le bundle en ad-hoc (`-`), ou avec votre certificat Apple via `WATCHR_CODESIGN_IDENTITY="Developer ID Application: ..."`.
5. Génère `dist/WatchR-macos-<arch>.dmg` et `dist/watchr-macos-<aarch64|x86_64>.zip` + `.sha256`.

## Notes OpenGL & Gatekeeper
- **OpenGL 4.1 Core** : Slint FemtoVG + `libmpv` FBO restent compatibles sur macOS (Apple Silicon via Rosetta/CGL natif). En cas de crash spécifique de pilote ou si vous souhaitez tester Metal/Skia plus tard, vérifier d'abord le rendu OpenGL sur le Mac mini.
- **Signature ad-hoc** (groupe privé sans compte Apple Developer) : au premier lancement sur un autre Mac, faire Clic droit → Ouvrir (ou `xattr -cr /Applications/WatchR.app`).
- **Auto-update** : déposer `watchr-macos-aarch64.zip` (et/ou `watchr-macos-x86_64.zip`) dans `WATCHR_CLIENT_RELEASES_DIR`. Lorsqu'il est lancé depuis `/Applications/WatchR.app`, le client interroge `GET /api/client/latest?os=macos&arch=aarch64`.
