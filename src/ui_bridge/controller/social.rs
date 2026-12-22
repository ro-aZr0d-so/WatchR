//! Social page: own profile, received recommendations and Watch Party invitations.

use std::rc::Rc;
use std::sync::Arc;

use slint::{ComponentHandle, Model, ModelRc, VecModel};
use watchr_shared::friends::{Recommendation, SendRecommendation};
use watchr_shared::ws::ClientEvent;
use watchr_shared::{PatchMeRequest, UserProfile};

use super::AppController;
use crate::core::store::scrub_secrets_from_text;
use crate::ui_bridge::formatters::{
    avatar_color, decoded_to_slint_image, initial_of, string_model, time_ago,
};
use crate::{RecommendationData, SocialProfileData};

/// Splits "Action, Sci-Fi ,  , Drame" into trimmed, non-empty genres.
fn parse_genres(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(str::to_string)
        .collect()
}

/// `ABC123` from user input, or None when it cannot be a party code.
pub(super) fn normalize_party_code(raw: &str) -> Option<String> {
    let code = raw.trim().to_ascii_uppercase();
    (code.len() == 6 && code.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(code)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl AppController {
    /// Reloads the profile and the received recommendations.
    pub(super) fn refresh_social(self: &Arc<Self>) {
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            if let Ok(profile) = ctrl
                .friends_call(|api, t| async move { api.me(t).await })
                .await
            {
                ctrl.show_profile(&profile);
                let role = profile.role.as_str().to_string();
                *ctrl.profile.lock().unwrap_or_else(|e| e.into_inner()) = Some(profile);
                if ctrl.server_session().role != role {
                    ctrl.update_server_session(move |s| s.role = role).await;
                    ctrl.show_server_state("", false);
                    ctrl.refresh_local_views();
                    ctrl.pull_shared_addons().await;
                }
                let session = ctrl.server_session();
                // Other accounts get theirs automatically; the admin creates it from Settings.
                if !session.is_admin() || !session.aiostreams_manifest.is_empty() {
                    ctrl.ensure_personal_aiostreams(true).await;
                }
            }
            ctrl.refresh_recommendations().await;
        });
    }

    pub(super) async fn refresh_recommendations(self: &Arc<Self>) {
        let res = self
            .friends_call(|api, t| async move { api.recommendations(t).await })
            .await;
        match res {
            Ok(list) => self.show_recommendations(list),
            Err(err) => {
                tracing::warn!(target: "watchr::server", error = %err, "Recommandations indisponibles")
            }
        }
    }

    fn show_profile(&self, p: &UserProfile) {
        let data = SocialProfileData {
            loaded: true,
            username: p.username.as_str().into(),
            friend_code: p.friend_code.as_str().into(),
            initial: initial_of(&p.username).into(),
            color: avatar_color(p.avatar_color.as_deref(), &p.username),
            color_hex: p.avatar_color.clone().unwrap_or_default().into(),
            bio: p.bio.as_str().into(),
            genres: Default::default(),
        };
        let genres = p.favorite_genres.clone();
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<crate::SettingsExtras>()
                    .set_avatar_color(data.color);
                ui.set_social_profile(SocialProfileData {
                    genres: string_model(&genres),
                    ..data
                });
            }
        });
    }

    fn show_recommendations(self: &Arc<Self>, list: Vec<Recommendation>) {
        let now = now_ms();
        let posters: Vec<(usize, String)> = list
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.poster.clone().map(|p| (i, p)))
            .collect();
        let rows: Vec<_> = list
            .iter()
            .map(|r| {
                (
                    r.id,
                    r.from_username.clone(),
                    avatar_color(r.from_avatar_color.as_deref(), &r.from_username),
                    r.title.clone(),
                    r.media_id.clone(),
                    r.media_type.clone(),
                    r.poster.clone().unwrap_or_default(),
                    r.message.clone(),
                    r.party_code.clone().unwrap_or_default(),
                    time_ago(r.created_at, now),
                )
            })
            .collect();
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let items: Vec<RecommendationData> = rows
                .into_iter()
                .map(|r| RecommendationData {
                    id: i32::try_from(r.0).unwrap_or(0),
                    from_initial: initial_of(&r.1).into(),
                    from: r.1.into(),
                    from_color: r.2,
                    title: r.3.into(),
                    media_id: r.4.into(),
                    media_type: r.5.into(),
                    poster_url: r.6.into(),
                    message: r.7.into(),
                    party_code: r.8.into(),
                    when: r.9.into(),
                    ..Default::default()
                })
                .collect();
            ui.set_recommendations(ModelRc::from(Rc::new(VecModel::from(items))));
        });
        for (idx, url) in posters {
            let ctrl = Arc::clone(self);
            self.rt.spawn(async move {
                let Some(img) = ctrl.images.fetch_or_load(&url, 120, 180).await else {
                    return;
                };
                let weak = ctrl.ui_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let model = ui.get_recommendations();
                    if let Some(mut row) = model.row_data(idx) {
                        if row.poster_url == url.as_str() {
                            row.poster = decoded_to_slint_image(&img);
                            row.has_poster = true;
                            model.set_row_data(idx, row);
                        }
                    }
                });
            });
        }
    }

    pub(super) fn save_profile(self: &Arc<Self>, bio: String, genres: String, color: String) {
        let body = PatchMeRequest {
            bio: Some(bio),
            favorite_genres: Some(parse_genres(&genres)),
            avatar_color: Some(color),
            ..PatchMeRequest::default()
        };
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let res = ctrl
                .friends_call(move |api, t| {
                    let body = body.clone();
                    async move { api.patch_me(t, &body).await }
                })
                .await;
            match res {
                Ok(profile) => {
                    ctrl.show_profile(&profile);
                    *ctrl.profile.lock().unwrap_or_else(|e| e.into_inner()) = Some(profile);
                    ctrl.show_toast("Profil mis à jour.");
                }
                Err(err) => ctrl.show_toast(scrub_secrets_from_text(&err, "")),
            }
        });
    }

    pub(super) fn delete_recommendation(self: &Arc<Self>, id: i64) {
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let res = ctrl
                .friends_call(move |api, t| async move { api.delete_recommendation(t, id).await })
                .await;
            if let Err(err) = res {
                ctrl.show_toast(scrub_secrets_from_text(&err, ""));
            }
            ctrl.refresh_recommendations().await;
        });
    }

    pub(super) fn join_party_code(self: &Arc<Self>, raw: &str) {
        if crate::core::p2p_party::decode_p2p_code(raw).is_ok() {
            self.join_p2p_party(raw);
            return;
        }
        let Some(code) = normalize_party_code(raw) else {
            self.show_toast("Code invalide (6 caractères pour serveur, ou WRP2P-… pour P2P).");
            return;
        };
        if !self.server_session().is_connected() {
            self.show_toast(
                "Connecte-toi d'abord à un serveur WatchR (ou utilise un code WRP2P-…).",
            );
            return;
        }
        self.leave_party();
        self.realtime_send(ClientEvent::RoomJoin { code });
        self.show_toast("Connexion au salon…");
    }

    /// Shares the title shown on the detail page with a friend.
    pub(super) fn recommend_detail(self: &Arc<Self>, friend_id: i64, message: String) {
        let body = {
            let detail = self.detail.lock().unwrap_or_else(|e| e.into_inner());
            let Some(meta) = detail.as_ref().and_then(|d| d.meta.as_ref()) else {
                return;
            };
            SendRecommendation {
                to_user_id: friend_id,
                media_id: meta.id.clone(),
                media_type: meta.media_type.clone(),
                title: meta.name.clone(),
                poster: meta.poster.clone(),
                message,
                party_code: None,
            }
        };
        let ctrl = Arc::clone(self);
        self.rt.spawn(async move {
            let res = ctrl
                .friends_call(move |api, t| {
                    let body = body.clone();
                    async move { api.recommend(t, &body).await }
                })
                .await;
            match res {
                Ok(_) => ctrl.show_toast("Recommandation envoyée."),
                Err(err) => ctrl.show_toast(scrub_secrets_from_text(&err, "")),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_genres_and_party_codes() {
        assert_eq!(
            parse_genres("Action, Sci-Fi ,  ,Drame"),
            vec!["Action", "Sci-Fi", "Drame"]
        );
        assert_eq!(normalize_party_code(" abc123 ").as_deref(), Some("ABC123"));
        assert_eq!(normalize_party_code("ABC12"), None);
        assert_eq!(normalize_party_code("ABC-12"), None);
    }
}
