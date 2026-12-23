mod addons_settings;
mod detail;
mod nav;
mod player;
mod social_party;

use super::AppController;
use crate::MainWindow;
use std::sync::Arc;

impl AppController {
    pub(super) fn bind_ui_callbacks(self: &Arc<Self>, ui: &MainWindow) {
        self.bind_nav_and_catalog_callbacks(ui);
        super::recent_searches::bind(self, ui);
        super::ratings::bind(self, ui);
        self.bind_detail_callbacks(ui);
        self.bind_addons_and_settings_callbacks(ui);
        self.bind_social_and_party_callbacks(ui);
        self.bind_player_callbacks(ui);
    }
}
