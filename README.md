# WatchR Rust

Application desktop **100 % Rust native** (zéro WebView, zéro React, zéro Node.js) basée sur **Slint** (`renderer-femtovg` OpenGL) et **libmpv** intégré dans un FBO OpenGL unique.

## Prérequis système (Linux CachyOS / Arch)

```bash
sudo pacman -S --needed base-devel rust mpv pkgconf
```

## Commandes

```bash
cargo test
cargo clippy --all-targets
cargo build --release
```

## Stockage local

Compatible avec le format WatchR autonome :
- Réglages : `~/.config/watchr/settings.json`
- État (addons, bibliothèque, progression) : `~/.local/share/watchr/state.json`
- Cache images : `~/.cache/watchr-rust/images/`
