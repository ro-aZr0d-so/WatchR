//! The last searches typed in the top bar, kept on this device only.

use super::AppController;
use slint::{ModelRc, SharedString, VecModel};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, PoisonError};

const MAX_RECENT: usize = 8;

/// Moves `query` to the front, without a case-insensitive duplicate.
fn push_recent(list: &mut Vec<String>, query: &str) {
    let query = query.trim();
    if query.is_empty() {
        return;
    }
    let lower = query.to_lowercase();
    list.retain(|q| q.to_lowercase() != lower);
    list.insert(0, query.to_string());
    list.truncate(MAX_RECENT);
}

impl AppController {
    fn recent_searches_path(&self) -> PathBuf {
        let guard = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        guard.config_dir().join("recent_searches.json")
    }

    fn load_recent_searches(&self) -> Vec<String> {
        std::fs::read(self.recent_searches_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Applies `change`, saves the list and shows it in the top bar.
    fn change_recent_searches(&self, change: impl FnOnce(&mut Vec<String>)) {
        let mut list = self.load_recent_searches();
        change(&mut list);
        let bytes = serde_json::to_vec(&list).unwrap_or_default();
        if let Err(err) =
            crate::core::store::write_private_file(&self.recent_searches_path(), &bytes)
        {
            tracing::warn!("Recherches récentes non enregistrées : {err}");
        }
        self.show_recent_searches(list);
    }

    fn show_recent_searches(&self, list: Vec<String>) {
        let weak = self.ui_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                let items: Vec<SharedString> = list.into_iter().map(Into::into).collect();
                ui.set_recent_searches(ModelRc::from(Rc::new(VecModel::from(items))));
            }
        });
    }
}

pub(super) fn bind(ctrl: &Arc<AppController>, ui: &crate::MainWindow) {
    let remember = Arc::clone(ctrl);
    ui.on_remember_search(move |q| remember.change_recent_searches(|l| push_recent(l, &q)));
    let clear = Arc::clone(ctrl);
    ui.on_clear_recent_searches(move || clear.change_recent_searches(Vec::clear));
    ctrl.show_recent_searches(ctrl.load_recent_searches());
}

#[cfg(test)]
mod tests {
    use super::push_recent;

    #[test]
    fn keeps_newest_first_without_duplicates() {
        let mut list = vec!["Dune".to_string(), "Lost".to_string()];
        push_recent(&mut list, "  lost ");
        assert_eq!(list, ["lost", "Dune"]);
        push_recent(&mut list, "   ");
        assert_eq!(list.len(), 2);
        for i in 0..20 {
            push_recent(&mut list, &format!("q{i}"));
        }
        assert_eq!(list.len(), super::MAX_RECENT);
        assert_eq!(list[0], "q19");
    }
}
