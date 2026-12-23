use super::super::AppController;
use crate::MainWindow;
use std::sync::Arc;

impl AppController {
    pub(super) fn bind_social_and_party_callbacks(self: &Arc<Self>, ui: &MainWindow) {
        {
            let ctrl = Arc::clone(self);
            ui.on_server_connect(move |url, username, password, totp, register| {
                ctrl.connect_server(
                    url.into(),
                    username.into(),
                    password.into(),
                    totp.into(),
                    register,
                );
            });
            let ctrl = Arc::clone(self);
            ui.on_totp_setup(move || ctrl.totp_setup());
            let ctrl = Arc::clone(self);
            ui.on_totp_set(move |enable, code| ctrl.totp_set(enable, code.into()));
            let ctrl = Arc::clone(self);
            ui.on_server_disconnect(move || ctrl.disconnect_server());
            let ctrl = Arc::clone(self);
            ui.on_server_skip_login(move || ctrl.dismiss_login());
            let ctrl = Arc::clone(self);
            ui.on_friends_refresh(move || ctrl.refresh_friends());
        }
        {
            let ctrl = Arc::clone(self);
            ui.on_social_save_profile(move |bio, genres, color| {
                ctrl.save_profile(bio.to_string(), genres.to_string(), color.to_string());
            });
            let ctrl = Arc::clone(self);
            ui.on_social_join_code(move |code| ctrl.join_party_code(&code));
            let ctrl = Arc::clone(self);
            ui.on_detail_recommend(move |id| ctrl.recommend_detail(i64::from(id), String::new()));
            let ctrl = Arc::clone(self);
            ui.on_social_delete_recommendation(move |id| ctrl.delete_recommendation(i64::from(id)));
            let ctrl = Arc::clone(self);
            ui.on_update_install(move || ctrl.install_update());
            let ctrl = Arc::clone(self);
            ui.on_update_restart(move || ctrl.restart_app());
            let ctrl = Arc::clone(self);
            ui.on_deep_link_confirm(move || ctrl.confirm_deep_link_addon());
            let ctrl = Arc::clone(self);
            ui.on_deep_link_cancel(move || ctrl.cancel_deep_link_addon());
            let ctrl = Arc::clone(self);
            ui.on_show_toast(move |msg| ctrl.show_toast(msg.to_string()));
            let ctrl = Arc::clone(self);
            ui.on_server_sync(move || ctrl.spawn_server_sync(true));
            let ctrl = Arc::clone(self);
            ui.on_friend_add(move |input| ctrl.add_friend(input.into()));
            let ctrl = Arc::clone(self);
            ui.on_friend_accept(move |id| {
                ctrl.friend_action("", move |api, token| async move {
                    api.friend_accept(token, i64::from(id)).await
                });
            });
            let ctrl = Arc::clone(self);
            ui.on_friend_remove(move |id| {
                ctrl.friend_action("", move |api, token| async move {
                    api.friend_remove(token, i64::from(id)).await
                });
            });
            let ctrl = Arc::clone(self);
            ui.on_friend_block(move |id| {
                ctrl.friend_action("Utilisateur bloqué.", move |api, token| async move {
                    api.friend_block(token, i64::from(id)).await
                });
            });
            let ctrl = Arc::clone(self);
            ui.on_friend_invite(move |id| ctrl.invite_to_party(i64::from(id)));
            let ctrl = Arc::clone(self);
            ui.on_set_invisible(move |on| ctrl.set_invisible(on));
            let ctrl = Arc::clone(self);
            ui.on_party_join(move || ctrl.join_party_invite());
            let ctrl = Arc::clone(self);
            ui.on_party_decline(move || ctrl.decline_party_invite());
            let ctrl = Arc::clone(self);
            ui.on_party_leave(move || ctrl.leave_party());
            let ctrl = Arc::clone(self);
            ui.on_party_start_p2p(move || ctrl.start_p2p_party());
            let ctrl = Arc::clone(self);
            ui.on_party_send_chat(move |text| ctrl.send_party_chat(text.into()));
            let ctrl = Arc::clone(self);
            ui.on_party_react(move |emoji| ctrl.send_party_reaction(emoji.into()));
            let ctrl = Arc::clone(self);
            ui.on_party_set_everyone(move |on| ctrl.set_party_everyone_controls(on));
        }
    }
}
