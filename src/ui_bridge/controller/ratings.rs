//! Personal 1–5 star ratings, kept on this device only.

use super::AppController;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, PoisonError};

/// Clicking the current rating again removes it.
fn next_rating(current: u8, clicked: i32) -> u8 {
    let clicked = clicked.clamp(0, 5) as u8;
    if clicked == current {
        0
    } else {
        clicked
    }
}

impl AppController {
    fn ratings_path(&self) -> PathBuf {
        let guard = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        guard.config_dir().join("ratings.json")
    }

    fn load_ratings(&self) -> BTreeMap<String, u8> {
        std::fs::read(self.ratings_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(super) fn rating_of(&self, media_id: &str) -> i32 {
        self.load_ratings()
            .get(media_id)
            .copied()
            .map_or(0, i32::from)
    }

    fn rate_current_detail(self: &Arc<Self>, clicked: i32) {
        let Some(media_id) = self
            .detail
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|d| d.media_id.clone())
        else {
            return;
        };
        let mut ratings = self.load_ratings();
        let rating = next_rating(ratings.get(&media_id).copied().unwrap_or(0), clicked);
        if rating == 0 {
            ratings.remove(&media_id);
        } else {
            ratings.insert(media_id, rating);
        }
        let bytes = serde_json::to_vec(&ratings).unwrap_or_default();
        if let Err(err) = crate::core::store::write_private_file(&self.ratings_path(), &bytes) {
            self.show_toast(format!("Note non enregistrée : {err}"));
            return;
        }
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_detail_my_rating(i32::from(rating));
            }
        });
    }
}

pub(super) fn bind(ctrl: &Arc<AppController>, ui: &crate::MainWindow) {
    let ctrl = Arc::clone(ctrl);
    ui.on_detail_rate(move |n| ctrl.rate_current_detail(n));
}

#[cfg(test)]
mod tests {
    use super::next_rating;

    #[test]
    fn clicking_the_same_star_clears_the_rating() {
        assert_eq!(next_rating(0, 4), 4);
        assert_eq!(next_rating(4, 2), 2);
        assert_eq!(next_rating(3, 3), 0);
        assert_eq!(next_rating(0, 9), 5);
    }
}
