//! Addon list the server admin publishes to every user. The admin edits
//! addons and chooses when to send them; other accounts install the latest
//! published list automatically and cannot edit addons themselves.

use super::{open_in_browser, AppController};
use crate::core::store::{
    analyze_addon_mask, normalize_and_validate_manifest, normalize_stremio_manifest_url,
    scrub_secrets_from_text, LocalInstalledAddon,
};
use crate::SettingsExtras;
use sha2::{Digest, Sha256};
use slint::ComponentHandle;
use std::collections::HashSet;
use std::sync::{Arc, PoisonError};
use watchr_shared::addon_url::validate_shared_addon_url;
use watchr_shared::{AioStreamsAccount, SharedAddons};

/// `https://host/stremio/configure` for an AIOStreams manifest URL.
fn configure_url(manifest: &str) -> Option<String> {
    manifest
        .split_once("/stremio/")
        .map(|(base, _)| format!("{base}/stremio/configure"))
}

/// Addons sent to every user, and how many were held back because their URL
/// carries a private configuration (debrid key, token): those stay on the admin's device.
fn split_publishable(
    addons: Vec<LocalInstalledAddon>,
    personal: &str,
) -> (Vec<LocalInstalledAddon>, usize) {
    let (private, public): (Vec<_>, Vec<_>) = addons
        .into_iter()
        .filter(|a| personal.is_empty() || a.manifest_url != personal)
        .partition(|a| {
            let name = a
                .manifest
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("");
            analyze_addon_mask(&a.manifest_url, name).0
        });
    (public, private.len())
}

fn sanitize_shared_addons(raw: Vec<LocalInstalledAddon>) -> Vec<LocalInstalledAddon> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for mut addon in raw {
        if addon.id.trim().is_empty() || !seen.insert(addon.id.clone()) {
            continue;
        }
        let Ok((manifest_url, base_url)) = normalize_stremio_manifest_url(&addon.manifest_url)
        else {
            continue;
        };
        if validate_shared_addon_url(&manifest_url).is_err()
            || validate_shared_addon_url(&base_url).is_err()
        {
            continue;
        }
        let Ok(manifest) = normalize_and_validate_manifest(addon.manifest) else {
            continue;
        };
        addon.manifest_url = manifest_url;
        addon.base_url = base_url;
        addon.manifest = manifest;
        addon.sort_order = out.len() as i64;
        out.push(addon);
    }
    out
}

fn merge_personal_aiostreams(
    addons: &mut Vec<LocalInstalledAddon>,
    local: Vec<LocalInstalledAddon>,
    personal_manifest: &str,
) {
    if personal_manifest.is_empty() {
        return;
    }
    for mut own in local
        .into_iter()
        .filter(|a| a.manifest_url == personal_manifest)
    {
        addons.retain(|a| a.id != own.id);
        own.sort_order = addons.len() as i64;
        addons.push(own);
    }
}

