# Packaging & Déploiement Android (Mobile & Android TV)

## Architecture retenue
- **UI** : Slint 1.19 (`backend-android-activity-06` + `renderer-skia`), `Theme.is-touch` (cibles ≥ 44 px, safe areas), `Theme.is-tv` (détecté sur `UI_MODE_TYPE_TELEVISION`, navigation D-Pad / `FocusScope`).
- **Vidéo** : lecteur natif **AndroidX Media3 / ExoPlayer** (`PlayerActivity.kt`) avec support HLS et contrôles tactiles + télécommande TV, synchronisé avec `AndroidMediaBackend` (`VideoBackend`).

## Prérequis de build
1. Android SDK (API 35) + Android NDK (r26+) avec `ANDROID_SDK_ROOT` et `ANDROID_NDK_HOME` définis.
2. Cibles Rust :
   ```bash
   rustup target add aarch64-linux-android x86_64-linux-android
   cargo install cargo-ndk
   ```
3. Gradle 8.7+ (ou génération du wrapper `gradle wrapper` dans `android/`).

## Build APK
```bash
chmod +x scripts/build-android.sh
./scripts/build-android.sh
```
Pour inclure aussi les émulateurs x86_64 :
```bash
WATCHR_ANDROID_ABIS=arm64-v8a,x86_64 ./scripts/build-android.sh
```

## Signature & Sideload avec Tailscale
1. Signer l'APK avec `apksigner` (keystore privé pour le groupe d'amis).
2. Installer **Tailscale** sur le téléphone ou la box Android TV et se connecter au tailnet.
3. Installer l'APK (`adb install dist/watchr-android-aarch64.apk` ou téléchargement direct depuis `https://<serveur-tailnet>/download/android/aarch64/watchr-android-aarch64.apk`).
4. Renseigner l'URL HTTPS `https://<serveur-tailnet>` à l'écran de connexion WatchR.
