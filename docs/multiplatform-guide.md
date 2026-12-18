# Guide Multiplateforme WatchR (iOS PWA, Steam Deck, Linux ARM64 & Synthèse)

## 1. iOS / iPadOS (Web App compagnon PWA)
`watchr-server` sert directement une PWA complète sur `/app` (embarquée dans le binaire serveur, aucune dépendance Node/npm).
- Ouvrir `https://<serveur-tailnet>/app` dans Safari sur iOS/iPadOS (avec Tailscale actif).
- Toucher **Partager → Sur l'écran d'accueil** pour l'installer en mode plein écran (`safe-area-inset-*`).
- Fonctionnalités : connexion/inscription, bibliothèque & progression synchronisées, recherche sur addons partagés & AIOStreams personnel, Watch Party WebSocket, et ouverture des flux dans **Infuse** (`infuse://`), **VLC** (`vlc://`), **Outplayer** (`outplayer://`) ou lecteur natif HLS.

## 2. Steam Deck (Mode 10-foot / Gaming Mode)
- Utiliser l'AppImage `dist/WatchR-rust-x86_64.AppImage` ajoutée comme jeu non-Steam.
- Dans Steam Gaming Mode (`STEAM_GAMEPADUI=1`), WatchR active automatiquement `Theme.is-tv = true` (boutons agrandis, focus ring visible, navigation clavier/D-Pad via `FocusScope`).
- Pour tester le mode TV sur n'importe quel poste Linux : `WATCHR_TV_MODE=1 watchr-rust`.

## 3. Linux ARM64 (`aarch64`)
Sur un hôte Linux `aarch64` (Raspberry Pi 5, VM ARM64, etc.) :
```bash
WATCHR_ARCH=aarch64 \
WATCHR_APPIMAGETOOL_SHA256="<sha256-appimagetool-aarch64>" \
WATCHR_RUNTIME_SHA256="<sha256-runtime-aarch64>" \
bash scripts/build-appimage.sh
```
Déposer ensuite `watchr-linux-aarch64.AppImage` dans `WATCHR_CLIENT_RELEASES_DIR`.

## 4. État de validation par plateforme
| Cible | Compilé & testé sur cette machine Linux | À exécuter sur la machine cible |
|---|---|---|
| Linux `x86_64` & Serveur + PWA `/app` | **Oui** (`verify.sh` : `fmt`, `clippy -D warnings`, `cargo test --workspace`) | — |
| Windows `x86_64` | Socle `platform/windows.rs`, `build-windows.ps1`, `watchr.nsi` vérifiés | `.\scripts\build-windows.ps1` + test runtime sur Windows |
| macOS `arm64`/`x86_64` | Socle `platform/macos.rs`, `libmpv_ffi.rs`, `Info.plist`, `bash -n scripts/build-macos.sh` | `./scripts/build-macos.sh` + test OpenGL 4.1/`libmpv` sur Mac mini |
| Android / Android TV | Socle `src/lib.rs`, `android_media.rs`, Gradle/Kotlin Media3, `bash -n scripts/build-android.sh` | `./scripts/build-android.sh` (SDK+NDK) + sideload APK |
