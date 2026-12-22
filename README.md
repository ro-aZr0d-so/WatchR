# WatchR

Lecteur multimédia **100 % Rust natif** (zéro WebView, zéro React, zéro Node.js) basé sur **Slint** et **libmpv** (desktop) / **Android Media3 ExoPlayer** (mobile & TV).

WatchR fonctionne en **mode 100 % local** : aucun compte ni serveur tiers requis. Toutes tes données (bibliothèque, progression, réglages et addons) restent uniquement sur ton appareil (base SQLite locale protégée `0600` sous Linux/macOS).

> **Avertissement** : WatchR est un lecteur multimédia qui n'héberge ni ne fournit aucun contenu. Chaque utilisateur est seul responsable des addons et des services qu'il configure.

## Points forts

- **Lecture fluide hors ligne partielle / mobilité** : préchargement généreux (jusqu'à 10 min / 1 Go sur desktop `libmpv`, 2–5 min sur Android ExoPlayer), barre de tampon visuelle et reconnexion automatique en sortie de zone blanche.
- **Multiplateforme** : Linux (`x86_64` AppImage portable Debian 12 / `aarch64`), Windows (`x86_64`), macOS (`arm64`), Android & Android TV (mode 10-foot / télécommande & Steam Deck).
- **Confidentialité** : aucune télémétrie, clés privées des URLs d'addons automatiquement masquées à l'écran, aucune donnée envoyée à un serveur tiers.

## Téléchargement & Installation

Télécharge la dernière version depuis **[GitHub Releases](https://github.com/ro-aZr0d-so/WatchR/releases/latest)** :

- **Linux (`x86_64`)** : télécharge `WatchR-rust-x86_64.AppImage`, puis :
  ```bash
  chmod +x WatchR-rust-x86_64.AppImage
  ./WatchR-rust-x86_64.AppImage
  ```
- **Windows (`x86_64`)** : extrais `watchr-windows-x86_64.zip` et lance `watchr-rust.exe`. Si SmartScreen s'affiche (binaire non signé commercialement), clique sur *Informations complémentaires → Exécuter quand même*.
- **macOS (`arm64` Apple Silicon)** : ouvre `WatchR-macos-*.dmg` (ou extrais `watchr-macos-aarch64.zip`), copie `WatchR.app` dans `/Applications`, puis si Gatekeeper bloque le premier lancement :
  ```bash
  xattr -dr com.apple.quarantine /Applications/WatchR.app
  ```
- **Android / Android TV (`arm64-v8a`)** : installe `watchr-android-aarch64.apk` (autorise l'installation depuis ton navigateur ou gestionnaire de fichiers).

### Vérifier l'intégrité des téléchargements

Chaque release inclut un fichier `SHA256SUMS.txt` (et des fichiers `.sha256` / `.sig` Ed25519 si la signature est activée) permettant de vérifier les binaires avant lancement.

## Configurer et installer un addon AIOStreams

1. Ouvre une instance **AIOStreams** dans ton navigateur (ta propre instance ou une instance compatible accessible publiquement).
2. Configure tes addons compatibles Stremio, ajoute éventuellement ta propre clé de service tiers (si tu en utilises un), puis règle tes préférences de langue (`FR`, `MULTI`, `VOSTFR`) et de qualité (`4K`, `1080p`).
3. Clique sur **Sauvegarder / Générer** et copie l'URL du `manifest.json` (ou le lien `stremio://…`).
4. Dans WatchR → onglet **Addons**, colle cette URL et clique sur **Installer**.
   - WatchR masque automatiquement les clés privées à l'écran et stocke la configuration uniquement en local sur ton appareil.

---

## Développement & Compilation

### Prérequis système (Linux CachyOS / Arch)

```bash
sudo pacman -S --needed base-devel rust mpv pkgconf
```

### Commandes

```bash
bash scripts/verify.sh
cargo build --release
```

### Deep links `stremio://`

WatchR accepte les liens Stremio directement en arguments CLI au lancement (déclaré via `MimeType=x-scheme-handler/stremio;` dans `packaging/watchr-rust.desktop`) :

```bash
watchr-rust "stremio://v3-cinemeta.strem.io/manifest.json"
watchr-rust "stremio:///detail/movie/tt0133093"
watchr-rust "stremio:///detail/series/tt0944947/tt0944947%3A1%3A2"
```

### Packaging

- **Linux AppImage (`x86_64`)** : `WATCHR_STANDALONE=1 ./scripts/build-appimage.sh` (compilation portable Debian 12 via Docker, outils épinglés SHA-256).
- **Windows (`x86_64`)** : `.\scripts\build-windows.ps1` (voir [docs/packaging-windows.md](docs/packaging-windows.md)).
- **macOS (`arm64` / `x86_64`)** : `./scripts/build-macos.sh` (voir [docs/packaging-macos.md](docs/packaging-macos.md)).
- **Android / Android TV** : `./scripts/build-android.sh` (voir [docs/packaging-android.md](docs/packaging-android.md)).
- **Guide multiplateforme & mode Steam Deck** : [docs/multiplatform-guide.md](docs/multiplatform-guide.md).

### Stockage local

- **Linux** : base SQLite `~/.local/share/watchr/watchr.db` (`0600`), réglages `~/.config/watchr/`, cache images `~/.cache/watchr-rust/images/`
- **Windows** : `%LOCALAPPDATA%\watchr\watchr.db`, `%APPDATA%\watchr\`, cache images `%LOCALAPPDATA%\watchr-rust\images\`
- **macOS** : `~/Library/Application Support/watchr/`
