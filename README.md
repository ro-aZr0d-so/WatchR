<p align="center">
  <img src="assets/icon.png" alt="Logo WatchR" width="128" />
</p>

<h1 align="center">WatchR</h1>

<p align="center">
  Lecteur multimédia <strong>100 % Rust natif</strong> (zéro WebView, zéro React, zéro Node.js) basé sur <strong>Slint</strong> et <strong>libmpv</strong> (desktop) / <strong>Android Media3 ExoPlayer</strong> (mobile &amp; TV).
</p>

WatchR fonctionne en **mode 100 % local** : aucun compte ni serveur tiers requis. Toutes tes données (bibliothèque, progression, réglages et addons) restent uniquement sur ton appareil (base SQLite locale protégée `0600` sous Linux/macOS).

> **Avertissement** : WatchR est un lecteur multimédia qui n'héberge ni ne fournit aucun contenu. Chaque utilisateur est seul responsable des addons et des services qu'il configure.

## Points forts

- **Lecture fluide & mobilité** : profils de préchargement configurables (jusqu'à 10 min / 1 Go sur desktop `libmpv`, 2–5 min sur Android ExoPlayer), barre de tampon visuelle et reconnexion automatique en sortie de zone blanche.
- **Téléchargement hors ligne** : enregistre des films et épisodes localement pour les lire sans connexion.
- **Watch Party P2P sans serveur** : regarde un titre synchronisé avec tes amis via un simple code `WRP2P-…` (réseau local ou Tailscale).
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

> WatchR vérifie automatiquement les nouvelles versions publiées sur GitHub Releases et propose la mise à jour intégrée.

### Vérifier l'intégrité des téléchargements

Chaque release inclut un fichier `SHA256SUMS.txt` (et des fichiers `.sha256` / `.sig` Ed25519 si la signature est activée) permettant de vérifier les binaires avant lancement.

## Guide d'utilisation

### 1. Premier lancement & Addons (AIOStreams / Stremio)

1. Ouvre une instance **AIOStreams** dans ton navigateur (ta propre instance ou une instance compatible accessible publiquement).
2. Configure tes addons compatibles Stremio, ajoute éventuellement ta propre clé de service tiers, puis règle tes préférences de langue (`FR`, `MULTI`, `VOSTFR`) et de qualité (`4K`, `1080p`).
3. Clique sur **Sauvegarder / Générer** et copie l'URL du `manifest.json` (ou le lien `stremio://…`).
4. Colle cette URL dans la carte d'onboarding sur l'**Accueil** ou dans l'onglet **Addons**, puis clique sur **Installer**.
   - WatchR masque automatiquement les clés privées à l'écran et stocke la configuration uniquement en local.

Depuis **Addons → Officiels & Communauté**, tu peux aussi installer en un clic **Cinemeta**, **OpenSubtitles v3** et **WatchHub**. Dans **Addons → Installés**, utilise `↑` / `↓` pour réordonner la priorité des sources, l'interrupteur pour activer/désactiver un addon ou l'icône de rafraîchissement pour recharger son manifeste.

### 2. Navigation & Bibliothèque

- **Accueil** : carrousel *Spotlight* (désactivable dans *Paramètres → Interface*), *Continuer la lecture* et rails de catalogues.
- **Découvrir** : exploration des catalogues par type et filtres.
- **Bibliothèque** : retrouve *Continuer la lecture*, tes *Favoris*, ton *Historique* (avec statistiques de visionnage) et tes **listes personnalisées** (crée une liste depuis la Bibliothèque, puis ajoute ou retire des titres depuis leur fiche détail).
- **Calendrier** : prochaines sorties des séries suivies.

### 3. Lecture vidéo, sous-titres & préchargement

- **Sources & pistes** : change de source, de piste audio ou de sous-titres sans quitter la lecture. Le bouton **mpv** ouvre le flux dans `mpv` externe.
- **Sous-titres** : ajuste langue, taille (`50 %` à `250 %`), couleur, position verticale (`80 %` à `100 %`) dans *Paramètres → Lecteur*, règle le décalage en direct (`Z` / `X`) ou charge un fichier local (`.srt`, `.ass`, `.vtt`).
- **Profils de préchargement** (*Paramètres → Lecteur*) :
  - **Éco** : 256 Mo / 3 min
  - **Normal** : 512 Mo / 6 min
  - **Voyage** : 1 Go / 10 min (idéal train/avion, reconnexion automatique)
- **Confort** : passage d'intro ou de récap (`I`, via IntroDB) et enchaînement automatique vers l'épisode suivant (`N`).

### 4. Téléchargement hors ligne

- Depuis la fiche d'un film ou d'un épisode, clique sur **`⬇`** à droite d'une source pour la télécharger localement.
- Une fois terminé, le bandeau *Disponible hors-ligne sur cet appareil* propose **Lire** (sans connexion Internet) ou **Suppr.**.

### 5. Watch Party (regarder à plusieurs)

- **Mode P2P sans serveur** (réseau local ou Tailscale) :
  1. L'hôte lance un titre, ouvre le panneau **Watch Party** dans le lecteur, clique sur **Créer séance P2P**, puis sur **Copier** pour partager le code `WRP2P-…`.
  2. Les invités collent ce code dans **Amis & Watch Party → Rejoindre**.
  3. Lecture, pause et avance restent synchronisées, avec chat, réactions rapides et option *Tout le monde contrôle la lecture*.
- **Serveur WatchR (optionnel)** : permet d'ajouter des amis, voir leur présence, synchroniser plusieurs appareils et recevoir des recommandations.

### 6. Raccourcis clavier

#### Lecteur

| Touche | Action |
|---|---|
| `Espace` | Lecture / pause |
| `←` / `→` | Reculer / avancer de 10 s |
| `↑` / `↓` | Volume +5 % / −5 % |
| `M` | Couper / rétablir le son |
| `F` / `F11` / Double-clic | Plein écran |
| `A` | Changer de piste audio |
| `S` | Changer de sous-titres |
| `Z` / `X` | Décalage sous-titres (−0,1 s / +0,1 s) |
| `N` | Épisode suivant |
| `I` | Passer l'intro ou le récap |
| `Échap` | Fermer le panneau ou quitter le lecteur |

#### Application

| Touche | Action |
|---|---|
| `Ctrl +` / `Ctrl −` / `Ctrl 0` | Zoom de l'interface (75 % à 200 %) |
| `Ctrl + B` | Réduire / ouvrir le menu latéral |
| `F11` | Plein écran |
| `Échap` | Quitter une fiche détail |

### 7. Sauvegarde, intégrations & mode TV / Steam Deck

- **Sauvegarde JSON** (*Paramètres → Lecture et application*) : exporte ou importe tes addons, ta bibliothèque, ta progression et tes réglages.
- **Trakt** (*Paramètres → Trakt*) : connecte ton compte via *Client ID* et *Client Secret* pour le scrobbling.
- **Bureau** (*Paramètres → Lecture et application*) : notifications système, statut **Discord** (*Rich Presence*), décodage matériel (`Auto`, `VA-API`, désactivé) et tone-mapping HDR.
- **Steam Deck / Mode TV** : activé automatiquement dans Steam Gaming Mode (`STEAM_GAMEPADUI=1`), ou manuellement avec `WATCHR_TV_MODE=1 watchr-rust`.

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