/// Changes only when what users would receive changes.
pub(super) fn addons_fingerprint(addons: &[LocalInstalledAddon]) -> String {
    let mut hasher = Sha256::new();
    for a in addons {
        hasher.update(format!(
            "{}\n{}\n{}\n{}\n",
            a.id, a.manifest_url, a.enabled, a.sort_order
        ));
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl AppController {
    fn local_addons(&self) -> Vec<LocalInstalledAddon> {
        self.store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .list_addons()
    }

    /// What the admin sends: neither their own AIOStreams addon nor addons with a private key.
    fn publishable_addons(&self) -> (Vec<LocalInstalledAddon>, usize) {
        let personal = self.server_session().aiostreams_manifest;
        split_publishable(self.local_addons(), &personal)
    }

    fn show_aiostreams(&self, account: Option<AioStreamsAccount>, busy: bool) {
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let extras = ui.global::<SettingsExtras>();
            extras.set_aio_busy(busy);
            if let Some(acc) = account {
                extras.set_aio_uuid(acc.uuid.into());
                extras.set_aio_password(acc.password.into());
            }
        });
    }

    /// Fetches the user's AIOStreams configuration (the server creates it on
    /// first call), shows it in Settings and installs its addon when missing.
    /// `quiet`: automatic run, errors only logged.
    pub(super) async fn ensure_personal_aiostreams(self: &Arc<Self>, quiet: bool) {
        self.show_aiostreams(None, true);
        let res = self
            .friends_call(|api, token| async move { api.aiostreams(token).await })
            .await;
        let account = match res {
            Ok(account) => account,
            Err(err) => {
                self.show_aiostreams(None, false);
                if quiet {
                    tracing::info!(target: "watchr::server", error = %err, "AIOStreams indisponible");
                } else {
                    self.show_toast(scrub_secrets_from_text(&err, ""));
                }
                return;
            }
        };
        // Compare in the form the store keeps (see normalize_stremio_manifest_url).
        let manifest = normalize_stremio_manifest_url(&account.manifest_url)
            .map(|(m, _)| m)
            .unwrap_or_else(|_| account.manifest_url.clone());
        let stored = manifest.clone();
        self.update_server_session(move |s| s.aiostreams_manifest = stored)
            .await;
        self.show_aiostreams(Some(account), false);

        if self
            .local_addons()
            .iter()
            .any(|a| a.manifest_url == manifest)
        {
            return;
        }
        match self.stremio.fetch_manifest(&manifest).await {
            Ok((manifest_url, base_url, raw)) => {
                let _guard = self.addons_lock.lock().await;
                // Stored as normalized by fetch_manifest: that is the URL to recognise later.
                let stored = manifest_url.clone();
                let installed = self
                    .run_store_write(move |store| store.upsert_addon(manifest_url, base_url, raw))
                    .await;
                if matches!(installed, Ok(Ok(_))) {
                    self.update_server_session(move |s| s.aiostreams_manifest = stored)
                        .await;
                    self.refresh_local_views();
                    self.load_discover();
                    self.show_toast("Ton addon AIOStreams est installé.");
                }
            }
            Err(err) => {
                tracing::warn!(target: "watchr::server", error = %scrub_secrets_from_text(&err, &manifest), "Manifest AIOStreams illisible");
            }
        }
    }

    /// Opens the AIOStreams configure page in the browser.
    pub(super) fn open_aiostreams_configure(self: &Arc<Self>) {
        match configure_url(&self.server_session().aiostreams_manifest) {
            Some(url) => open_in_browser(&url),
            None => self.show_toast("Crée d'abord ton AIOStreams."),
        }
    }

    /// Admin with an addon list differing from the last one sent.
    pub(super) fn addons_unpublished(&self) -> bool {
        let session = self.server_session();
        session.is_connected()
            && session.is_admin()
            && addons_fingerprint(&self.publishable_addons().0) != session.published_addons_hash
    }

    /// Admin: sends the local addon list to every user of the server.
    pub(super) fn publish_shared_addons(self: &Arc<Self>) {
        let (addons, held_back) = self.publishable_addons();
        let hash = addons_fingerprint(&addons);
        let Ok(data) = serde_json::to_string(&addons) else {
            return;
        };
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let body = SharedAddons {
                data,
                updated_at: 0,
            };
            let res = ctrl
                .friends_call(|api, token| {
                    let body = body.clone();
                    async move { api.publish_shared_addons(token, &body).await }
                })
                .await;
            match res {
                Ok(published) => {
                    ctrl.update_server_session(move |s| {
                        s.published_addons_hash = hash;
                        s.shared_addons_at = published.updated_at;
                    })
                    .await;
                    ctrl.refresh_local_views();
                    ctrl.show_toast(match held_back {
                        0 => "Addons envoyés à tous les utilisateurs.".to_string(),
                        n => format!(
                            "Addons envoyés. {n} addon(s) avec une clé privée (debrid, token) gardé(s) sur ton appareil."
                        ),
                    });
                }
                Err(err) => ctrl.show_toast(scrub_secrets_from_text(&err, "")),
            }
        });
    }

    /// Non-admin accounts: installs the admin's list when a newer one exists.
    pub(super) async fn pull_shared_addons(self: &Arc<Self>) {
        let _guard = self.addons_lock.lock().await;
        let session = self.server_session();
        if !session.is_connected() || session.is_admin() || session.role.is_empty() {
            return;
        }
        let shared = match self
            .friends_call(|api, token| async move { api.shared_addons(token).await })
            .await
        {
            Ok(Some(shared)) if shared.updated_at > session.shared_addons_at => shared,
            Ok(_) => return,
            Err(err) => {
                tracing::warn!(target: "watchr::server", error = %err, "Addons partagés indisponibles");
                return;
            }
        };
        let raw_addons: Vec<LocalInstalledAddon> = match serde_json::from_str(&shared.data) {
            Ok(list) => list,
            Err(err) => {
                tracing::warn!(target: "watchr::server", %err, "Liste d'addons partagée illisible");
                return;
            }
        };
        let mut addons = sanitize_shared_addons(raw_addons);
        // The user's own AIOStreams addon survives the admin's list even on id collision.
        merge_personal_aiostreams(
            &mut addons,
            self.local_addons(),
            &session.aiostreams_manifest,
        );
        let at = shared.updated_at;
        let _ = self
            .run_store_write(move |store| store.replace_addons(addons))
            .await;
        self.update_server_session(move |s| s.shared_addons_at = at)
            .await;
        self.refresh_local_views();
        self.load_discover();
        self.show_toast("Addons mis à jour par l'admin.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn configure_url_from_manifest() {
        assert_eq!(
            configure_url("https://h:10445/stremio/u/p/manifest.json").as_deref(),
            Some("https://h:10445/stremio/configure")
        );
        assert_eq!(configure_url(""), None);
    }

    #[test]
    fn private_addons_are_never_published() {
        let addon = |id: &str, url: &str| -> LocalInstalledAddon {
            serde_json::from_value(json!({
                "id": id, "manifestUrl": url, "baseUrl": "", "manifest": {"name": id},
                "enabled": true, "sortOrder": 0, "isDefault": false, "createdAt": "", "updatedAt": ""
            }))
            .unwrap()
        };
        let personal = "https://aio.example/stremio/u/p/manifest.json";
        let (public, held_back) = split_publishable(
            vec![
                addon("cinemeta", "https://v3-cinemeta.strem.io/manifest.json"),
                addon(
                    "torrentio",
                    "https://torrentio.strem.fun/realdebrid=ABCDEF123456/manifest.json",
                ),
                addon(
                    "tokened",
                    "https://addon.example/manifest.json?token=abcdef",
                ),
                addon("aio", personal),
            ],
            personal,
        );
        assert_eq!(
            public.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            ["cinemeta"]
        );
        assert_eq!(held_back, 2);
    }

    #[test]
    fn fingerprint_tracks_url_state_and_order() {
        let addon = |id: &str, enabled: bool, order: i64| -> LocalInstalledAddon {
            serde_json::from_value(json!({
                "id": id, "manifestUrl": format!("https://{id}/manifest.json"),
                "baseUrl": "", "manifest": {}, "enabled": enabled, "sortOrder": order,
                "isDefault": false, "createdAt": "", "updatedAt": ""
            }))
            .unwrap()
        };
        let base = addons_fingerprint(&[addon("a", true, 0), addon("b", true, 1)]);
        assert_eq!(
            base,
            addons_fingerprint(&[addon("a", true, 0), addon("b", true, 1)])
        );
        assert_ne!(
            base,
            addons_fingerprint(&[addon("a", false, 0), addon("b", true, 1)])
        );
        assert_ne!(
            base,
            addons_fingerprint(&[addon("b", true, 0), addon("a", true, 1)])
        );
        assert_ne!(base, addons_fingerprint(&[addon("a", true, 0)]));
    }

    #[test]
    fn sanitize_shared_addons_filters_invalid_private_and_duplicates() {
        let make = |id: &str, url: &str, valid_manifest: bool| -> LocalInstalledAddon {
            let manifest = if valid_manifest {
                json!({"id": id, "name": id, "resources": ["catalog"]})
            } else {
                json!({"name": "missing-id-and-resources"})
            };
            serde_json::from_value(json!({
                "id": id, "manifestUrl": url, "baseUrl": "", "manifest": manifest,
                "enabled": true, "sortOrder": 99, "isDefault": false, "createdAt": "", "updatedAt": ""
            }))
            .unwrap()
        };

        let sanitized = sanitize_shared_addons(vec![
            make(
                "cinemeta",
                "stremio://v3-cinemeta.strem.io/manifest.json",
                true,
            ),
            // Duplicate id dropped
            make(
                "cinemeta",
                "https://v3-cinemeta.strem.io/manifest.json",
                true,
            ),
            // Private URL dropped
            make(
                "priv",
                "https://torrentio.strem.fun/rd=SECRET/manifest.json",
                true,
            ),
            // Bad scheme dropped
            make("evil", "file:///etc/passwd", true),
            // Invalid manifest dropped
            make(
                "broken",
                "https://opensubtitles-v3.strem.io/manifest.json",
                false,
            ),
        ]);

        assert_eq!(sanitized.len(), 1);
        assert_eq!(sanitized[0].id, "cinemeta");
        assert_eq!(
            sanitized[0].manifest_url,
            "https://v3-cinemeta.strem.io/manifest.json"
        );
        assert_eq!(sanitized[0].base_url, "https://v3-cinemeta.strem.io");
        assert_eq!(sanitized[0].sort_order, 0);
    }

    #[test]
    fn personal_aiostreams_overrides_colliding_shared_id() {
        let addon = |id: &str, url: &str| -> LocalInstalledAddon {
            serde_json::from_value(json!({
                "id": id, "manifestUrl": url, "baseUrl": "", "manifest": {"name": id},
                "enabled": true, "sortOrder": 0, "isDefault": false, "createdAt": "", "updatedAt": ""
            }))
            .unwrap()
        };
        let personal = "https://aio.example/stremio/u/p/manifest.json";
        let mut shared = vec![
            addon("cinemeta", "https://v3-cinemeta.strem.io/manifest.json"),
            addon("aiostreams", "https://public-aio.example/manifest.json"),
        ];
        merge_personal_aiostreams(&mut shared, vec![addon("aiostreams", personal)], personal);
        assert_eq!(shared.len(), 2);
        let aio = shared.iter().find(|a| a.id == "aiostreams").unwrap();
        assert_eq!(aio.manifest_url, personal);
    }
}
