# WatchR — résumé de l'application (brief pour préparer un audit)

> Objectif : à partir de ce résumé, rédige un **prompt d'audit complet** destiné à un agent de code qui aura accès au dépôt. Le prompt doit couvrir sécurité, correction, robustesse, performance, UX et maintenabilité, avec des livrables priorisés.

## 1. Ce qu'est WatchR
Client desktop de streaming compatible **protocole d'addons Stremio** (catalogues, métadonnées, sources, sous-titres), avec un **serveur auto-hébergé** pour la synchro multi-appareils, les amis et la **Watch Party** (lecture synchronisée). Usage : un petit groupe d'amis, un admin (le propriétaire) et des comptes invités.

## 2. Architecture (dépôt Rust unique, workspace Cargo)
- **`watchr-rust` (client desktop)** — ~24,5 k lignes Rust + ~8,2 k lignes Slint
  - UI : **Slint 1.19** (renderer femtovg/OpenGL, backend winit), aucune WebView.
  - Lecteur : **libmpv** chargé dynamiquement (`libloading`) et rendu dans un FBO OpenGL.
  - Async : tokio ; HTTP : reqwest (rustls) ; WebSocket : tokio-tungstenite.
  - Stockage local : **SQLite (rusqlite, bundled)**, fichier en 0600 ; réglages, addons, bibliothèque, progression.
  - Modules : `src/core` (client Stremio, store, parsing des sources, cache d'images, Trakt, client du serveur) ; `src/ui_bridge/controller` (catalogues, Découvrir, détail, lecture, calendrier, synchro, temps réel, Watch Party, addons partagés, auto-update) ; `src/player` (mpv) ; `ui/` (vues et composants Slint).
- **`crates/watchr-server`** — Axum 0.8 + sqlx (SQLite) + migrations
  - Auth : comptes sur **invitation** (rôles `admin` / `user`), mots de passe **Argon2id**, JWT d'accès court + refresh tokens (rotation, révocation par famille), rate limiting sur l'auth.
  - API : `/api/auth/*`, `/api/me`, amis (codes `WR-XXXXX`), recommandations, synchro (`/sync/pull` et `/sync/push` avec curseur et tombstones), invitations admin, **addons partagés** (publication admin), **AIOStreams personnel** (`POST /api/me/aiostreams`), distribution de l'AppImage (`/api/client/latest` et téléchargement).
  - WebSocket `/ws` : présence, notifications, salons de Watch Party (play/pause/seek, hôte, chat).
- **`crates/watchr-shared`** — types de l'API et du protocole WebSocket partagés client/serveur.
- **Packaging** : AppImage portable construite dans un conteneur Debian 12 (outils épinglés par SHA-256) ; service systemd utilisateur pour le serveur ; auto-mise à jour du client depuis le serveur (vérification SHA-256).

## 3. Déploiement réel
- Serveur sur un PC Linux (CachyOS), écoute sur 127.0.0.1, exposé **uniquement sur le tailnet** via `tailscale serve` (HTTPS).
- Instance **AIOStreams** (agrégateur d'addons, Docker/OrbStack) sur un Mac mini, également exposée sur le tailnet.
- Les amis accèdent via le partage Tailscale.

## 4. Fonctionnalités principales
- Accueil avec **Spotlight** (bannière défilante), rangées de catalogues réparties entre addons, « Continuer à regarder » (clic affiche → fiche, bouton ▶ → reprise).
- **Découvrir** : onglets de types dynamiques, catalogues de tous les addons (formats `extra` moderne et `extraSupported`/`extraRequired` legacy), genres, tri, pagination `skip`, erreurs isolées par addon ; recherche globale sur les catalogues `search`.
- Fiche détail, choix de sources (parsing qualité/taille/langue), lecture mpv (sous-titres, pistes, P2P/torrent, debrid).
- Bibliothèque/favoris, historique, **calendrier mensuel** des épisodes des séries suivies.
- Addons Stremio : installation par URL / `stremio://`, activation, ordre ; **section réservée à l'admin** quand un compte est connecté ; l'admin **publie** sa liste aux autres comptes (diffusée par WebSocket, appliquée automatiquement).
- **AIOStreams personnel** : à l'inscription, le serveur crée pour chaque compte une configuration AIOStreams minimale (Torrentio P2P, sans debrid) via l'API d'AIOStreams ; l'utilisateur la modifie lui-même pour ajouter son débrideur (UUID + mot de passe affichés dans Paramètres).
- Social : amis, présence, mode invisible, recommandations, **Watch Party** synchronisée.
- Trakt (synchro), sauvegarde/import JSON, deep links, auto-update.

## 5. Points sensibles connus (à creuser en priorité)
1. **Secrets dans les URLs d'addons** : les manifestes Stremio embarquent souvent des clés de debrid. La liste d'addons publiée par l'admin est stockée **en clair** sur le serveur et lisible par tous les comptes. Pistes envisagées : exclure les addons à configuration secrète, ou proxyfier les addons côté serveur.
2. **Mots de passe AIOStreams des utilisateurs** stockés en clair dans la base du serveur (fichier en 0600) pour pouvoir les afficher à leur propriétaire.
3. Instance AIOStreams **non protégée** (n'importe quel membre du tailnet peut créer des configurations).
4. Code natif / FFI : chargement dynamique de libmpv, contexte OpenGL partagé avec Slint, threads UI vs runtime tokio (`invoke_from_event_loop`).
5. Synchro : résolution de conflits (last-writer-wins par `updated_at`), horloges clientes (clamp côté serveur), tombstones, pagination du pull.
6. WebSocket : authentification, limites de connexions et de files par utilisateur, cohérence des salons de Watch Party.
7. Auto-update : intégrité de l'AppImage téléchargée (SHA-256 fourni par le même serveur), remplacement du binaire en cours d'exécution.
8. Entrées externes non fiables : manifestes et réponses d'addons tiers (JSON arbitraire), redirections de résolution de sources (en-têtes sensibles retirés en cross-origin), URLs `stremio://`.
9. Le client est un gros contrôleur (`ui_bridge/controller`, plusieurs fichiers > 1 000 lignes) : couplage, compteurs de génération pour annuler les tâches obsolètes, mutex std/tokio.

## 6. Qualité et outillage existants
- `cargo fmt`, `cargo clippy --workspace --all-targets` (aucun avertissement), **~117 tests** (unitaires client, tests d'intégration serveur avec serveurs de test et faux services).
- Conventional Commits, branche de fonctionnalité en cours : `feat/addon-catalogs`.
- Pas de CI configurée ; pas de tests d'UI automatisés (vérifications manuelles et captures).

## 7. Ce que le prompt d'audit doit demander
- Lecture du code réel (pas de suppositions), avec références `fichier:ligne`.
- Axes : **sécurité** (OWASP API, gestion des secrets, authn/authz, IDOR, rate limiting, SSRF via les URLs d'addons et l'appel AIOStreams côté serveur, injection, désérialisation), **correction** (bugs, conditions de course, gestion d'erreurs, perte de données en synchro), **robustesse** (addons lents ou malveillants, réseau coupé, serveur indisponible), **performance** (chargement d'images, grilles de posters, requêtes concurrentes, base SQLite), **UX/accessibilité** (responsive, clavier, états vides et erreurs), **maintenabilité** (découpage du contrôleur, dette, couverture de tests), **packaging/déploiement** (AppImage, systemd, Tailscale, Docker).
- Livrable : liste de constats classés par gravité (critique / important / mineur), chacun avec scénario concret de défaillance, impact, correctif proposé et test à ajouter ; puis un plan de remédiation priorisé.
- Contraintes : ne rien modifier sans validation ; pas de nouvelle dépendance sans justification ; respecter les conventions du dépôt (Rust stable, clippy propre, messages en français côté UI).
