# Packaging & Déploiement Windows (`x86_64`)

## Prérequis (sur Windows 10/11)
- Rust stable (`rustup-init.exe`, toolchain `x86_64-pc-windows-msvc`) + Visual Studio Build Tools (C++).
- `libmpv-2.dll` (depuis `zhongfly/mpv-winbuild` `mpv-dev-x86_64` ou `winget install --id=Shinchiro.mpv`), placé dans `vendor\windows\libmpv-2.dll` ou passé via `-LibMpvDll`.
- Optionnel (pour l'installateur `.exe`) : `winget install --id=NSIS.NSIS`.

## Build du package portable (`.zip`)
```powershell
.\scripts\build-windows.ps1
```
Options utiles :
- Vérification d'empreinte de `libmpv-2.dll` :
  ```powershell
  .\scripts\build-windows.ps1 -ExpectedLibMpvSha256 "<sha256>"
  ```
- Génération conjointe de l'installateur NSIS (`dist\WatchR-Setup-x86_64.exe`, sans privilèges admin, enregistrement `stremio://`) :
  ```powershell
  .\scripts\build-windows.ps1 -BuildInstaller
  ```

## Publication pour l'auto-update (`watchr-server`)
Copier `dist\watchr-windows-x86_64.zip` (et son `.sig` Ed25519 optionnel) dans `WATCHR_CLIENT_RELEASES_DIR` sur le serveur Linux.
Les clients Windows interrogent `GET /api/client/latest?os=windows&arch=x86_64`, vérifient SHA-256 (+ signature Ed25519 si configurée), renomment `watchr-rust.exe` en `watchr-rust.exe.old` et redémarrent proprement.
