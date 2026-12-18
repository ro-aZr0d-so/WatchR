use super::manifest::normalize_stremio_manifest_url;
use super::{LocalStandaloneStore, SERVER_SETTINGS_KEY};
use chrono::Utc;
use serde_json::{json, Value};

pub(super) fn without_server_session(mut settings: Value) -> Value {
    if let Some(obj) = settings.as_object_mut() {
        obj.remove(SERVER_SETTINGS_KEY);
    }
    settings
}

impl LocalStandaloneStore {
    pub fn export_backup(&self) -> Value {
        json!({
            "version": 1,
            "exportedAt": Utc::now().to_rfc3339(),
            "addons": self.state.addons,
            "library": self.state.library,
            "progress": self.state.progress,
            "settings": without_server_session(self.get_settings())
        })
    }

    #[cfg(test)]
    pub fn import_backup(&mut self, payload: Value) -> Value {
        self.import_backup_with_options(payload, true)
    }

    pub fn import_backup_with_options(&mut self, payload: Value, allow_addons: bool) -> Value {
        let mut imported_addons = 0usize;
        let mut imported_library = 0usize;
        let mut imported_progress = 0usize;
        let mut imported_settings = false;

        if allow_addons {
            if let Some(addons) = payload.get("addons").and_then(|v| v.as_array()) {
                for entry in addons {
                    let raw_manifest_url = entry
                        .get("manifestUrl")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let Some(manifest) = entry.get("manifest").cloned() else {
                        continue;
                    };
                    if let Ok((manifest_url, base_url)) =
                        normalize_stremio_manifest_url(raw_manifest_url)
                    {
                        if self.upsert_addon(manifest_url, base_url, manifest).is_ok() {
                            imported_addons += 1;
                        }
                    }
                }
            }
        }

        if let Some(lib_items) = payload.get("library").and_then(|v| v.as_array()) {
            for item in lib_items {
                if self.upsert_library(item.clone()).is_ok() {
                    imported_library += 1;
                }
            }
        }

        if let Some(prog_items) = payload.get("progress").and_then(|v| v.as_array()) {
            let valid_items: Vec<Value> = prog_items
                .iter()
                .filter(|item| {
                    item.get("mediaId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty())
                })
                .cloned()
                .collect();
            if let Ok(done) = self.upsert_progress_batch(valid_items) {
                imported_progress = done.len();
            }
        }

        if let Some(settings) = payload.get("settings").filter(|v| v.is_object()) {
            self.update_settings(without_server_session(settings.clone()));
            imported_settings = true;
        }

        json!({
            "imported": {
                "addons": imported_addons,
                "library": imported_library,
                "progress": imported_progress,
                "settings": imported_settings
            }
        })
    }
}
