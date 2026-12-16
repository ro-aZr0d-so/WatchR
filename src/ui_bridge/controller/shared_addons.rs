//! Addon list the server admin publishes to every user. The admin edits
//! addons and chooses when to send them; other accounts install the latest
//! published list automatically and cannot edit addons themselves.

use super::AppController;
use crate::core::store::{scrub_secrets_from_text, LocalInstalledAddon};
use sha2::{Digest, Sha256};
use std::sync::{Arc, PoisonError};
use watchr_shared::SharedAddons;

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

    /// Admin with an addon list differing from the last one sent.
    pub(super) fn addons_unpublished(&self) -> bool {
        let session = self.server_session();
        session.is_connected()
            && session.is_admin()
            && addons_fingerprint(&self.local_addons()) != session.published_addons_hash
    }

    /// Admin: sends the local addon list to every user of the server.
    pub(super) fn publish_shared_addons(self: &Arc<Self>) {
        let addons = self.local_addons();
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
                    ctrl.show_toast("Addons envoyés à tous les utilisateurs.");
                }
                Err(err) => ctrl.show_toast(scrub_secrets_from_text(&err, "")),
            }
        });
    }

    /// Non-admin accounts: installs the admin's list when a newer one exists.
    pub(super) async fn pull_shared_addons(self: &Arc<Self>) {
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
        let addons: Vec<LocalInstalledAddon> = match serde_json::from_str(&shared.data) {
            Ok(list) => list,
            Err(err) => {
                tracing::warn!(target: "watchr::server", %err, "Liste d'addons partagée illisible");
                return;
            }
        };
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
}
